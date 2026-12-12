//! Proses user.
//!
//! Setiap thread user adalah satu task kasync yang menjalankan
//! [`run_user_thread`]: masuk user mode dengan `enter_user`, lalu menangani
//! trap yang membuatnya kembali (syscall, page fault, interrupt) dengan
//! `.await` jika perlu menunggu (ROADMAP §4.1). Tidak ada stack kernel per
//! thread dan tidak ada context switch kernel.

mod address_space;
mod loader;
mod syscall;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use arch::x86_64::trap::PageFaultError;
use arch::x86_64::user::{Trap, UserContext};
use kasync::{JoinHandle, yield_now};

use self::address_space::AddressSpace;
pub use self::loader::LoadError;
use self::syscall::Flow;
use crate::sync::{Once, SpinLock};
use crate::{tasks, time};

const VECTOR_INVALID_OPCODE: u8 = 6;
const VECTOR_GENERAL_PROTECTION: u8 = 13;
/// Batas output yang disimpan per proses untuk diperiksa tes.
const CAPTURE_LIMIT: usize = 4096;

static INITRAMFS: Once<&'static [u8]> = Once::new();
static NEXT_PID: AtomicU32 = AtomicU32::new(1);

/// Mencatat arsip initramfs dari bootloader.
pub fn init(initramfs: Option<&'static [u8]>) {
    if let Some(archive) = initramfs {
        let files = cpio::entries(archive)
            .filter(|e| e.is_ok_and(|e| e.is_file()))
            .count();
        log::info!("initramfs: {files} files");
        INITRAMFS.set(archive);
    }
}

/// Alasan proses dihentikan kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillReason {
    /// Akses memori yang tidak sah (SIGSEGV).
    Segfault {
        address: u64,
        error: PageFaultError,
    },
    /// Instruksi tidak dikenal (SIGILL).
    IllegalInstruction,
    /// Pelanggaran proteksi, misalnya instruksi istimewa (SIGSEGV).
    GeneralProtection,
    Exception(u8),
    /// Dihentikan atas permintaan kernel ([`Process::kill`]).
    Requested,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(i32),
    Killed(KillReason),
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exited(code) => write!(f, "exited with code {code}"),
            Self::Killed(KillReason::Segfault { address, error }) => {
                write!(f, "killed: segmentation fault at {address:#x} ({error})")
            }
            Self::Killed(KillReason::IllegalInstruction) => {
                f.write_str("killed: illegal instruction")
            }
            Self::Killed(KillReason::GeneralProtection) => {
                f.write_str("killed: general protection fault")
            }
            Self::Killed(KillReason::Exception(vector)) => write!(f, "killed: exception {vector}"),
            Self::Killed(KillReason::Requested) => f.write_str("killed by the kernel"),
        }
    }
}

#[derive(Debug)]
pub enum SpawnError {
    NoInitramfs,
    NotFound,
    Load(LoadError),
    OutOfMemory,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoInitramfs => f.write_str("no initramfs"),
            Self::NotFound => f.write_str("no such file"),
            Self::Load(error) => write!(f, "{error}"),
            Self::OutOfMemory => f.write_str("out of memory"),
        }
    }
}

/// `struct k_sigaction` Linux x86_64: handler, flag, restorer, dan mask.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SigAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

/// `stack_t`: stack alternatif untuk handler sinyal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltStack {
    pub base: u64,
    pub flags: u32,
    pub size: u64,
}

/// `SS_DISABLE`: tidak ada stack alternatif.
pub const SS_DISABLE: u32 = 2;

/// Pengaturan sinyal proses. Pengiriman sinyal belum ada (v0.6), tetapi
/// pengaturannya sudah disimpan supaya program yang memasang handler
/// (misalnya std Rust) mendapat jawaban yang konsisten.
pub struct SignalState {
    /// Indeks 0 untuk sinyal 1.
    pub actions: [SigAction; 64],
    pub mask: u64,
    pub alt_stack: AltStack,
}

pub struct Process {
    pub pid: u32,
    pub name: String,
    kill_requested: AtomicBool,
    pub signals: SpinLock<SignalState>,
    /// Baris output yang belum lengkap, menunggu `\n`.
    line: SpinLock<Vec<u8>>,
    /// Awal output proses, untuk diperiksa tes.
    captured: SpinLock<Vec<u8>>,
}

impl Process {
    fn is_killed(&self) -> bool {
        self.kill_requested.load(Ordering::Relaxed)
    }

    /// Meminta proses berhenti. Proses berhenti pada trap berikutnya, paling
    /// lambat pada detak timer berikutnya.
    #[cfg_attr(
        not(feature = "ktest"),
        expect(dead_code, reason = "first user outside tests is signal delivery")
    )]
    pub fn kill(&self) {
        self.kill_requested.store(true, Ordering::Relaxed);
    }

    /// Output stdout/stderr proses: dicetak ke log per baris.
    fn write_output(&self, bytes: &[u8]) {
        {
            let mut captured = self.captured.lock();
            let room = CAPTURE_LIMIT.saturating_sub(captured.len());
            captured.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
        let mut line = self.line.lock();
        for &byte in bytes {
            if byte == b'\n' {
                self.log_line(&line);
                line.clear();
            } else {
                line.push(byte);
            }
        }
    }

    fn flush_output(&self) {
        let mut line = self.line.lock();
        if !line.is_empty() {
            self.log_line(&line);
            line.clear();
        }
    }

    fn log_line(&self, line: &[u8]) {
        log::info!(
            "[{} {}] {}",
            self.pid,
            self.name,
            core::str::from_utf8(line).unwrap_or("<non-UTF-8 output>")
        );
    }

    /// Awal output proses (paling banyak 4 KiB).
    #[cfg_attr(not(feature = "ktest"), expect(dead_code, reason = "used by tests"))]
    pub fn output(&self) -> Vec<u8> {
        self.captured.lock().clone()
    }
}

/// Proses yang baru dijalankan.
pub struct Child {
    pub process: Arc<Process>,
    /// Selesai saat proses berhenti.
    pub exit: JoinHandle<ExitStatus>,
}

/// Lingkungan bawaan proses dari kernel.
const DEFAULT_ENV: &[&str] = &["HOME=/", "PATH=/bin", "TERM=linux"];

/// Menjalankan program `path` dari initramfs sebagai proses baru, dengan
/// `argv = [path]` dan lingkungan bawaan.
pub fn spawn(path: &str) -> Result<Child, SpawnError> {
    spawn_with(path, &[path], DEFAULT_ENV)
}

/// Seperti [`spawn`], dengan `argv` dan `envp` sendiri.
pub fn spawn_with(path: &str, argv: &[&str], envp: &[&str]) -> Result<Child, SpawnError> {
    let archive = INITRAMFS.get().ok_or(SpawnError::NoInitramfs)?;
    let image = cpio::find(archive, path)
        .ok()
        .flatten()
        .filter(|e| e.is_file())
        .ok_or(SpawnError::NotFound)?
        .data;

    let mut space = AddressSpace::new().map_err(|_| SpawnError::OutOfMemory)?;
    let ctx = loader::load(&mut space, image, argv, envp).map_err(SpawnError::Load)?;
    let process = Arc::new(Process {
        pid: NEXT_PID.fetch_add(1, Ordering::Relaxed),
        name: String::from(path.rsplit('/').next().unwrap_or(path)),
        kill_requested: AtomicBool::new(false),
        signals: SpinLock::new(SignalState {
            actions: [SigAction::default(); 64],
            mask: 0,
            alt_stack: AltStack {
                base: 0,
                flags: SS_DISABLE,
                size: 0,
            },
        }),
        line: SpinLock::new(Vec::new()),
        captured: SpinLock::new(Vec::new()),
    });
    log::debug!(
        "process {} ({}) started from {path}",
        process.pid,
        process.name
    );
    let exit = tasks::spawn(run_user_thread(process.clone(), space, Box::new(ctx)));
    Ok(Child { process, exit })
}

/// Satu thread user: loop "masuk user mode, tangani trap".
async fn run_user_thread(
    process: Arc<Process>,
    mut space: AddressSpace,
    mut ctx: Box<UserContext>,
) -> ExitStatus {
    let mut slice_start = time::ticks();
    let status = loop {
        if process.is_killed() {
            break ExitStatus::Killed(KillReason::Requested);
        }
        space.activate();
        let mut resched = false;
        match ctx.enter_user() {
            Trap::Syscall => {
                if let Flow::Exit(code) = syscall::dispatch(&process, &mut space, &mut ctx).await {
                    break ExitStatus::Exited(code);
                }
            }
            // Handler interrupt sudah berjalan dan mungkin membangunkan task
            // lain (bottom-half): beri mereka giliran.
            Trap::Interrupt(_) => resched = true,
            Trap::PageFault { address, error } => {
                break ExitStatus::Killed(KillReason::Segfault { address, error });
            }
            Trap::Exception { vector, .. } => {
                break ExitStatus::Killed(match vector {
                    VECTOR_INVALID_OPCODE => KillReason::IllegalInstruction,
                    VECTOR_GENERAL_PROTECTION => KillReason::GeneralProtection,
                    vector => KillReason::Exception(vector),
                });
            }
        }
        // Jatah waktu habis jika timer berdetak sejak giliran ini dimulai
        // (`need_resched`): beri giliran task lain. Tanpa ini, program yang
        // terus melakukan syscall tidak pernah melepas CPU, karena detak
        // timer yang datang saat kernel menangani syscall tidak terlihat
        // sebagai trap.
        if resched || time::ticks() != slice_start {
            yield_now().await;
            slice_start = time::ticks();
        }
    };
    process.flush_output();
    log::info!("process {} ({}) {status}", process.pid, process.name);
    status
}

#[cfg(feature = "ktest")]
mod tests;

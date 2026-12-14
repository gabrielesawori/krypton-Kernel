//! Proses user.
//!
//! Setiap thread user adalah satu task kasync yang menjalankan
//! [`run_user_thread`]: masuk user mode dengan `enter_user`, lalu menangani
//! trap yang membuatnya kembali (syscall, page fault, interrupt) dengan
//! `.await` jika perlu menunggu (ROADMAP §4.1). Tidak ada stack kernel per
//! thread dan tidak ada context switch kernel.
//!
//! Proses membentuk pohon: `fork` membuat anak, `wait4` mengambil status
//! anak yang sudah selesai (zombie). Anak yang ditinggal induknya
//! dipindahkan ke init (pid 1), seperti di Linux.

mod address_space;
mod loader;
mod syscall;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::fmt;
use core::sync::atomic::{AtomicU32, Ordering};

use arch::x86_64::trap::PageFaultError;
use arch::x86_64::user::{Trap, UserContext};
use kasync::sync::{Event, WaitQueue};
use kasync::{JoinHandle, yield_now};

use self::address_space::{Access, AddressSpace};
pub use self::loader::LoadError;
use self::syscall::Flow;
use crate::fs::{self, FdTable, File};
use crate::sync::SpinLock;
use crate::{tasks, time, tty};

pub const SIGINT: u32 = 2;
pub const SIGQUIT: u32 = 3;
pub const SIGILL: u32 = 4;
pub const SIGTRAP: u32 = 5;
pub const SIGFPE: u32 = 8;
pub const SIGKILL: u32 = 9;
pub const SIGSEGV: u32 = 11;
pub const SIGTSTP: u32 = 20;
pub const SIGWINCH: u32 = 28;
const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

const VECTOR_DIVIDE_ERROR: u8 = 0;
const VECTOR_DEBUG: u8 = 1;
const VECTOR_BREAKPOINT: u8 = 3;
const VECTOR_INVALID_OPCODE: u8 = 6;
const VECTOR_X87: u8 = 16;
const VECTOR_SIMD: u8 = 19;
/// Batas output yang disimpan per proses untuk diperiksa tes.
const CAPTURE_LIMIT: usize = 4096;
/// Page fault di alamat yang sama berturut-turut sebanyak ini, tanpa syscall
/// di antaranya, berarti penyelesaiannya tidak berhasil; proses dihentikan
/// supaya tidak berputar.
const REPEATED_FAULT_LIMIT: u32 = 3;

static NEXT_PID: AtomicU32 = AtomicU32::new(1);
/// Semua proses yang masih ada (berjalan atau zombie), menurut pid.
static PROCESSES: SpinLock<BTreeMap<u32, Weak<Process>>> = SpinLock::new(BTreeMap::new());

/// Mengapa sebuah path tidak bisa dijalankan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramError {
    Lookup(vfs::Error),
    /// Bukan file biasa, atau tidak punya bit izin eksekusi (`EACCES`).
    NotExecutable,
}

/// Isi file program `path` (relatif terhadap direktori `cwd`), mengikuti
/// symlink seperti `execve`.
fn find_program(cwd: &str, path: &str) -> Result<&'static [u8], ProgramError> {
    let resolved = fs::lookup(cwd, path, true).map_err(ProgramError::Lookup)?;
    match resolved.node.kind {
        vfs::NodeKind::File(data) if resolved.node.permissions & 0o111 != 0 => Ok(data),
        _ => Err(ProgramError::NotExecutable),
    }
}

/// Alasan proses dihentikan.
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
    /// Sinyal dengan aksi bawaan "hentikan", misalnya `^C` atau `kill`.
    Signal(u32),
}

impl KillReason {
    /// Nomor sinyal yang dilaporkan `wait4`.
    pub fn signal(self) -> u32 {
        match self {
            Self::Segfault { .. } | Self::GeneralProtection => SIGSEGV,
            Self::IllegalInstruction => SIGILL,
            Self::Exception(VECTOR_DIVIDE_ERROR | VECTOR_X87 | VECTOR_SIMD) => SIGFPE,
            Self::Exception(VECTOR_DEBUG | VECTOR_BREAKPOINT) => SIGTRAP,
            Self::Exception(_) => SIGSEGV,
            Self::Signal(signal) => signal,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitStatus {
    Exited(i32),
    Killed(KillReason),
}

impl ExitStatus {
    /// Status dalam format `wait4`: kode exit di bit 8–15, atau nomor sinyal
    /// di bit 0–6.
    pub fn wait_status(self) -> u32 {
        match self {
            Self::Exited(code) => (code as u32 & 0xff) << 8,
            Self::Killed(reason) => reason.signal() & 0x7f,
        }
    }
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
            Self::Killed(KillReason::Signal(signal)) => write!(f, "killed by signal {signal}"),
        }
    }
}

#[derive(Debug)]
pub enum SpawnError {
    NotFound,
    NotExecutable,
    Load(LoadError),
    OutOfMemory,
}

impl fmt::Display for SpawnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no such file"),
            Self::NotExecutable => f.write_str("not an executable file"),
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

/// Pengaturan sinyal proses. Handler buatan program belum dijalankan (v0.6),
/// tetapi aksi bawaan (`SIG_DFL`, `SIG_IGN`) sudah dihormati.
#[derive(Clone)]
pub struct SignalState {
    /// Indeks 0 untuk sinyal 1.
    pub actions: [SigAction; 64],
    pub mask: u64,
    pub alt_stack: AltStack,
}

impl SignalState {
    fn new() -> Self {
        Self {
            actions: [SigAction::default(); 64],
            mask: 0,
            alt_stack: AltStack {
                base: 0,
                flags: SS_DISABLE,
                size: 0,
            },
        }
    }

    /// Setelah `execve`: handler buatan program kembali ke aksi bawaan,
    /// sinyal yang diabaikan tetap diabaikan.
    fn reset_for_exec(&mut self) {
        for action in &mut self.actions {
            if action.handler != SIG_IGN {
                *action = SigAction::default();
            }
        }
        self.alt_stack = AltStack {
            base: 0,
            flags: SS_DISABLE,
            size: 0,
        };
    }
}

pub struct Process {
    pub pid: u32,
    name: SpinLock<String>,
    parent: SpinLock<Weak<Process>>,
    /// Anak yang belum diambil `wait4`, termasuk yang sudah selesai.
    children: SpinLock<Vec<Arc<Process>>>,
    exit_status: SpinLock<Option<ExitStatus>>,
    /// Diberi tahu setiap kali salah satu anak selesai.
    child_exited: WaitQueue,
    /// Sinyal yang menghentikan proses, jika ada.
    kill_signal: SpinLock<Option<u32>>,
    /// Menyala saat proses diminta berhenti; membatalkan penantian.
    killed: Event,
    pgid: AtomicU32,
    sid: AtomicU32,
    pub signals: SpinLock<SignalState>,
    /// fd terbuka. Dikosongkan saat proses selesai.
    pub files: SpinLock<FdTable>,
    /// Direktori kerja: path kanonik absolut.
    pub cwd: SpinLock<String>,
    pub umask: AtomicU32,
    /// Awal output proses dan keturunannya (anak hasil `fork` mewarisi
    /// stdout yang sama), untuk diperiksa tes.
    captured: Arc<SpinLock<Vec<u8>>>,
}

impl Process {
    fn new(name: &str, parent: Option<&Arc<Process>>) -> Arc<Self> {
        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let (pgid, sid, signals, captured) = match parent {
            Some(parent) => (
                parent.pgid.load(Ordering::Relaxed),
                parent.sid.load(Ordering::Relaxed),
                parent.signals.lock().clone(),
                parent.captured.clone(),
            ),
            // Proses dari kernel memulai session dan process group sendiri.
            None => (
                pid,
                pid,
                SignalState::new(),
                Arc::new(SpinLock::new(Vec::new())),
            ),
        };
        // Anak mewarisi fd (menunjuk file terbuka yang sama), cwd, dan umask.
        // Proses dari kernel mendapat konsol di fd 0, 1, dan 2.
        let (files, cwd, umask) = match parent {
            Some(parent) => (
                parent.files.lock().clone(),
                parent.cwd.lock().clone(),
                parent.umask.load(Ordering::Relaxed),
            ),
            None => (
                FdTable::with_stdio(File::console()),
                String::from("/"),
                0o022,
            ),
        };
        let process = Arc::new(Self {
            pid,
            name: SpinLock::new(String::from(name)),
            parent: SpinLock::new(parent.map_or_else(Weak::new, Arc::downgrade)),
            children: SpinLock::new(Vec::new()),
            exit_status: SpinLock::new(None),
            child_exited: WaitQueue::new(),
            kill_signal: SpinLock::new(None),
            killed: Event::new(),
            pgid: AtomicU32::new(pgid),
            sid: AtomicU32::new(sid),
            signals: SpinLock::new(signals),
            files: SpinLock::new(files),
            cwd: SpinLock::new(cwd),
            umask: AtomicU32::new(umask),
            captured,
        });
        PROCESSES.lock().insert(pid, Arc::downgrade(&process));
        process
    }

    pub fn name(&self) -> String {
        self.name.lock().clone()
    }

    fn parent(&self) -> Option<Arc<Process>> {
        self.parent.lock().upgrade()
    }

    pub fn ppid(&self) -> u32 {
        self.parent().map_or(0, |parent| parent.pid)
    }

    pub fn pgid(&self) -> u32 {
        self.pgid.load(Ordering::Relaxed)
    }

    pub fn sid(&self) -> u32 {
        self.sid.load(Ordering::Relaxed)
    }

    /// Menghentikan proses (SIGKILL). Proses berhenti pada trap berikutnya,
    /// paling lambat pada detak timer berikutnya, dan penantiannya
    /// dibatalkan.
    #[cfg_attr(not(feature = "ktest"), expect(dead_code, reason = "used by tests"))]
    pub fn kill(&self) {
        self.terminate(SIGKILL);
    }

    fn terminate(&self, signal: u32) {
        self.kill_signal.lock().get_or_insert(signal);
        self.killed.set();
    }

    fn killed_by(&self) -> Option<u32> {
        *self.kill_signal.lock()
    }

    /// Mengirim `signal` dengan aksi bawaannya. Handler buatan program belum
    /// bisa dijalankan, jadi sinyal itu diabaikan untuk sekarang.
    fn send_signal(&self, signal: u32) {
        if signal == SIGKILL {
            self.terminate(signal);
            return;
        }
        let Some(index) = (signal as usize).checked_sub(1).filter(|&i| i < 64) else {
            return;
        };
        let handler = self.signals.lock().actions[index].handler;
        match handler {
            SIG_IGN => {}
            SIG_DFL if default_terminates(signal) => self.terminate(signal),
            SIG_DFL => {}
            _ => log::trace!(
                "pid {}: handler for signal {signal} not delivered (not supported yet)",
                self.pid
            ),
        }
    }

    /// Output stdout/stderr proses: ke konsol lewat TTY.
    fn write_output(&self, bytes: &[u8]) {
        {
            let mut captured = self.captured.lock();
            let room = CAPTURE_LIMIT.saturating_sub(captured.len());
            captured.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
        tty::write(bytes);
    }

    /// Awal output proses (paling banyak 4 KiB).
    #[cfg_attr(not(feature = "ktest"), expect(dead_code, reason = "used by tests"))]
    pub fn output(&self) -> Vec<u8> {
        self.captured.lock().clone()
    }
}

/// Aksi bawaan sinyal: hentikan proses, atau abaikan (misalnya SIGCHLD).
/// Sinyal "stop" (SIGTSTP dan kawan-kawan) belum didukung dan diabaikan.
fn default_terminates(signal: u32) -> bool {
    const IGNORED_OR_STOP: [u32; 7] = [17, 18, 19, 20, 21, 22, 28];
    !IGNORED_OR_STOP.contains(&signal)
}

/// Mengirim `signal` ke semua proses di process group `pgid`.
pub fn signal_group(pgid: u32, signal: u32) {
    for process in processes_where(|p| p.pgid() == pgid) {
        process.send_signal(signal);
    }
}

fn processes_where(predicate: impl Fn(&Process) -> bool) -> Vec<Arc<Process>> {
    PROCESSES
        .lock()
        .values()
        .filter_map(Weak::upgrade)
        .filter(|p| p.exit_status.lock().is_none() && predicate(p))
        .collect()
}

fn find_process(pid: u32) -> Option<Arc<Process>> {
    PROCESSES.lock().get(&pid).and_then(Weak::upgrade)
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

/// Seperti [`spawn`], dengan `argv` dan `envp` sendiri. Proses baru memulai
/// session sendiri dan menjadi process group di depan konsol.
pub fn spawn_with(path: &str, argv: &[&str], envp: &[&str]) -> Result<Child, SpawnError> {
    let image = find_program("/", path).map_err(|error| match error {
        ProgramError::Lookup(_) => SpawnError::NotFound,
        ProgramError::NotExecutable => SpawnError::NotExecutable,
    })?;
    let mut space = AddressSpace::new().map_err(|_| SpawnError::OutOfMemory)?;
    let ctx = loader::load(&mut space, image, argv, envp).map_err(SpawnError::Load)?;
    let process = Process::new(path.rsplit('/').next().unwrap_or(path), None);
    tty::set_foreground_group(process.pgid());
    log::trace!(
        "process {} ({}) started from {path}",
        process.pid,
        process.name()
    );
    let exit = tasks::spawn(run_user_thread(process.clone(), space, Box::new(ctx)));
    Ok(Child { process, exit })
}

/// Membuat proses anak dari `parent` (`fork`): address space copy-on-write
/// dan register yang sama, kecuali RAX = 0.
fn fork(parent: &Arc<Process>, space: &mut AddressSpace, ctx: &UserContext) -> Option<u32> {
    let child_space = space.fork().ok()?;
    let child = Process::new(&parent.name(), Some(parent));
    let mut child_ctx = Box::new(ctx.clone());
    child_ctx.set_syscall_result(0);
    parent.children.lock().push(child.clone());
    let pid = child.pid;
    // Hasilnya diambil lewat `wait4`, bukan lewat handle task ini.
    drop(tasks::spawn(run_user_thread(child, child_space, child_ctx)));
    Some(pid)
}

/// Satu thread user: loop "masuk user mode, tangani trap".
async fn run_user_thread(
    process: Arc<Process>,
    mut space: AddressSpace,
    mut ctx: Box<UserContext>,
) -> ExitStatus {
    let mut slice_start = time::ticks();
    let mut last_fault = (0, 0);
    let status = loop {
        if let Some(signal) = process.killed_by() {
            break ExitStatus::Killed(KillReason::Signal(signal));
        }
        space.activate();
        let mut resched = false;
        match ctx.enter_user() {
            Trap::Syscall => {
                // Program maju sampai syscall: fault berikutnya di alamat yang
                // sama (misalnya stack yang kembali copy-on-write setelah
                // `fork`) bukan pengulangan.
                last_fault = (0, 0);
                if let Flow::Exit(code) = syscall::dispatch(&process, &mut space, &mut ctx).await {
                    break ExitStatus::Exited(code);
                }
            }
            // Handler interrupt sudah berjalan dan mungkin membangunkan task
            // lain (bottom-half): beri mereka giliran.
            Trap::Interrupt(_) => resched = true,
            Trap::PageFault { address, error } => {
                let access = if error.instruction_fetch() {
                    Access::Execute
                } else if error.write() {
                    Access::Write
                } else {
                    Access::Read
                };
                last_fault = if last_fault.0 == address {
                    (address, last_fault.1 + 1)
                } else {
                    (address, 1)
                };
                if last_fault.1 > REPEATED_FAULT_LIMIT
                    || space.resolve_fault(address, access).is_err()
                {
                    break ExitStatus::Killed(KillReason::Segfault { address, error });
                }
            }
            Trap::Exception { vector, .. } => {
                break ExitStatus::Killed(match vector {
                    VECTOR_INVALID_OPCODE => KillReason::IllegalInstruction,
                    13 => KillReason::GeneralProtection,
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
    // Memori dibebaskan dan fd ditutup sebelum induk diberi tahu, jadi
    // `wait4` yang kembali berarti sumber daya anak sudah kembali.
    drop(space);
    let files = core::mem::take(&mut *process.files.lock());
    drop(files);
    log::trace!("process {} ({}) {status}", process.pid, process.name());
    exit(&process, status);
    status
}

/// Mencatat status akhir, memindahkan anak-anak ke init, dan memberi tahu
/// induk.
fn exit(process: &Arc<Process>, status: ExitStatus) {
    *process.exit_status.lock() = Some(status);
    process.killed.set();

    let orphans = core::mem::take(&mut *process.children.lock());
    let init = find_process(1).filter(|init| !Arc::ptr_eq(init, process));
    for orphan in orphans {
        match &init {
            Some(init) => {
                *orphan.parent.lock() = Arc::downgrade(init);
                let exited = orphan.exit_status.lock().is_some();
                init.children.lock().push(orphan);
                if exited {
                    init.child_exited.notify_all();
                }
            }
            // Tanpa init, tidak ada yang mengambil statusnya.
            None => {
                *orphan.parent.lock() = Weak::new();
                if orphan.exit_status.lock().is_some() {
                    PROCESSES.lock().remove(&orphan.pid);
                }
            }
        }
    }

    match process.parent() {
        Some(parent) => {
            parent.child_exited.notify_all();
        }
        // Proses dari kernel: statusnya lewat `JoinHandle`, tidak ada zombie.
        None => {
            PROCESSES.lock().remove(&process.pid);
        }
    }
}

#[cfg(feature = "ktest")]
mod tests;

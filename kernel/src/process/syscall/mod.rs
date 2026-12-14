//! Syscall: ABI Linux x86_64.
//!
//! Nomor syscall di RAX, argumen di RDI, RSI, RDX, R10, R8, R9. Hasil di
//! RAX; nilai -1 sampai -4095 berarti `-errno`.

mod file;
mod info;
mod io;
mod memory;
mod process;
mod signal;

use arch::x86_64::user::UserContext;
use kasync::yield_now;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use super::Process;
use super::address_space::AddressSpace;

const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_OPEN: u64 = 2;
const SYS_CLOSE: u64 = 3;
const SYS_STAT: u64 = 4;
const SYS_FSTAT: u64 = 5;
const SYS_LSTAT: u64 = 6;
const SYS_POLL: u64 = 7;
const SYS_LSEEK: u64 = 8;
const SYS_MMAP: u64 = 9;
const SYS_MPROTECT: u64 = 10;
const SYS_MUNMAP: u64 = 11;
const SYS_BRK: u64 = 12;
const SYS_RT_SIGACTION: u64 = 13;
const SYS_RT_SIGPROCMASK: u64 = 14;
const SYS_IOCTL: u64 = 16;
const SYS_PREAD64: u64 = 17;
const SYS_PWRITE64: u64 = 18;
const SYS_READV: u64 = 19;
const SYS_WRITEV: u64 = 20;
const SYS_ACCESS: u64 = 21;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_MADVISE: u64 = 28;
const SYS_DUP: u64 = 32;
const SYS_DUP2: u64 = 33;
const SYS_NANOSLEEP: u64 = 35;
const SYS_GETPID: u64 = 39;
const SYS_CLONE: u64 = 56;
const SYS_FORK: u64 = 57;
const SYS_VFORK: u64 = 58;
const SYS_EXECVE: u64 = 59;
const SYS_EXIT: u64 = 60;
const SYS_WAIT4: u64 = 61;
const SYS_KILL: u64 = 62;
const SYS_UNAME: u64 = 63;
const SYS_FCNTL: u64 = 72;
const SYS_GETCWD: u64 = 79;
const SYS_CHDIR: u64 = 80;
const SYS_FCHDIR: u64 = 81;
const SYS_READLINK: u64 = 89;
const SYS_UMASK: u64 = 95;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_SETPGID: u64 = 109;
const SYS_GETPPID: u64 = 110;
const SYS_GETPGRP: u64 = 111;
const SYS_SETSID: u64 = 112;
const SYS_GETPGID: u64 = 121;
const SYS_GETSID: u64 = 124;
const SYS_SIGALTSTACK: u64 = 131;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_GETTID: u64 = 186;
const SYS_TKILL: u64 = 200;
const SYS_GETDENTS64: u64 = 217;
const SYS_TGKILL: u64 = 234;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_CLOCK_NANOSLEEP: u64 = 230;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_OPENAT: u64 = 257;
const SYS_NEWFSTATAT: u64 = 262;
const SYS_PPOLL: u64 = 271;
const SYS_READLINKAT: u64 = 267;
const SYS_FACCESSAT: u64 = 269;
const SYS_DUP3: u64 = 292;
const SYS_GETRANDOM: u64 = 318;
const SYS_FACCESSAT2: u64 = 439;

/// `AT_FDCWD`: path relatif terhadap cwd pada syscall `*at`.
const AT_FDCWD: i32 = -100;

/// Kode error Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Errno {
    Perm = 1,
    Noent = 2,
    Srch = 3,
    Intr = 4,
    Nxio = 6,
    Toobig = 7,
    Noexec = 8,
    Badf = 9,
    Child = 10,
    Nomem = 12,
    Acces = 13,
    Fault = 14,
    Exist = 17,
    Notdir = 20,
    Isdir = 21,
    Inval = 22,
    Mfile = 24,
    Notty = 25,
    Spipe = 29,
    Rofs = 30,
    Range = 34,
    Nametoolong = 36,
    Nosys = 38,
    Loop = 40,
}

impl From<vfs::Error> for Errno {
    fn from(error: vfs::Error) -> Self {
        match error {
            vfs::Error::NotFound => Self::Noent,
            vfs::Error::NotDirectory => Self::Notdir,
            vfs::Error::Loop => Self::Loop,
            vfs::Error::NameTooLong => Self::Nametoolong,
        }
    }
}

pub type SysResult = Result<u64, Errno>;

/// Apa yang terjadi setelah syscall selesai.
pub enum Flow {
    Continue,
    Exit(i32),
}

pub async fn dispatch(
    process: &Arc<Process>,
    space: &mut AddressSpace,
    ctx: &mut UserContext,
) -> Flow {
    let (number, args) = ctx.syscall_args();
    let [a0, a1, a2, a3, ..] = args;
    let result = match number {
        SYS_READ => io::read(process, space, a0, a1, a2).await,
        SYS_WRITE => io::write(process, space, a0, a1, a2),
        SYS_READV => io::readv(process, space, a0, a1, a2).await,
        SYS_WRITEV => io::writev(process, space, a0, a1, a2),
        SYS_PREAD64 => io::pread(process, space, a0, a1, a2, a3),
        SYS_PWRITE64 => io::pwrite(process, a0),
        SYS_LSEEK => io::lseek(process, a0, a1, a2),
        SYS_POLL => io::poll(process, space, a0, a1, a2).await,
        SYS_PPOLL => io::ppoll(process, space, a0, a1, a2).await,
        SYS_IOCTL => io::ioctl(process, space, a0, a1, a2),
        SYS_FCNTL => io::fcntl(process, a0, a1, a2),
        SYS_CLOSE => io::close(process, a0),
        SYS_DUP => io::dup(process, a0),
        SYS_DUP2 => io::dup2(process, a0, a1),
        SYS_DUP3 => io::dup3(process, a0, a1, a2),

        SYS_OPEN => file::openat(process, space, AT_FDCWD as u64, a0, a1),
        SYS_OPENAT => file::openat(process, space, a0, a1, a2),
        SYS_STAT => file::fstatat(process, space, AT_FDCWD as u64, a0, a1, 0),
        SYS_LSTAT => file::fstatat(
            process,
            space,
            AT_FDCWD as u64,
            a0,
            a1,
            file::AT_SYMLINK_NOFOLLOW,
        ),
        SYS_FSTAT => file::fstat(process, space, a0, a1),
        SYS_NEWFSTATAT => file::fstatat(process, space, a0, a1, a2, a3),
        SYS_GETDENTS64 => file::getdents64(process, space, a0, a1, a2),
        SYS_GETCWD => file::getcwd(process, space, a0, a1),
        SYS_CHDIR => file::chdir(process, space, a0),
        SYS_FCHDIR => file::fchdir(process, a0),
        SYS_READLINK => file::readlinkat(process, space, AT_FDCWD as u64, a0, a1, a2),
        SYS_READLINKAT => file::readlinkat(process, space, a0, a1, a2, a3),
        SYS_ACCESS => file::faccessat(process, space, AT_FDCWD as u64, a0, a1, 0),
        SYS_FACCESSAT => file::faccessat(process, space, a0, a1, a2, 0),
        SYS_FACCESSAT2 => file::faccessat(process, space, a0, a1, a2, a3),
        SYS_UMASK => Ok(u64::from(
            process
                .umask
                .swap(a0 as u32 & 0o777, core::sync::atomic::Ordering::Relaxed),
        )),

        SYS_BRK => Ok(space.set_brk(a0)),
        SYS_MMAP => memory::mmap(space, a0, a1, a2, a3),
        SYS_MUNMAP => memory::munmap(space, a0, a1),
        SYS_MPROTECT => memory::mprotect(space, a0, a1, a2),
        SYS_MADVISE => memory::madvise(space, a0, a1, a2),

        SYS_RT_SIGACTION => signal::rt_sigaction(process, space, a0, a1, a2, a3),
        SYS_RT_SIGPROCMASK => signal::rt_sigprocmask(process, space, a0, a1, a2, a3),
        SYS_SIGALTSTACK => signal::sigaltstack(process, space, a0, a1),

        SYS_FORK | SYS_VFORK => process::fork(process, space, ctx),
        SYS_CLONE => process::clone(process, space, ctx, a0),
        SYS_EXECVE => process::execve(process, space, ctx, a0, a1, a2),
        SYS_WAIT4 => process::wait4(process, space, a0, a1, a2).await,
        SYS_KILL => process::kill(process, a0, a1),
        SYS_TKILL => process::tgkill(process, u64::from(process.pid), a0, a1),
        SYS_TGKILL => process::tgkill(process, a0, a1, a2),
        SYS_SETPGID => process::setpgid(process, a0, a1),
        SYS_GETPGID => process::getpgid(process, a0),
        SYS_GETPGRP => Ok(u64::from(process.pgid())),
        SYS_SETSID => process::setsid(process),
        SYS_GETSID => process::getsid(process, a0),

        SYS_ARCH_PRCTL => info::arch_prctl(space, ctx, a0, a1),
        SYS_SET_TID_ADDRESS | SYS_GETPID | SYS_GETTID => Ok(u64::from(process.pid)),
        SYS_GETPPID => Ok(u64::from(process.ppid())),
        SYS_GETUID | SYS_GETEUID | SYS_GETGID | SYS_GETEGID => Ok(0),
        SYS_CLOCK_GETTIME => info::clock_gettime(space, a0, a1),
        SYS_NANOSLEEP => info::nanosleep(process, space, a0).await,
        SYS_CLOCK_NANOSLEEP => info::clock_nanosleep(process, space, a0, a1, a2).await,
        SYS_UNAME => info::uname(space, a0),
        SYS_GETRANDOM => info::getrandom(space, a0, a1),
        SYS_SCHED_YIELD => {
            yield_now().await;
            Ok(0)
        }
        // Belum ada thread, jadi keluar dari thread sama dengan keluar dari
        // proses.
        SYS_EXIT | SYS_EXIT_GROUP => return Flow::Exit((a0 & 0xff) as i32),
        _ => {
            log::debug!("pid {}: unsupported syscall {number}", process.pid);
            Err(Errno::Nosys)
        }
    };
    ctx.set_syscall_result(match result {
        Ok(value) => value,
        Err(errno) => (errno as u64).wrapping_neg(),
    });
    Flow::Continue
}

/// Membaca nilai `T` (struct `repr(C)` dari ABI Linux) dari memori user.
fn read_user<const N: usize>(space: &mut AddressSpace, addr: u64) -> Result<[u8; N], Errno> {
    let mut bytes = [0; N];
    space
        .copy_from_user(addr, &mut bytes)
        .map_err(|_| Errno::Fault)?;
    Ok(bytes)
}

fn write_user(space: &mut AddressSpace, addr: u64, bytes: &[u8]) -> Result<(), Errno> {
    space.copy_to_user(addr, bytes).map_err(|_| Errno::Fault)
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// Membaca string C dari memori user. `Err(Toobig)` jika lebih panjang dari
/// `max` byte.
fn read_c_string(space: &mut AddressSpace, addr: u64, max: usize) -> Result<String, Errno> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        // Membaca per potongan, tetapi berhenti di batas halaman supaya string
        // di ujung wilayah tidak membuat pembacaan melewati wilayah itu.
        let at = addr + bytes.len() as u64;
        let to_page_end = (4096 - (at % 4096)) as usize;
        let len = chunk.len().min(to_page_end);
        space
            .copy_from_user(at, &mut chunk[..len])
            .map_err(|_| Errno::Fault)?;
        if let Some(nul) = chunk[..len].iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&chunk[..nul]);
            break;
        }
        bytes.extend_from_slice(&chunk[..len]);
        if bytes.len() > max {
            return Err(Errno::Toobig);
        }
    }
    // Pohon file hanya berisi nama UTF-8, jadi path lain tidak mungkin ada.
    String::from_utf8(bytes).map_err(|_| Errno::Noent)
}

/// Membaca path dari memori user, dengan batas `PATH_MAX`.
fn read_path(space: &mut AddressSpace, addr: u64) -> Result<String, Errno> {
    read_c_string(space, addr, vfs::PATH_MAX - 1).map_err(|error| match error {
        Errno::Toobig => Errno::Nametoolong,
        error => error,
    })
}

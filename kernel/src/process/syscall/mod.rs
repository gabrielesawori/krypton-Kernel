//! Syscall: ABI Linux x86_64.
//!
//! Nomor syscall di RAX, argumen di RDI, RSI, RDX, R10, R8, R9. Hasil di
//! RAX; nilai -1 sampai -4095 berarti `-errno`.

mod info;
mod io;
mod memory;
mod process;
mod signal;

use arch::x86_64::user::UserContext;
use kasync::yield_now;

use alloc::sync::Arc;

use super::Process;
use super::address_space::AddressSpace;

const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_POLL: u64 = 7;
const SYS_MMAP: u64 = 9;
const SYS_MPROTECT: u64 = 10;
const SYS_MUNMAP: u64 = 11;
const SYS_BRK: u64 = 12;
const SYS_RT_SIGACTION: u64 = 13;
const SYS_RT_SIGPROCMASK: u64 = 14;
const SYS_IOCTL: u64 = 16;
const SYS_WRITEV: u64 = 20;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_MADVISE: u64 = 28;
const SYS_GETPID: u64 = 39;
const SYS_CLONE: u64 = 56;
const SYS_FORK: u64 = 57;
const SYS_VFORK: u64 = 58;
const SYS_EXECVE: u64 = 59;
const SYS_EXIT: u64 = 60;
const SYS_WAIT4: u64 = 61;
const SYS_KILL: u64 = 62;
const SYS_FCNTL: u64 = 72;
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
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_GETRANDOM: u64 = 318;

/// Kode error Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Errno {
    Perm = 1,
    Noent = 2,
    Srch = 3,
    Intr = 4,
    Toobig = 7,
    Noexec = 8,
    Badf = 9,
    Child = 10,
    Nomem = 12,
    Fault = 14,
    Exist = 17,
    Inval = 22,
    Notty = 25,
    Nosys = 38,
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
        SYS_WRITEV => io::writev(process, space, a0, a1, a2),
        SYS_POLL => io::poll(process, space, a0, a1, a2).await,
        SYS_IOCTL => io::ioctl(process, space, a0, a1, a2),
        SYS_FCNTL => io::fcntl(a0, a1),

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

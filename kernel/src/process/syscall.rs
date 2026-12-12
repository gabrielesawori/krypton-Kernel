//! Syscall: ABI Linux x86_64.
//!
//! Nomor syscall di RAX, argumen di RDI, RSI, RDX, R10, R8, R9. Hasil di
//! RAX; nilai -1 sampai -4095 berarti `-errno`.

use arch::x86_64::user::UserContext;
use kasync::yield_now;

use super::Process;
use super::address_space::AddressSpace;

const SYS_WRITE: u64 = 1;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_GETPID: u64 = 39;
const SYS_EXIT: u64 = 60;
const SYS_EXIT_GROUP: u64 = 231;

/// Kode error Linux.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
pub enum Errno {
    Badf = 9,
    Fault = 14,
    Nosys = 38,
}

/// Apa yang terjadi setelah syscall selesai.
pub enum Flow {
    Continue,
    Exit(i32),
}

pub async fn dispatch(process: &Process, space: &mut AddressSpace, ctx: &mut UserContext) -> Flow {
    let (number, args) = ctx.syscall_args();
    let result = match number {
        SYS_WRITE => sys_write(process, space, args[0], args[1], args[2]),
        SYS_SCHED_YIELD => {
            yield_now().await;
            Ok(0)
        }
        SYS_GETPID => Ok(u64::from(process.pid)),
        SYS_EXIT | SYS_EXIT_GROUP => return Flow::Exit((args[0] & 0xff) as i32),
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

/// `write(fd, buf, count)`: stdout dan stderr diteruskan ke log kernel.
fn sys_write(
    process: &Process,
    space: &AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> Result<u64, Errno> {
    if fd != 1 && fd != 2 {
        return Err(Errno::Badf);
    }
    // Seperti `access_ok` di Linux: seluruh rentang harus di ruang user.
    if buffer
        .checked_add(count)
        .is_none_or(|end| end > arch::x86_64::user::USER_END)
    {
        return Err(Errno::Fault);
    }
    let mut chunk = [0u8; 256];
    let mut written = 0;
    while written < count {
        let len = (count - written).min(chunk.len() as u64) as usize;
        if space
            .copy_from_user(buffer + written, &mut chunk[..len])
            .is_err()
        {
            // Seperti Linux: jika sebagian sudah tertulis, kembalikan
            // jumlahnya; jika belum ada, EFAULT.
            return if written == 0 {
                Err(Errno::Fault)
            } else {
                Ok(written)
            };
        }
        process.write_output(&chunk[..len]);
        written += len as u64;
    }
    Ok(written)
}

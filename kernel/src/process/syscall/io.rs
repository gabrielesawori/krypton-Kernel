//! I/O awal: hanya fd 0, 1, dan 2 (konsol) sampai ada VFS (v0.4). Output
//! diteruskan ke log kernel; belum ada sumber input, jadi `read` dari fd 0
//! langsung mendapat akhir file.

use alloc::vec::Vec;
use core::time::Duration;

use arch::x86_64::user::USER_END;

use super::{Errno, SysResult, read_user, u64_at, write_user};
use crate::process::Process;
use crate::process::address_space::AddressSpace;

const STDIN: u64 = 0;
const STDERR: u64 = 2;
const IOV_MAX: u64 = 1024;
const TIOCGWINSZ: u64 = 0x5413;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const O_RDWR: u64 = 2;
const POLLOUT: u16 = 0x004;
const POLLNVAL: u16 = 0x020;

fn is_console(fd: u64) -> bool {
    fd <= STDERR
}

/// Menulis `count` byte dari `buffer` ke konsol. Seperti Linux: jika
/// sebagian sudah tertulis saat pointer menjadi tidak sah, kembalikan
/// jumlahnya; jika belum ada yang tertulis, `EFAULT`.
fn write_console(process: &Process, space: &AddressSpace, buffer: u64, count: u64) -> SysResult {
    // Seperti `access_ok` di Linux: seluruh rentang harus di ruang user.
    if buffer.checked_add(count).is_none_or(|end| end > USER_END) {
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

pub fn write(
    process: &Process,
    space: &AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    if fd == STDIN || !is_console(fd) {
        return Err(Errno::Badf);
    }
    write_console(process, space, buffer, count)
}

/// `writev`: beberapa buffer sekaligus (`struct iovec { base, len }`).
pub fn writev(process: &Process, space: &AddressSpace, fd: u64, iov: u64, count: u64) -> SysResult {
    if fd == STDIN || !is_console(fd) {
        return Err(Errno::Badf);
    }
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let mut vectors = Vec::with_capacity(count as usize);
    for i in 0..count {
        let entry: [u8; 16] = read_user(space, iov + i * 16)?;
        vectors.push((u64_at(&entry, 0), u64_at(&entry, 8)));
    }
    let mut total = 0;
    for (base, len) in vectors {
        match write_console(process, space, base, len) {
            Ok(written) => {
                total += written;
                if written < len {
                    break;
                }
            }
            Err(error) if total == 0 => return Err(error),
            Err(_) => break,
        }
    }
    Ok(total)
}

/// `read`: belum ada input konsol, jadi fd 0 langsung akhir file.
pub fn read(fd: u64, _count: u64) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    Ok(0)
}

/// `ioctl`: hanya `TIOCGWINSZ` pada konsol, yang dipakai libc untuk
/// `isatty` dan lebar terminal.
pub fn ioctl(space: &AddressSpace, fd: u64, request: u64, arg: u64) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    match request {
        TIOCGWINSZ => {
            // struct winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }.
            let mut winsize = [0u8; 8];
            winsize[0..2].copy_from_slice(&25u16.to_le_bytes());
            winsize[2..4].copy_from_slice(&80u16.to_le_bytes());
            write_user(space, arg, &winsize)?;
            Ok(0)
        }
        _ => Err(Errno::Notty),
    }
}

pub fn fcntl(fd: u64, command: u64) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    match command {
        F_GETFD | F_SETFD | F_SETFL => Ok(0),
        F_GETFL => Ok(O_RDWR),
        _ => Err(Errno::Inval),
    }
}

/// `poll(fds, nfds, timeout_ms)`. Konsol selalu siap ditulis dan tidak
/// pernah siap dibaca; fd lain tidak sah (`POLLNVAL`).
pub async fn poll(
    process: &Process,
    space: &AddressSpace,
    fds: u64,
    count: u64,
    timeout: u64,
) -> SysResult {
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let mut ready = 0;
    for i in 0..count {
        let address = fds + i * 8;
        // struct pollfd { int fd; short events; short revents; }.
        let mut entry: [u8; 8] = read_user(space, address)?;
        let fd = i32::from_le_bytes(entry[0..4].try_into().unwrap());
        let events = u16::from_le_bytes(entry[4..6].try_into().unwrap());
        let revents = match fd {
            fd if fd < 0 => 0,
            // Belum ada input, jadi stdin tidak pernah `POLLIN`.
            0 => 0,
            1 | 2 => events & POLLOUT,
            _ => POLLNVAL,
        };
        entry[6..8].copy_from_slice(&revents.to_le_bytes());
        write_user(space, address, &entry)?;
        if revents != 0 {
            ready += 1;
        }
    }
    if ready > 0 || timeout == 0 {
        return Ok(ready);
    }
    // Tidak ada yang siap dan belum ada sumber input yang bisa membangunkan
    // kita. Tunggu batas waktunya (atau selamanya untuk -1) sambil tetap
    // bisa dihentikan.
    let timeout = timeout as i32;
    let mut waited = 0;
    loop {
        if process.is_killed() {
            return Err(Errno::Intr);
        }
        if timeout >= 0 && waited >= timeout {
            return Ok(0);
        }
        kasync::sleep(Duration::from_millis(10)).await;
        waited = waited.saturating_add(10);
    }
}

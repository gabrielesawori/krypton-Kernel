//! I/O awal: hanya fd 0, 1, dan 2, yang semuanya terminal konsol (TTY),
//! sampai ada VFS (v0.4).

use alloc::vec::Vec;
use core::time::Duration;

use ::tty::Termios;
use arch::x86_64::user::USER_END;
use kasync::{Either, select};

use super::{Errno, SysResult, read_user, u64_at, write_user};
use crate::process::Process;
use crate::process::address_space::AddressSpace;
use crate::tty as console;

const STDERR: u64 = 2;
const IOV_MAX: u64 = 1024;
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGWINSZ: u64 = 0x5413;
const FIONREAD: u64 = 0x541b;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const O_RDWR: u64 = 2;
const POLLIN: u16 = 0x001;
const POLLOUT: u16 = 0x004;
const POLLNVAL: u16 = 0x020;

fn is_console(fd: u64) -> bool {
    fd <= STDERR
}

/// Menulis `count` byte dari `buffer` ke konsol. Seperti Linux: jika
/// sebagian sudah tertulis saat pointer menjadi tidak sah, kembalikan
/// jumlahnya; jika belum ada yang tertulis, `EFAULT`.
fn write_console(
    process: &Process,
    space: &mut AddressSpace,
    buffer: u64,
    count: u64,
) -> SysResult {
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
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    write_console(process, space, buffer, count)
}

/// `writev`: beberapa buffer sekaligus (`struct iovec { base, len }`).
pub fn writev(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    iov: u64,
    count: u64,
) -> SysResult {
    if !is_console(fd) {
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

/// `read` dari konsol: menunggu input (satu baris di mode kanonik). Bisa
/// dibatalkan dengan menghentikan proses.
pub async fn read(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    if buffer.checked_add(count).is_none_or(|end| end > USER_END) {
        return Err(Errno::Fault);
    }
    let mut data = alloc::vec![0u8; count.min(4096) as usize];
    let n = console::read(&mut data, &process.killed)
        .await
        .map_err(|()| Errno::Intr)?;
    write_user(space, buffer, &data[..n])?;
    Ok(n as u64)
}

/// `ioctl` terminal: `termios`, ukuran jendela, dan process group di depan.
pub fn ioctl(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    request: u64,
    arg: u64,
) -> SysResult {
    if !is_console(fd) {
        return Err(Errno::Badf);
    }
    match request {
        TCGETS => {
            write_user(space, arg, &console::termios().to_bytes())?;
            Ok(0)
        }
        TCSETS | TCSETSW | TCSETSF => {
            let bytes: [u8; Termios::SIZE] = read_user(space, arg)?;
            console::set_termios(Termios::from_bytes(&bytes), request == TCSETSF);
            Ok(0)
        }
        TIOCGWINSZ => {
            // struct winsize { ws_row, ws_col, ws_xpixel, ws_ypixel }.
            let mut winsize = [0u8; 8];
            winsize[0..2].copy_from_slice(&25u16.to_le_bytes());
            winsize[2..4].copy_from_slice(&80u16.to_le_bytes());
            write_user(space, arg, &winsize)?;
            Ok(0)
        }
        TIOCGPGRP => {
            write_user(space, arg, &console::foreground_group().to_le_bytes())?;
            Ok(0)
        }
        TIOCSPGRP => {
            let pgid = u32::from_le_bytes(read_user(space, arg)?);
            console::set_foreground_group(pgid);
            Ok(0)
        }
        // Konsol sudah menjadi terminal pengendali semua proses.
        TIOCSCTTY => Ok(0),
        FIONREAD => {
            write_user(space, arg, &(console::pending() as u32).to_le_bytes())?;
            Ok(0)
        }
        _ => {
            log::debug!("pid {}: unsupported tty ioctl {request:#x}", process.pid);
            Err(Errno::Notty)
        }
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

/// Memeriksa `struct pollfd` di `fds` sekali; mengembalikan jumlah yang siap.
fn poll_once(space: &mut AddressSpace, fds: u64, count: u64) -> SysResult {
    let mut ready = 0;
    for i in 0..count {
        let address = fds + i * 8;
        // struct pollfd { int fd; short events; short revents; }.
        let mut entry: [u8; 8] = read_user(space, address)?;
        let fd = i32::from_le_bytes(entry[0..4].try_into().unwrap());
        let events = u16::from_le_bytes(entry[4..6].try_into().unwrap());
        let revents = match fd {
            fd if fd < 0 => 0,
            fd if is_console(fd as u64) => {
                let readable = if console::readable() { POLLIN } else { 0 };
                events & (readable | POLLOUT)
            }
            _ => POLLNVAL,
        };
        entry[6..8].copy_from_slice(&revents.to_le_bytes());
        write_user(space, address, &entry)?;
        if revents != 0 {
            ready += 1;
        }
    }
    Ok(ready)
}

/// `poll(fds, nfds, timeout_ms)`. Konsol selalu siap ditulis, dan siap
/// dibaca jika ada input.
pub async fn poll(
    process: &Process,
    space: &mut AddressSpace,
    fds: u64,
    count: u64,
    timeout: u64,
) -> SysResult {
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let timeout = timeout as i32;
    let deadline = (timeout > 0).then(|| crate::time::ticks() + timeout as u64);
    loop {
        let ready = poll_once(space, fds, count)?;
        if ready > 0 || timeout == 0 {
            return Ok(ready);
        }
        if deadline.is_some_and(|d| crate::time::ticks() >= d) {
            return Ok(0);
        }
        // Bangun saat ada input konsol (diperiksa berkala), saat batas
        // waktu habis, atau saat proses dihentikan.
        let wait = kasync::sleep(Duration::from_millis(10));
        if let Either::Right(()) = select(wait, process.killed.wait()).await {
            return Err(Errno::Intr);
        }
    }
}

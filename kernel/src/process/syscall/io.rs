//! I/O lewat fd: `read`, `write`, `lseek`, `poll`, `ioctl`, `fcntl`,
//! `close`, dan `dup`.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::time::Duration;

use ::tty::{Termios, Winsize};
use arch::x86_64::user::USER_END;
use kasync::{Either, select};

use super::{Errno, SysResult, read_user, u64_at, write_user};
use crate::fs::{Contents, Descriptor, Device, File, MAX_FDS};
use crate::process::Process;
use crate::process::address_space::AddressSpace;
use crate::tty as console;

const IOV_MAX: u64 = 1024;
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TCSETSW: u64 = 0x5403;
const TCSETSF: u64 = 0x5404;
const TIOCSCTTY: u64 = 0x540e;
const TIOCGPGRP: u64 = 0x540f;
const TIOCSPGRP: u64 = 0x5410;
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const FIONREAD: u64 = 0x541b;
const F_DUPFD: u64 = 0;
const F_GETFD: u64 = 1;
const F_SETFD: u64 = 2;
const F_GETFL: u64 = 3;
const F_SETFL: u64 = 4;
const F_DUPFD_CLOEXEC: u64 = 1030;
const FD_CLOEXEC: u64 = 1;
const O_CLOEXEC: u64 = 0o2_000_000;
const SEEK_SET: u64 = 0;
const SEEK_CUR: u64 = 1;
const SEEK_END: u64 = 2;
const POLLIN: u16 = 0x001;
const POLLOUT: u16 = 0x004;
const POLLNVAL: u16 = 0x020;

/// File terbuka di `fd`, atau `EBADF`.
pub(super) fn file(process: &Process, fd: u64) -> Result<Arc<File>, Errno> {
    process
        .files
        .lock()
        .get(u64::from(fd as u32))
        .map(|d| d.file.clone())
        .ok_or(Errno::Badf)
}

/// Seperti `access_ok` di Linux: seluruh rentang harus di ruang user.
fn check_range(buffer: u64, count: u64) -> Result<(), Errno> {
    if buffer.checked_add(count).is_none_or(|end| end > USER_END) {
        return Err(Errno::Fault);
    }
    Ok(())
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

fn write_file(
    process: &Process,
    space: &mut AddressSpace,
    file: &File,
    buffer: u64,
    count: u64,
) -> SysResult {
    if !file.writable() {
        return Err(Errno::Badf);
    }
    check_range(buffer, count)?;
    match file.contents() {
        Contents::Device(Device::Terminal) => write_console(process, space, buffer, count),
        Contents::Device(Device::Null | Device::Zero) => Ok(count),
        // Sistem file hanya-baca: file biasa tidak pernah terbuka untuk
        // ditulis, dan direktori tidak pernah bisa.
        Contents::Regular(_) | Contents::Directory => Err(Errno::Badf),
    }
}

/// Menyalin isi file biasa mulai `offset` ke user; mengembalikan jumlahnya.
fn read_regular(
    space: &mut AddressSpace,
    data: &[u8],
    offset: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    let start = offset.min(data.len() as u64) as usize;
    let n = (count as usize).min(data.len() - start);
    write_user(space, buffer, &data[start..start + n])?;
    Ok(n as u64)
}

async fn read_file(
    process: &Process,
    space: &mut AddressSpace,
    file: &File,
    buffer: u64,
    count: u64,
) -> SysResult {
    if !file.readable() {
        return Err(Errno::Badf);
    }
    check_range(buffer, count)?;
    match file.contents() {
        Contents::Device(Device::Terminal) => {
            let mut data = alloc::vec![0u8; count.min(4096) as usize];
            let n = console::read(&mut data, &process.killed)
                .await
                .map_err(|()| Errno::Intr)?;
            write_user(space, buffer, &data[..n])?;
            Ok(n as u64)
        }
        Contents::Device(Device::Null) => Ok(0),
        Contents::Device(Device::Zero) => {
            let zeros = [0u8; 256];
            let mut done = 0;
            while done < count {
                let n = (count - done).min(zeros.len() as u64);
                write_user(space, buffer + done, &zeros[..n as usize])?;
                done += n;
            }
            Ok(count)
        }
        Contents::Regular(data) => {
            let offset = file.offset();
            let n = read_regular(space, data, offset, buffer, count)?;
            file.set_offset(offset + n);
            Ok(n)
        }
        Contents::Directory => Err(Errno::Isdir),
    }
}

/// `read`: dari terminal menunggu input (satu baris di mode kanonik) dan
/// bisa dibatalkan dengan menghentikan proses.
pub async fn read(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    let file = file(process, fd)?;
    read_file(process, space, &file, buffer, count).await
}

pub fn write(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    let file = file(process, fd)?;
    write_file(process, space, &file, buffer, count)
}

/// Membaca array `struct iovec { base, len }`.
fn read_iovecs(space: &mut AddressSpace, iov: u64, count: u64) -> Result<Vec<(u64, u64)>, Errno> {
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let mut vectors = Vec::with_capacity(count as usize);
    for i in 0..count {
        let entry: [u8; 16] = read_user(space, iov + i * 16)?;
        vectors.push((u64_at(&entry, 0), u64_at(&entry, 8)));
    }
    Ok(vectors)
}

/// `readv`. musl membaca `FILE` lewat `readv` dengan dua buffer. Dari
/// perangkat (terminal), pembacaan berhenti setelah buffer pertama yang
/// terisi, karena pembacaan berikutnya bisa menunggu input baru.
pub async fn readv(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    iov: u64,
    count: u64,
) -> SysResult {
    let file = file(process, fd)?;
    let vectors = read_iovecs(space, iov, count)?;
    let stream = matches!(file.contents(), Contents::Device(_));
    let mut total = 0;
    for (base, len) in vectors {
        if len == 0 {
            continue;
        }
        match read_file(process, space, &file, base, len).await {
            Ok(n) => {
                total += n;
                if n < len || stream {
                    break;
                }
            }
            Err(error) if total == 0 => return Err(error),
            Err(_) => break,
        }
    }
    Ok(total)
}

/// `writev`: beberapa buffer sekaligus.
pub fn writev(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    iov: u64,
    count: u64,
) -> SysResult {
    let file = file(process, fd)?;
    let vectors = read_iovecs(space, iov, count)?;
    let mut total = 0;
    for (base, len) in vectors {
        match write_file(process, space, &file, base, len) {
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

/// `pread64`: membaca di `offset` tanpa mengubah offset file.
pub fn pread(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
    offset: u64,
) -> SysResult {
    let file = file(process, fd)?;
    if !file.readable() {
        return Err(Errno::Badf);
    }
    if (offset as i64) < 0 {
        return Err(Errno::Inval);
    }
    check_range(buffer, count)?;
    match file.contents() {
        Contents::Regular(data) => read_regular(space, data, offset, buffer, count),
        Contents::Directory => Err(Errno::Isdir),
        Contents::Device(_) => Err(Errno::Spipe),
    }
}

/// `pwrite64`: belum ada file yang bisa ditulis selain perangkat, dan
/// perangkat tidak bisa di-seek.
pub fn pwrite(process: &Process, fd: u64) -> SysResult {
    let file = file(process, fd)?;
    if !file.writable() {
        return Err(Errno::Badf);
    }
    Err(Errno::Spipe)
}

pub fn lseek(process: &Process, fd: u64, offset: u64, whence: u64) -> SysResult {
    let file = file(process, fd)?;
    let size = match file.contents() {
        Contents::Regular(data) => data.len() as i64,
        // Offset direktori adalah indeks entri berikutnya untuk `getdents64`.
        Contents::Directory => 0,
        // Seperti Linux: `/dev/null` dan `/dev/zero` selalu di posisi 0.
        Contents::Device(Device::Null | Device::Zero) => return Ok(0),
        Contents::Device(Device::Terminal) => return Err(Errno::Spipe),
    };
    let base = match whence {
        SEEK_SET => 0,
        SEEK_CUR => file.offset() as i64,
        SEEK_END if !file.is_directory() => size,
        _ => return Err(Errno::Inval),
    };
    let position = base.checked_add(offset as i64).ok_or(Errno::Inval)?;
    if position < 0 {
        return Err(Errno::Inval);
    }
    file.set_offset(position as u64);
    Ok(position as u64)
}

/// `ioctl`: hanya terminal yang punya ioctl untuk sekarang (`termios`,
/// ukuran jendela, dan process group di depan).
pub fn ioctl(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    request: u64,
    arg: u64,
) -> SysResult {
    let file = file(process, fd)?;
    let request = u64::from(request as u32);
    if !file.is_terminal() {
        return Err(Errno::Notty);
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
            write_user(space, arg, &console::winsize().to_bytes())?;
            Ok(0)
        }
        TIOCSWINSZ => {
            let bytes: [u8; Winsize::SIZE] = read_user(space, arg)?;
            console::set_winsize(Winsize::from_bytes(&bytes));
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

/// Memasang duplikat `file` di fd kosong terkecil mulai `min`.
fn install(process: &Process, file: Arc<File>, cloexec: bool, min: usize) -> SysResult {
    process
        .files
        .lock()
        .insert(Descriptor { file, cloexec }, min)
        .map(|fd| fd as u64)
        .ok_or(Errno::Mfile)
}

pub fn fcntl(process: &Process, fd: u64, command: u64, arg: u64) -> SysResult {
    let fd = u64::from(fd as u32);
    let file = file(process, fd)?;
    match command {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let min = usize::try_from(arg).ok().filter(|&m| m < MAX_FDS);
            let min = min.ok_or(Errno::Inval)?;
            install(process, file, command == F_DUPFD_CLOEXEC, min)
        }
        F_GETFD => {
            let files = process.files.lock();
            let descriptor = files.get(fd).ok_or(Errno::Badf)?;
            Ok(if descriptor.cloexec { FD_CLOEXEC } else { 0 })
        }
        F_SETFD => {
            let mut files = process.files.lock();
            files.get_mut(fd).ok_or(Errno::Badf)?.cloexec = arg & FD_CLOEXEC != 0;
            Ok(0)
        }
        F_GETFL => Ok(u64::from(file.flags())),
        F_SETFL => {
            file.set_status_flags(arg as u32);
            Ok(0)
        }
        _ => {
            log::debug!("pid {}: unsupported fcntl {command}", process.pid);
            Err(Errno::Inval)
        }
    }
}

pub fn close(process: &Process, fd: u64) -> SysResult {
    let descriptor = process.files.lock().remove(u64::from(fd as u32));
    // File terbuka dilepas di luar lock tabel fd.
    descriptor.map(|_| 0).ok_or(Errno::Badf)
}

pub fn dup(process: &Process, fd: u64) -> SysResult {
    let file = file(process, fd)?;
    install(process, file, false, 0)
}

/// `dup2`: jika `old` sama dengan `new`, cukup periksa `old`.
pub fn dup2(process: &Process, old: u64, new: u64) -> SysResult {
    if old as u32 == new as u32 {
        file(process, old)?;
        return Ok(u64::from(new as u32));
    }
    dup3(process, old, new, 0)
}

pub fn dup3(process: &Process, old: u64, new: u64, flags: u64) -> SysResult {
    if flags & !O_CLOEXEC != 0 || old as u32 == new as u32 {
        return Err(Errno::Inval);
    }
    let file = file(process, old)?;
    let new = new as u32 as usize;
    if new >= MAX_FDS {
        return Err(Errno::Badf);
    }
    let descriptor = Descriptor {
        file,
        cloexec: flags & O_CLOEXEC != 0,
    };
    let replaced = process.files.lock().replace(new, descriptor);
    drop(replaced);
    Ok(new as u64)
}

/// Memeriksa `struct pollfd` di `fds` sekali; mengembalikan jumlah yang siap.
fn poll_once(process: &Process, space: &mut AddressSpace, fds: u64, count: u64) -> SysResult {
    let mut ready = 0;
    for i in 0..count {
        let address = fds + i * 8;
        // struct pollfd { int fd; short events; short revents; }.
        let mut entry: [u8; 8] = read_user(space, address)?;
        let fd = i32::from_le_bytes(entry[0..4].try_into().unwrap());
        let events = u16::from_le_bytes(entry[4..6].try_into().unwrap());
        let revents = if fd < 0 {
            0
        } else {
            match file(process, fd as u64) {
                Ok(file) if file.is_terminal() => {
                    let readable = if console::readable() { POLLIN } else { 0 };
                    events & (readable | POLLOUT)
                }
                // File biasa, direktori, dan `/dev/null` selalu siap.
                Ok(_) => events & (POLLIN | POLLOUT),
                Err(_) => POLLNVAL,
            }
        };
        entry[6..8].copy_from_slice(&revents.to_le_bytes());
        write_user(space, address, &entry)?;
        if revents != 0 {
            ready += 1;
        }
    }
    Ok(ready)
}

/// `poll(fds, nfds, timeout_ms)`. Waktu negatif berarti menunggu tanpa
/// batas.
pub async fn poll(
    process: &Process,
    space: &mut AddressSpace,
    fds: u64,
    count: u64,
    timeout: u64,
) -> SysResult {
    let timeout = u64::try_from(timeout as i32)
        .ok()
        .map(Duration::from_millis);
    poll_until(process, space, fds, count, timeout).await
}

/// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: seperti `poll`, dengan
/// batas waktu `struct timespec` (NULL berarti tanpa batas). Mask sinyal
/// belum berpengaruh karena handler sinyal belum dijalankan.
pub async fn ppoll(
    process: &Process,
    space: &mut AddressSpace,
    fds: u64,
    count: u64,
    timeout: u64,
) -> SysResult {
    let timeout = if timeout == 0 {
        None
    } else {
        let bytes: [u8; 16] = read_user(space, timeout)?;
        let seconds = u64_at(&bytes, 0) as i64;
        let nanos = u64_at(&bytes, 8) as i64;
        if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
            return Err(Errno::Inval);
        }
        Some(Duration::new(seconds as u64, nanos as u32))
    };
    poll_until(process, space, fds, count, timeout).await
}

/// Terminal siap dibaca jika ada input; yang lain selalu siap.
async fn poll_until(
    process: &Process,
    space: &mut AddressSpace,
    fds: u64,
    count: u64,
    timeout: Option<Duration>,
) -> SysResult {
    if count > IOV_MAX {
        return Err(Errno::Inval);
    }
    let deadline = timeout.map(|t| crate::time::uptime() + t);
    loop {
        let ready = poll_once(process, space, fds, count)?;
        if ready > 0 || timeout == Some(Duration::ZERO) {
            return Ok(ready);
        }
        if deadline.is_some_and(|d| crate::time::uptime() >= d) {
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

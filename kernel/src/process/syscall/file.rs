//! Syscall berbasis path: `openat`, keluarga `stat`, `getdents64`, cwd,
//! `readlinkat`, dan `faccessat`.
//!
//! Semua proses berjalan sebagai root (uid 0), jadi izin baca dan tulis
//! tidak diperiksa; yang berlaku hanya sifat sistem file (hanya-baca) dan
//! bit eksekusi.

use alloc::string::String;
use alloc::vec::Vec;

use vfs::{FileType, NodeKind, Resolved, push_dirent64};

use super::io::file;
use super::{AT_FDCWD, Errno, SysResult, read_path, write_user};
use crate::fs::{self, Contents, Descriptor, Device, File, O_ACCMODE, O_RDONLY};
use crate::process::Process;
use crate::process::address_space::AddressSpace;

pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_EACCESS: u64 = 0x200;
const AT_NO_AUTOMOUNT: u64 = 0x800;
const AT_EMPTY_PATH: u64 = 0x1000;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_TRUNC: u64 = 0o1000;
const O_DIRECTORY: u64 = 0o200_000;
const O_NOFOLLOW: u64 = 0o400_000;
const O_CLOEXEC: u64 = 0o2_000_000;
const O_PATH: u64 = 0o10_000_000;
const X_OK: u64 = 1;
const W_OK: u64 = 2;
const R_OK: u64 = 4;
/// Batas data satu panggilan `getdents64`.
const GETDENTS_MAX: usize = 64 * 1024;

/// Direktori awal untuk path relatif pada syscall `*at`: cwd untuk
/// `AT_FDCWD`, atau direktori yang terbuka di `dirfd`.
fn base_dir(process: &Process, dirfd: u64, path: &str) -> Result<String, Errno> {
    if path.starts_with('/') {
        return Ok(String::from("/"));
    }
    if dirfd as i32 == AT_FDCWD {
        return Ok(process.cwd.lock().clone());
    }
    let file = file(process, dirfd)?;
    if !file.is_directory() {
        return Err(Errno::Notdir);
    }
    Ok(file.path.clone())
}

fn lookup_at(process: &Process, dirfd: u64, path: &str, follow: bool) -> Result<Resolved, Errno> {
    let base = base_dir(process, dirfd, path)?;
    fs::lookup(&base, path, follow).map_err(Errno::from)
}

/// `openat(dirfd, path, flags, mode)`. Sistem file hanya-baca: membuat atau
/// membuka file untuk ditulis menghasilkan `EROFS`.
pub fn openat(
    process: &Process,
    space: &mut AddressSpace,
    dirfd: u64,
    path: u64,
    flags: u64,
) -> SysResult {
    let path = read_path(space, path)?;
    // `O_PATH` hanya memberi pegangan ke node, tanpa akses baca atau tulis.
    let flags = if flags & O_PATH != 0 {
        flags & !(u64::from(O_ACCMODE) | O_TRUNC)
    } else {
        flags
    };
    let resolved = match lookup_at(process, dirfd, &path, flags & O_NOFOLLOW == 0) {
        Ok(_) if flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL => return Err(Errno::Exist),
        Ok(resolved) => resolved,
        Err(Errno::Noent) if flags & O_CREAT != 0 => return Err(Errno::Rofs),
        Err(error) => return Err(error),
    };
    let writing = flags as u32 & O_ACCMODE != O_RDONLY || flags & O_TRUNC != 0;
    let contents = match &resolved.node.kind {
        NodeKind::Directory(_) if writing => return Err(Errno::Isdir),
        NodeKind::Directory(_) => Contents::Directory,
        _ if flags & O_DIRECTORY != 0 => return Err(Errno::Notdir),
        // Symlink hanya sampai di sini dengan `O_NOFOLLOW`.
        NodeKind::Symlink(_) => return Err(Errno::Loop),
        NodeKind::File(_) if writing => return Err(Errno::Rofs),
        NodeKind::File(data) => Contents::Regular(data),
        NodeKind::CharDevice { major, minor } => {
            Contents::Device(Device::from_number(*major, *minor).ok_or(Errno::Nxio)?)
        }
    };
    let file = File::new(resolved, contents, flags as u32);
    let descriptor = Descriptor {
        file,
        cloexec: flags & O_CLOEXEC != 0,
    };
    process
        .files
        .lock()
        .insert(descriptor, 0)
        .map(|fd| fd as u64)
        .ok_or(Errno::Mfile)
}

pub fn fstat(process: &Process, space: &mut AddressSpace, fd: u64, buffer: u64) -> SysResult {
    let stat = file(process, fd)?.stat();
    write_user(space, buffer, &stat.to_bytes())?;
    Ok(0)
}

/// `newfstatat(dirfd, path, buf, flags)`; juga dipakai `stat` dan `lstat`.
pub fn fstatat(
    process: &Process,
    space: &mut AddressSpace,
    dirfd: u64,
    path: u64,
    buffer: u64,
    flags: u64,
) -> SysResult {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH | AT_NO_AUTOMOUNT) != 0 {
        return Err(Errno::Inval);
    }
    let path = read_path(space, path)?;
    let stat = if path.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd as i32 == AT_FDCWD {
            lookup_at(process, dirfd, ".", true)?.node.stat()
        } else {
            file(process, dirfd)?.stat()
        }
    } else {
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        lookup_at(process, dirfd, &path, follow)?.node.stat()
    };
    write_user(space, buffer, &stat.to_bytes())?;
    Ok(0)
}

/// `getdents64`: entri `.` dan `..`, lalu isi direktori menurut nama.
/// Offset file adalah indeks entri berikutnya.
pub fn getdents64(
    process: &Process,
    space: &mut AddressSpace,
    fd: u64,
    buffer: u64,
    count: u64,
) -> SysResult {
    let file = file(process, fd)?;
    let Some(node) = file.node.as_ref().filter(|_| file.is_directory()) else {
        return Err(Errno::Notdir);
    };
    let children = node.children().expect("directory node");
    let parent = fs::lookup(&file.path, "..", true).map_or(node.ino, |r| r.node.ino);
    let entries = [
        (".", node.ino, FileType::Directory),
        ("..", parent, FileType::Directory),
    ]
    .into_iter()
    .chain(
        children
            .iter()
            .map(|(name, child)| (name.as_str(), child.ino, child.file_type())),
    );

    let limit = usize::try_from(count).map_or(GETDENTS_MAX, |c| c.min(GETDENTS_MAX));
    let start = file.offset() as usize;
    let mut next = start;
    let mut out = Vec::new();
    for (index, (name, ino, file_type)) in entries.enumerate().skip(start) {
        if !push_dirent64(&mut out, limit, ino, index as u64 + 1, file_type, name) {
            if out.is_empty() {
                // Buffer terlalu kecil untuk satu entri pun.
                return Err(Errno::Inval);
            }
            break;
        }
        next = index + 1;
    }
    write_user(space, buffer, &out)?;
    file.set_offset(next as u64);
    Ok(out.len() as u64)
}

/// `getcwd`: mengembalikan panjang path termasuk NUL, seperti syscall Linux.
pub fn getcwd(process: &Process, space: &mut AddressSpace, buffer: u64, size: u64) -> SysResult {
    let mut path = process.cwd.lock().clone().into_bytes();
    path.push(0);
    if (size as usize) < path.len() {
        return Err(Errno::Range);
    }
    write_user(space, buffer, &path)?;
    Ok(path.len() as u64)
}

pub fn chdir(process: &Process, space: &mut AddressSpace, path: u64) -> SysResult {
    let path = read_path(space, path)?;
    let resolved = lookup_at(process, AT_FDCWD as u64, &path, true)?;
    if !resolved.node.is_dir() {
        return Err(Errno::Notdir);
    }
    *process.cwd.lock() = resolved.path;
    Ok(0)
}

pub fn fchdir(process: &Process, fd: u64) -> SysResult {
    let file = file(process, fd)?;
    if !file.is_directory() {
        return Err(Errno::Notdir);
    }
    *process.cwd.lock() = file.path.clone();
    Ok(0)
}

/// `readlinkat`: target symlink tanpa NUL, dipotong ke `size` byte.
pub fn readlinkat(
    process: &Process,
    space: &mut AddressSpace,
    dirfd: u64,
    path: u64,
    buffer: u64,
    size: u64,
) -> SysResult {
    let path = read_path(space, path)?;
    if size as i32 <= 0 {
        return Err(Errno::Inval);
    }
    let resolved = lookup_at(process, dirfd, &path, false)?;
    let NodeKind::Symlink(target) = &resolved.node.kind else {
        return Err(Errno::Inval);
    };
    let n = target.len().min(size as u32 as usize);
    write_user(space, buffer, &target.as_bytes()[..n])?;
    Ok(n as u64)
}

/// `faccessat2(dirfd, path, mode, flags)`; juga `access` dan `faccessat`.
pub fn faccessat(
    process: &Process,
    space: &mut AddressSpace,
    dirfd: u64,
    path: u64,
    mode: u64,
    flags: u64,
) -> SysResult {
    if mode & !(X_OK | W_OK | R_OK) != 0
        || flags & !(AT_SYMLINK_NOFOLLOW | AT_EACCESS | AT_EMPTY_PATH) != 0
    {
        return Err(Errno::Inval);
    }
    let path = read_path(space, path)?;
    let node = if path.is_empty() && flags & AT_EMPTY_PATH != 0 && dirfd as i32 != AT_FDCWD {
        file(process, dirfd)?.node.clone().ok_or(Errno::Noent)?
    } else {
        lookup_at(process, dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?.node
    };
    if mode & W_OK != 0 && !matches!(node.kind, NodeKind::CharDevice { .. }) {
        return Err(Errno::Rofs);
    }
    // Root pun butuh salah satu bit x untuk menjalankan file.
    if mode & X_OK != 0 && !node.is_dir() && node.permissions & 0o111 == 0 {
        return Err(Errno::Acces);
    }
    Ok(0)
}

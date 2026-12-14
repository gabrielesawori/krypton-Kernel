//! Memeriksa syscall sistem file di atas initramfs: `open`/`openat`,
//! `read`/`pread`/`lseek`, keluarga `stat`, `getdents64`, `dup*`/`fcntl`,
//! cwd, symlink, perangkat karakter, `access`, `uname`, `nanosleep`,
//! `umask`, dan fd yang diwariskan lewat `execve`.
//!
//! Pemeriksaan yang gagal mencetak barisnya lalu keluar dengan kode 1.
//! Dijalankan dengan argumen `exec-child`, program ini memeriksa keadaan
//! yang ditinggalkan induknya sebelum `execve`.

#![no_std]
#![no_main]

use core::ptr::null;

use testprogs::*;

testprogs::entry!(main);

/// Pemeriksaan yang gagal: nomor baris di file ini.
type Check = Result<(), u32>;

macro_rules! check {
    ($cond:expr) => {
        if !$cond {
            println!(
                "files: check failed at line {}: {}",
                line!(),
                stringify!($cond)
            );
            return Err(line!());
        }
    };
}

/// Fd yang dibiarkan terbuka untuk anak hasil `execve`.
const INHERITED_FD: u64 = 10;
/// Fd dengan `FD_CLOEXEC`, yang harus tertutup setelah `execve`.
const CLOEXEC_FD: u64 = 11;
const TCGETS: u64 = 0x5401;
const ELF_MAGIC: &[u8] = b"\x7fELF";

fn main() -> i32 {
    let exec_child = args().nth(1) == Some(c"exec-child");
    let result = if exec_child {
        exec_child_checks()
    } else {
        all_checks()
    };
    match result {
        Ok(()) if exec_child => 0,
        Ok(()) => {
            println!("files ok");
            0
        }
        Err(_) => 1,
    }
}

fn all_checks() -> Check {
    reading_regular_files()?;
    open_errors()?;
    directory_listing()?;
    duplicated_descriptors()?;
    working_directory()?;
    symlinks()?;
    devices()?;
    access_checks()?;
    system_info()?;
    exec_keeps_descriptors()?;
    Ok(())
}

/// `getcwd` sebagai `&[u8]` tanpa NUL.
fn cwd(buffer: &mut [u8; 64]) -> &[u8] {
    let n = getcwd(buffer);
    if n <= 0 {
        return b"";
    }
    &buffer[..n as usize - 1]
}

fn reading_regular_files() -> Check {
    let fd = open(c"/bin/hello", O_RDONLY);
    check!(fd >= 3);
    let fd = fd as u64;
    let mut magic = [0u8; 4];
    check!(read(fd, &mut magic) == 4);
    check!(magic == ELF_MAGIC);
    check!(lseek(fd, 0, SEEK_CUR) == 4);

    let mut st = Stat::default();
    check!(fstat(fd, &mut st) == 0);
    check!(st.file_type() == S_IFREG);
    check!(st.mode & 0o111 != 0);
    check!(st.size > 64);
    check!(lseek(fd, 0, SEEK_END) == st.size);
    // Di akhir file, `read` mengembalikan 0.
    check!(read(fd, &mut magic) == 0);
    check!(lseek(fd, -3, SEEK_END) == st.size - 3);
    check!(lseek(fd, -1, SEEK_SET) == -EINVAL);
    check!(lseek(fd, 0, 99) == -EINVAL);

    // `pread` tidak memakai atau menggeser offset file.
    let mut elf = [0u8; 3];
    check!(pread(fd, &mut elf, 1) == 3);
    check!(&elf == b"ELF");
    check!(lseek(fd, 0, SEEK_CUR) == st.size - 3);

    check!(write(fd, b"x") == -EBADF);
    check!(close(fd) == 0);
    check!(close(fd) == -EBADF);
    check!(read(fd, &mut magic) == -EBADF);
    Ok(())
}

fn open_errors() -> Check {
    check!(open(c"/nope", O_RDONLY) == -ENOENT);
    check!(open(c"/bin/hello/x", O_RDONLY) == -ENOTDIR);
    check!(open(c"/bin/hello", O_WRONLY) == -EROFS);
    check!(open(c"/bin", O_RDWR) == -EISDIR);
    check!(open(c"/bin/hello", O_DIRECTORY) == -ENOTDIR);
    check!(open(c"/new", O_CREAT | O_WRONLY) == -EROFS);
    check!(open(c"/bin/hello", O_CREAT | O_EXCL) == -EEXIST);
    check!(open(c"", O_RDONLY) == -ENOENT);
    // Komponen terakhir yang berupa symlink ditolak dengan `O_NOFOLLOW`.
    check!(open(c"/bin/sh", O_NOFOLLOW) == -ELOOP);

    let dir = open(c"/bin", O_RDONLY | O_DIRECTORY);
    check!(dir >= 0);
    let mut byte = [0u8; 1];
    check!(read(dir as u64, &mut byte) == -EISDIR);
    check!(close(dir as u64) == 0);

    let file = open(c"/bin/hello", O_RDONLY);
    check!(file >= 0);
    let mut buffer = [0u8; 64];
    check!(getdents64(file as u64, &mut buffer) == -ENOTDIR);
    check!(openat(file, c"x", O_RDONLY) == -ENOTDIR);
    check!(close(file as u64) == 0);
    Ok(())
}

fn directory_listing() -> Check {
    let fd = open(c"/bin", O_RDONLY | O_DIRECTORY);
    check!(fd >= 0);
    let fd = fd as u64;
    let mut st = Stat::default();
    check!(fstat(fd, &mut st) == 0);
    check!(st.file_type() == S_IFDIR);
    let bin_ino = st.ino;

    let mut buffer = [0u8; 4096];
    let (mut dot, mut dotdot, mut hello, mut sh) = (false, false, false, false);
    let mut entries = 0;
    // Nama terakhir yang dilihat (selain `.`, `..`, `hello`, dan `sh`).
    let (mut previous, mut previous_len) = ([0u8; 256], 0);
    loop {
        let n = getdents64(fd, &mut buffer);
        check!(n >= 0);
        if n == 0 {
            break;
        }
        for entry in dir_entries(&buffer[..n as usize]) {
            entries += 1;
            match entry.name {
                b"." => dot = entry.ino == bin_ino && entry.file_type == DT_DIR,
                b".." => dotdot = entry.ino == 1 && entry.file_type == DT_DIR,
                b"hello" => hello = entry.file_type == DT_REG,
                b"sh" => sh = entry.file_type == DT_LNK,
                name => {
                    // Isi direktori urut menurut nama, setelah `.` dan `..`.
                    check!(name > &previous[..previous_len]);
                    previous_len = name.len().min(previous.len());
                    previous[..previous_len].copy_from_slice(&name[..previous_len]);
                }
            }
        }
    }
    check!(dot && dotdot && hello && sh);
    check!(entries > 10);

    // Kembali ke awal; buffer yang hanya muat satu entri.
    check!(lseek(fd, 0, SEEK_SET) == 0);
    check!(getdents64(fd, &mut buffer[..8]) == -EINVAL);
    let n = getdents64(fd, &mut buffer[..24]);
    check!(n == 24);
    let first = dir_entries(&buffer[..24]).next();
    check!(first.is_some_and(|e| e.name == b"." && e.offset == 1));
    let n = getdents64(fd, &mut buffer[..24]);
    check!(n == 24);
    check!(
        dir_entries(&buffer[..24])
            .next()
            .is_some_and(|e| e.name == b"..")
    );
    check!(lseek(fd, 0, SEEK_CUR) == 2);
    check!(close(fd) == 0);
    Ok(())
}

fn duplicated_descriptors() -> Check {
    let fd = open(c"/bin/hello", O_RDONLY);
    check!(fd >= 0);
    let fd = fd as u64;
    let mut magic = [0u8; 4];
    check!(read(fd, &mut magic) == 4);

    // Salinan berbagi offset dan flag status, tetapi `FD_CLOEXEC` milik
    // masing-masing fd.
    let copy = dup(fd);
    check!(copy > fd as i64);
    let copy = copy as u64;
    check!(lseek(copy, 0, SEEK_CUR) == 4);
    check!(lseek(copy, 1, SEEK_SET) == 1);
    check!(lseek(fd, 0, SEEK_CUR) == 1);
    check!(fcntl(copy, F_GETFD, 0) == 0);
    check!(fcntl(copy, F_GETFL, 0) & 3 == O_RDONLY as i64);

    let high = fcntl(fd, F_DUPFD_CLOEXEC, 20);
    check!(high >= 20);
    check!(fcntl(high as u64, F_GETFD, 0) == FD_CLOEXEC as i64);
    check!(fcntl(high as u64, F_SETFD, 0) == 0);
    check!(fcntl(high as u64, F_GETFD, 0) == 0);

    check!(dup2(fd, fd) == fd as i64);
    check!(dup3(fd, fd, 0) == -EINVAL);
    check!(dup2(fd, 50) == 50);
    check!(lseek(50, 0, SEEK_CUR) == 1);
    check!(dup3(fd, 51, O_CLOEXEC) == 51);
    check!(fcntl(51, F_GETFD, 0) == FD_CLOEXEC as i64);
    check!(dup2(99, 52) == -EBADF);
    check!(fcntl(77, F_GETFD, 0) == -EBADF);

    // Menutup satu salinan tidak menutup yang lain.
    for extra in [copy, high as u64, 50, 51] {
        check!(close(extra) == 0);
    }
    check!(close(50) == -EBADF);
    check!(read(fd, &mut magic) == 4);
    check!(close(fd) == 0);
    Ok(())
}

fn working_directory() -> Check {
    let mut buffer = [0u8; 64];
    check!(cwd(&mut buffer) == b"/");
    check!(getcwd(&mut buffer[..1]) == -ERANGE);

    // cwd disimpan dalam bentuk kanonik: `/usr/bin` adalah symlink ke `/bin`.
    check!(chdir(c"/usr/bin") == 0);
    check!(cwd(&mut buffer) == b"/bin");
    let fd = open(c"hello", O_RDONLY);
    check!(fd >= 0);
    check!(close(fd as u64) == 0);
    check!(open(c"./sh/..", O_RDONLY) == -ENOTDIR);
    check!(chdir(c"..") == 0);
    check!(cwd(&mut buffer) == b"/");
    check!(chdir(c"/bin/hello") == -ENOTDIR);
    check!(chdir(c"/nope") == -ENOENT);
    check!(cwd(&mut buffer) == b"/");

    // Path relatif di `openat` dimulai dari `dirfd`.
    let usr = open(c"/usr", O_RDONLY | O_DIRECTORY);
    check!(usr >= 0);
    let fd = openat(usr, c"bin/hello", O_RDONLY);
    check!(fd >= 0);
    check!(close(fd as u64) == 0);
    check!(openat(usr, c"hello", O_RDONLY) == -ENOENT);
    // Path absolut mengabaikan `dirfd`, juga yang tidak sah.
    let fd = openat(999, c"/bin/hello", O_RDONLY);
    check!(fd >= 0);
    check!(close(fd as u64) == 0);
    let fd = openat(AT_FDCWD, c"bin/hello", O_RDONLY);
    check!(fd >= 0);
    check!(close(fd as u64) == 0);

    check!(fchdir(usr as u64) == 0);
    check!(cwd(&mut buffer) == b"/usr");
    check!(close(usr as u64) == 0);
    check!(chdir(c"/") == 0);
    Ok(())
}

fn symlinks() -> Check {
    let mut buffer = [0u8; 64];
    check!(readlink(c"/bin/sh", &mut buffer) == 7);
    check!(&buffer[..7] == b"busybox");
    // Hasilnya dipotong ke ukuran buffer, tanpa NUL.
    check!(readlink(c"/bin/sh", &mut buffer[..3]) == 3);
    check!(readlink(c"/usr/bin", &mut buffer) == 6);
    check!(&buffer[..6] == b"../bin");
    check!(readlink(c"/bin/hello", &mut buffer) == -EINVAL);
    check!(readlink(c"/nope", &mut buffer) == -ENOENT);

    let (mut link, mut target, mut busybox) = (Stat::default(), Stat::default(), Stat::default());
    check!(lstat(c"/bin/sh", &mut link) == 0);
    check!(link.file_type() == S_IFLNK);
    check!(link.size == 7);
    check!(stat(c"/bin/sh", &mut target) == 0);
    check!(stat(c"/bin/busybox", &mut busybox) == 0);
    check!(target.file_type() == S_IFREG);
    check!(target.ino == busybox.ino && target.ino != link.ino);

    // Symlink di tengah path selalu diikuti.
    let (mut via_usr, mut direct) = (Stat::default(), Stat::default());
    check!(lstat(c"/usr/bin/hello", &mut via_usr) == 0);
    check!(stat(c"/bin/hello", &mut direct) == 0);
    check!(via_usr.ino == direct.ino);
    check!(stat(c"/bin/hello/", &mut direct) == -ENOTDIR);
    Ok(())
}

fn devices() -> Check {
    let null = open(c"/dev/null", O_RDWR);
    check!(null >= 0);
    let null = null as u64;
    let mut buffer = [0xffu8; 8];
    check!(write(null, b"hello") == 5);
    check!(read(null, &mut buffer) == 0);
    check!(lseek(null, 100, SEEK_SET) == 0);
    check!(pread(null, &mut buffer, 0) == -ESPIPE);
    let mut st = Stat::default();
    check!(fstat(null, &mut st) == 0);
    check!(st.file_type() == S_IFCHR);
    check!(st.rdev == (1 << 8) | 3);
    check!(close(null) == 0);

    let zero = open(c"/dev/zero", O_RDONLY);
    check!(zero >= 0);
    check!(read(zero as u64, &mut buffer) == 8);
    check!(buffer == [0; 8]);
    check!(close(zero as u64) == 0);

    let tty = open(c"/dev/tty", O_RDWR);
    check!(tty >= 0);
    let mut termios = [0u8; 60];
    // SAFETY: `TCGETS` menulis `struct termios` (60 byte) ke `termios`.
    check!(unsafe { ioctl(tty as u64, TCGETS, termios.as_mut_ptr() as u64) } == 0);
    check!(lseek(tty as u64, 0, SEEK_CUR) == -ESPIPE);
    check!(close(tty as u64) == 0);

    let file = open(c"/bin/hello", O_RDONLY);
    check!(file >= 0);
    // SAFETY: `TCGETS` ke file biasa ditolak sebelum menulis apa pun.
    check!(unsafe { ioctl(file as u64, TCGETS, termios.as_mut_ptr() as u64) } == -ENOTTY);
    check!(close(file as u64) == 0);
    Ok(())
}

fn access_checks() -> Check {
    check!(access(c"/bin/hello", X_OK | R_OK) == 0);
    check!(access(c"/bin/sh", X_OK) == 0);
    check!(access(c"/bin", X_OK) == 0);
    check!(access(c"/bin/hello", W_OK) == -EROFS);
    check!(access(c"/dev/null", R_OK | W_OK) == 0);
    check!(access(c"/dev/null", X_OK) == -EACCES);
    check!(access(c"/nope", F_OK) == -ENOENT);
    check!(access(c"/bin/hello", 8) == -EINVAL);
    Ok(())
}

fn system_info() -> Check {
    // SAFETY: `Utsname` hanya berisi array byte; nol adalah nilai sah.
    let mut uts: Utsname = unsafe { core::mem::zeroed() };
    check!(uname(&mut uts) == 0);
    check!(uts_field(&uts.sysname) == b"Krypton");
    check!(uts_field(&uts.machine) == b"x86_64");
    check!(!uts_field(&uts.release).is_empty());

    let (mut before, mut after) = (Timespec::default(), Timespec::default());
    check!(clock_gettime(CLOCK_MONOTONIC, &mut before) == 0);
    check!(nanosleep(&Timespec::from_millis(20)) == 0);
    check!(clock_gettime(CLOCK_MONOTONIC, &mut after) == 0);
    check!(after.as_nanos() - before.as_nanos() >= 20_000_000);
    check!(
        nanosleep(&Timespec {
            sec: 0,
            nsec: 1_000_000_000
        }) == -EINVAL
    );

    check!(umask(0o077) == 0o022);
    check!(umask(0o022) == 0o077);
    Ok(())
}

/// Menunggu anak `pid` dan mengembalikan kode exit-nya.
fn wait_exit_code(pid: i64) -> Option<i32> {
    let mut status = -1;
    if wait4(pid, &mut status, 0) != pid || status & 0x7f != 0 {
        return None;
    }
    Some((status >> 8) & 0xff)
}

fn exec_keeps_descriptors() -> Check {
    let argv = [
        c"files".as_ptr().cast::<u8>(),
        c"exec-child".as_ptr().cast(),
        null(),
    ];
    let envp = [null()];

    let pid = fork();
    check!(pid >= 0);
    if pid == 0 {
        let code = (|| -> Check {
            let null = open(c"/dev/null", O_RDONLY);
            check!(null >= 0 && dup2(null as u64, INHERITED_FD) == INHERITED_FD as i64);
            check!(dup3(null as u64, CLOEXEC_FD, O_CLOEXEC) == CLOEXEC_FD as i64);
            check!(chdir(c"/usr/bin") == 0);
            // Path relatif terhadap cwd anak.
            // SAFETY: path, argv, dan envp berakhiran NUL dan NULL.
            let error = unsafe { execve(c"./files".to_bytes_with_nul(), &argv, &envp) };
            println!("files: execve failed: {error}");
            Err(line!())
        })();
        exit(if code.is_ok() { 0 } else { 1 });
    }
    check!(wait_exit_code(pid) == Some(0));

    // Hanya file biasa yang bisa dijalankan.
    for path in [c"/dev/null", c"/bin"] {
        // SAFETY: path, argv, dan envp berakhiran NUL dan NULL.
        let error = unsafe { execve(path.to_bytes_with_nul(), &argv, &envp) };
        check!(error == -EACCES);
    }
    // SAFETY: seperti di atas.
    let error = unsafe { execve(c"/nope".to_bytes_with_nul(), &argv, &envp) };
    check!(error == -ENOENT);
    Ok(())
}

/// Dijalankan lewat `execve` oleh [`exec_keeps_descriptors`].
fn exec_child_checks() -> Check {
    check!(args().next() == Some(c"files"));
    check!(fcntl(INHERITED_FD, F_GETFD, 0) == 0);
    let mut st = Stat::default();
    check!(fstat(INHERITED_FD, &mut st) == 0 && st.file_type() == S_IFCHR);
    check!(fcntl(CLOEXEC_FD, F_GETFD, 0) == -EBADF);
    // cwd tetap setelah `execve`.
    let mut buffer = [0u8; 64];
    check!(cwd(&mut buffer) == b"/bin");
    Ok(())
}

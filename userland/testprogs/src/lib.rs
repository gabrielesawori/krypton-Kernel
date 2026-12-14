//! Runtime kecil untuk program uji user mode: titik masuk `_start`,
//! syscall mentah (ABI Linux x86_64), `print!`, dan panic handler.
//!
//! Setiap program memakai [`entry!`] untuk menunjuk fungsi utamanya; nilai
//! kembaliannya menjadi kode exit. Argumen program tersedia lewat [`args`].

#![no_std]

use core::arch::{asm, global_asm};
use core::ffi::{CStr, c_char};
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicPtr, Ordering};

pub const SYS_READ: u64 = 0;
pub const SYS_WRITE: u64 = 1;
pub const SYS_OPEN: u64 = 2;
pub const SYS_CLOSE: u64 = 3;
pub const SYS_FSTAT: u64 = 5;
pub const SYS_LSEEK: u64 = 8;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MPROTECT: u64 = 10;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_IOCTL: u64 = 16;
pub const SYS_PREAD64: u64 = 17;
pub const SYS_ACCESS: u64 = 21;
pub const SYS_DUP: u64 = 32;
pub const SYS_DUP2: u64 = 33;
pub const SYS_NANOSLEEP: u64 = 35;
pub const SYS_MADVISE: u64 = 28;
pub const SYS_SCHED_YIELD: u64 = 24;
pub const SYS_GETPID: u64 = 39;
pub const SYS_FORK: u64 = 57;
pub const SYS_EXECVE: u64 = 59;
pub const SYS_EXIT: u64 = 60;
pub const SYS_WAIT4: u64 = 61;
pub const SYS_KILL: u64 = 62;
pub const SYS_UNAME: u64 = 63;
pub const SYS_FCNTL: u64 = 72;
pub const SYS_GETCWD: u64 = 79;
pub const SYS_CHDIR: u64 = 80;
pub const SYS_FCHDIR: u64 = 81;
pub const SYS_READLINK: u64 = 89;
pub const SYS_UMASK: u64 = 95;
pub const SYS_GETPPID: u64 = 110;
pub const SYS_GETDENTS64: u64 = 217;
pub const SYS_CLOCK_GETTIME: u64 = 228;
pub const SYS_EXIT_GROUP: u64 = 231;
pub const SYS_OPENAT: u64 = 257;
pub const SYS_NEWFSTATAT: u64 = 262;
pub const SYS_DUP3: u64 = 292;

pub const ENOENT: i64 = 2;
pub const ESRCH: i64 = 3;
pub const EBADF: i64 = 9;
pub const ECHILD: i64 = 10;
pub const ENOMEM: i64 = 12;
pub const EACCES: i64 = 13;
pub const EFAULT: i64 = 14;
pub const EEXIST: i64 = 17;
pub const ENOTDIR: i64 = 20;
pub const EISDIR: i64 = 21;
pub const EINVAL: i64 = 22;
pub const ENOTTY: i64 = 25;
pub const ESPIPE: i64 = 29;
pub const EROFS: i64 = 30;
pub const ERANGE: i64 = 34;
pub const ENOSYS: i64 = 38;
pub const ELOOP: i64 = 40;

pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_RDWR: u64 = 2;
pub const O_CREAT: u64 = 0o100;
pub const O_EXCL: u64 = 0o200;
pub const O_DIRECTORY: u64 = 0o200_000;
pub const O_NOFOLLOW: u64 = 0o400_000;
pub const O_CLOEXEC: u64 = 0o2_000_000;
pub const AT_FDCWD: i64 = -100;
pub const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
pub const SEEK_SET: u64 = 0;
pub const SEEK_CUR: u64 = 1;
pub const SEEK_END: u64 = 2;
pub const F_GETFD: u64 = 1;
pub const F_SETFD: u64 = 2;
pub const F_GETFL: u64 = 3;
pub const F_DUPFD_CLOEXEC: u64 = 1030;
pub const FD_CLOEXEC: u64 = 1;
pub const F_OK: u64 = 0;
pub const X_OK: u64 = 1;
pub const W_OK: u64 = 2;
pub const R_OK: u64 = 4;
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFCHR: u32 = 0o020_000;
pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFREG: u32 = 0o100_000;
pub const S_IFLNK: u32 = 0o120_000;
pub const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;
pub const CLOCK_MONOTONIC: u64 = 1;

pub const PROT_NONE: u64 = 0;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
pub const MADV_DONTNEED: u64 = 4;
pub const WNOHANG: u64 = 1;
pub const SIGKILL: u64 = 9;
pub const SIGSEGV: u64 = 11;
pub const SIGTERM: u64 = 15;

/// Syscall dengan sampai tiga argumen. Hasil negatif adalah `-errno`.
///
/// # Safety
///
/// Argumen harus sah untuk syscall `nr` (misalnya pointer ke buffer yang
/// valid), kecuali jika memang sengaja menguji penolakan kernel.
pub unsafe fn syscall3(nr: u64, a: u64, b: u64, c: u64) -> i64 {
    let ret: i64;
    // SAFETY: dijamin pemanggil. `syscall` menimpa RCX dan R11.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr as i64 => ret,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

/// Syscall dengan sampai enam argumen.
///
/// # Safety
///
/// Seperti [`syscall3`].
pub unsafe fn syscall6(nr: u64, args: [u64; 6]) -> i64 {
    let ret: i64;
    // SAFETY: dijamin pemanggil. `syscall` menimpa RCX dan R11.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr as i64 => ret,
            in("rdi") args[0],
            in("rsi") args[1],
            in("rdx") args[2],
            in("r10") args[3],
            in("r8") args[4],
            in("r9") args[5],
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

pub fn mmap(addr: u64, len: u64, prot: u64, flags: u64) -> i64 {
    // SAFETY: pemetaan anonim tidak menyentuh memori yang sudah ada kecuali
    // dengan `MAP_FIXED`, yang dipakai pemanggil dengan sengaja.
    unsafe { syscall6(SYS_MMAP, [addr, len, prot, flags, u64::MAX, 0]) }
}

pub fn munmap(addr: u64, len: u64) -> i64 {
    // SAFETY: pemanggil tidak memakai rentang ini lagi.
    unsafe { syscall3(SYS_MUNMAP, addr, len, 0) }
}

pub fn mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    // SAFETY: hanya mengubah izin.
    unsafe { syscall3(SYS_MPROTECT, addr, len, prot) }
}

pub fn madvise(addr: u64, len: u64, advice: u64) -> i64 {
    // SAFETY: pemanggil siap isi rentang ini dibuang.
    unsafe { syscall3(SYS_MADVISE, addr, len, advice) }
}

pub fn brk(addr: u64) -> i64 {
    // SAFETY: pemanggil tidak memakai heap di atas ujung yang baru.
    unsafe { syscall3(SYS_BRK, addr, 0, 0) }
}

/// Membaca satu byte di alamat mentah.
///
/// # Safety
///
/// `addr` harus bisa dibaca, kecuali jika sengaja memicu fault.
pub unsafe fn peek(addr: u64) -> u8 {
    // SAFETY: dijamin pemanggil.
    unsafe { core::ptr::read_volatile(addr as *const u8) }
}

/// Menulis satu byte di alamat mentah.
///
/// # Safety
///
/// `addr` harus bisa ditulis, kecuali jika sengaja memicu fault.
pub unsafe fn poke(addr: u64, value: u8) {
    // SAFETY: dijamin pemanggil.
    unsafe { core::ptr::write_volatile(addr as *mut u8, value) }
}

pub fn write(fd: u64, bytes: &[u8]) -> i64 {
    // SAFETY: `bytes` adalah buffer yang valid sepanjang `len`.
    unsafe { syscall3(SYS_WRITE, fd, bytes.as_ptr() as u64, bytes.len() as u64) }
}

pub fn read(fd: u64, buffer: &mut [u8]) -> i64 {
    // SAFETY: `buffer` adalah buffer yang valid dan bisa ditulis sepanjang
    // `len`.
    unsafe {
        syscall3(
            SYS_READ,
            fd,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

/// `ioctl` dengan argumen pointer.
///
/// # Safety
///
/// `arg` harus menunjuk ke objek yang sesuai dengan `request`.
pub unsafe fn ioctl(fd: u64, request: u64, arg: u64) -> i64 {
    // SAFETY: dijamin pemanggil.
    unsafe { syscall3(SYS_IOCTL, fd, request, arg) }
}

pub fn fork() -> i64 {
    // SAFETY: anak mendapat salinan copy-on-write dari seluruh memori.
    unsafe { syscall3(SYS_FORK, 0, 0, 0) }
}

/// `execve` dengan path, argv, dan envp berakhiran NUL.
///
/// # Safety
///
/// `path` harus berakhiran NUL; `argv` dan `envp` harus array pointer
/// string berakhiran NUL yang diakhiri pointer nol.
pub unsafe fn execve(path: &[u8], argv: &[*const u8], envp: &[*const u8]) -> i64 {
    // SAFETY: dijamin pemanggil.
    unsafe {
        syscall3(
            SYS_EXECVE,
            path.as_ptr() as u64,
            argv.as_ptr() as u64,
            envp.as_ptr() as u64,
        )
    }
}

/// `wait4(pid, &status, options, NULL)`.
pub fn wait4(pid: i64, status: &mut i32, options: u64) -> i64 {
    // SAFETY: `status` adalah `i32` yang bisa ditulis.
    unsafe {
        syscall6(
            SYS_WAIT4,
            [pid as u64, status as *mut i32 as u64, options, 0, 0, 0],
        )
    }
}

pub fn kill(pid: i64, signal: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_KILL, pid as u64, signal, 0) }
}

pub fn getppid() -> i64 {
    // SAFETY: tanpa argumen.
    unsafe { syscall3(SYS_GETPPID, 0, 0, 0) }
}

pub fn getpid() -> i64 {
    // SAFETY: tanpa argumen.
    unsafe { syscall3(SYS_GETPID, 0, 0, 0) }
}

pub fn sched_yield() -> i64 {
    // SAFETY: tanpa argumen.
    unsafe { syscall3(SYS_SCHED_YIELD, 0, 0, 0) }
}

pub fn open(path: &CStr, flags: u64) -> i64 {
    // SAFETY: `path` berakhiran NUL.
    unsafe { syscall3(SYS_OPEN, path.as_ptr() as u64, flags, 0) }
}

pub fn openat(dirfd: i64, path: &CStr, flags: u64) -> i64 {
    // SAFETY: `path` berakhiran NUL.
    unsafe {
        syscall6(
            SYS_OPENAT,
            [dirfd as u64, path.as_ptr() as u64, flags, 0, 0, 0],
        )
    }
}

pub fn close(fd: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_CLOSE, fd, 0, 0) }
}

pub fn lseek(fd: u64, offset: i64, whence: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_LSEEK, fd, offset as u64, whence) }
}

pub fn pread(fd: u64, buffer: &mut [u8], offset: u64) -> i64 {
    // SAFETY: `buffer` bisa ditulis sepanjang `len`.
    unsafe {
        syscall6(
            SYS_PREAD64,
            [
                fd,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
                offset,
                0,
                0,
            ],
        )
    }
}

/// `struct stat` Linux x86_64.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub pad: u32,
    pub rdev: u64,
    pub size: i64,
    pub blksize: i64,
    pub blocks: i64,
    pub times: [i64; 6],
    pub reserved: [i64; 3],
}

impl Stat {
    pub fn file_type(&self) -> u32 {
        self.mode & S_IFMT
    }
}

pub fn fstat(fd: u64, stat: &mut Stat) -> i64 {
    // SAFETY: `stat` adalah `struct stat` yang bisa ditulis.
    unsafe { syscall3(SYS_FSTAT, fd, stat as *mut Stat as u64, 0) }
}

pub fn fstatat(dirfd: i64, path: &CStr, stat: &mut Stat, flags: u64) -> i64 {
    // SAFETY: `path` berakhiran NUL; `stat` bisa ditulis.
    unsafe {
        syscall6(
            SYS_NEWFSTATAT,
            [
                dirfd as u64,
                path.as_ptr() as u64,
                stat as *mut Stat as u64,
                flags,
                0,
                0,
            ],
        )
    }
}

pub fn stat(path: &CStr, stat: &mut Stat) -> i64 {
    fstatat(AT_FDCWD, path, stat, 0)
}

pub fn lstat(path: &CStr, stat: &mut Stat) -> i64 {
    fstatat(AT_FDCWD, path, stat, AT_SYMLINK_NOFOLLOW)
}

pub fn getdents64(fd: u64, buffer: &mut [u8]) -> i64 {
    // SAFETY: `buffer` bisa ditulis sepanjang `len`.
    unsafe {
        syscall3(
            SYS_GETDENTS64,
            fd,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

/// Satu entri `linux_dirent64` di buffer hasil [`getdents64`].
#[derive(Clone, Copy, Debug)]
pub struct DirEntry<'a> {
    pub ino: u64,
    pub offset: u64,
    pub file_type: u8,
    pub name: &'a [u8],
}

/// Mengurai buffer hasil [`getdents64`] sepanjang `len` byte.
pub fn dir_entries(buffer: &[u8]) -> impl Iterator<Item = DirEntry<'_>> {
    let mut rest = buffer;
    core::iter::from_fn(move || {
        if rest.len() < 19 {
            return None;
        }
        let u64_at = |at: usize| u64::from_ne_bytes(rest[at..at + 8].try_into().unwrap());
        let reclen = usize::from(u16::from_ne_bytes([rest[16], rest[17]]));
        let name = &rest[19..reclen.min(rest.len())];
        let name = &name[..name.iter().position(|&b| b == 0).unwrap_or(name.len())];
        let entry = DirEntry {
            ino: u64_at(0),
            offset: u64_at(8),
            file_type: rest[18],
            name,
        };
        rest = &rest[reclen.clamp(19, rest.len())..];
        Some(entry)
    })
}

pub fn dup(fd: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_DUP, fd, 0, 0) }
}

pub fn dup2(old: u64, new: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_DUP2, old, new, 0) }
}

pub fn dup3(old: u64, new: u64, flags: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_DUP3, old, new, flags) }
}

/// `fcntl` dengan argumen bilangan (bukan pointer).
pub fn fcntl(fd: u64, command: u64, arg: u64) -> i64 {
    // SAFETY: perintah yang dipakai program uji tidak menerima pointer.
    unsafe { syscall3(SYS_FCNTL, fd, command, arg) }
}

pub fn getcwd(buffer: &mut [u8]) -> i64 {
    // SAFETY: `buffer` bisa ditulis sepanjang `len`.
    unsafe {
        syscall3(
            SYS_GETCWD,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
            0,
        )
    }
}

pub fn chdir(path: &CStr) -> i64 {
    // SAFETY: `path` berakhiran NUL.
    unsafe { syscall3(SYS_CHDIR, path.as_ptr() as u64, 0, 0) }
}

pub fn fchdir(fd: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_FCHDIR, fd, 0, 0) }
}

pub fn readlink(path: &CStr, buffer: &mut [u8]) -> i64 {
    // SAFETY: `path` berakhiran NUL; `buffer` bisa ditulis sepanjang `len`.
    unsafe {
        syscall3(
            SYS_READLINK,
            path.as_ptr() as u64,
            buffer.as_mut_ptr() as u64,
            buffer.len() as u64,
        )
    }
}

pub fn access(path: &CStr, mode: u64) -> i64 {
    // SAFETY: `path` berakhiran NUL.
    unsafe { syscall3(SYS_ACCESS, path.as_ptr() as u64, mode, 0) }
}

pub fn umask(mask: u64) -> i64 {
    // SAFETY: tanpa pointer.
    unsafe { syscall3(SYS_UMASK, mask, 0, 0) }
}

/// `struct utsname` Linux: enam field 65 byte.
#[repr(C)]
pub struct Utsname {
    pub sysname: [u8; 65],
    pub nodename: [u8; 65],
    pub release: [u8; 65],
    pub version: [u8; 65],
    pub machine: [u8; 65],
    pub domainname: [u8; 65],
}

/// Isi field `utsname` sampai NUL pertama.
pub fn uts_field(field: &[u8; 65]) -> &[u8] {
    &field[..field.iter().position(|&b| b == 0).unwrap_or(65)]
}

pub fn uname(uts: &mut Utsname) -> i64 {
    // SAFETY: `uts` adalah `struct utsname` yang bisa ditulis.
    unsafe { syscall3(SYS_UNAME, uts as *mut Utsname as u64, 0, 0) }
}

/// `struct timespec`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Timespec {
    pub sec: i64,
    pub nsec: i64,
}

impl Timespec {
    pub const fn from_millis(ms: i64) -> Self {
        Self {
            sec: ms / 1000,
            nsec: ms % 1000 * 1_000_000,
        }
    }

    pub const fn as_nanos(&self) -> i64 {
        self.sec * 1_000_000_000 + self.nsec
    }
}

pub fn nanosleep(duration: &Timespec) -> i64 {
    // SAFETY: `duration` bisa dibaca; sisa waktu tidak diminta.
    unsafe { syscall3(SYS_NANOSLEEP, duration as *const Timespec as u64, 0, 0) }
}

pub fn clock_gettime(clock: u64, time: &mut Timespec) -> i64 {
    // SAFETY: `time` bisa ditulis.
    unsafe { syscall3(SYS_CLOCK_GETTIME, clock, time as *mut Timespec as u64, 0) }
}

pub fn exit(code: i32) -> ! {
    // SAFETY: `exit_group` tidak pernah kembali.
    unsafe { syscall3(SYS_EXIT_GROUP, code as u64, 0, 0) };
    unreachable!("exit_group returned");
}

/// Penulis ke stdout untuk `print!`.
pub struct Stdout;

impl Write for Stdout {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if write(1, text.as_bytes()) < 0 {
            return Err(fmt::Error);
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! print {
    ($($arg:tt)*) => {{
        let _ = core::fmt::Write::write_fmt(&mut $crate::Stdout, format_args!($($arg)*));
    }};
}

#[macro_export]
macro_rules! println {
    ($($arg:tt)*) => {{
        $crate::print!($($arg)*);
        $crate::print!("\n");
    }};
}

/// Menunjuk fungsi utama program: `fn() -> i32`.
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        extern "C" fn testprogs_main() -> i32 {
            let main: fn() -> i32 = $main;
            main()
        }
    };
}

unsafe extern "C" {
    fn testprogs_main() -> i32;
}

/// RSP saat `_start`: menunjuk `argc`, diikuti `argv[]` berakhiran NULL.
static INITIAL_STACK: AtomicPtr<u64> = AtomicPtr::new(core::ptr::null_mut());

/// Argumen program (`argv`).
pub fn args() -> impl Iterator<Item = &'static CStr> {
    let stack = INITIAL_STACK.load(Ordering::Relaxed);
    let argc = if stack.is_null() {
        0
    } else {
        // SAFETY: `stack` menunjuk `argc` di stack awal, yang tidak pernah
        // dibebaskan selama program berjalan.
        unsafe { *stack as usize }
    };
    (0..argc).map(move |i| {
        // SAFETY: `argv[i]` untuk `i < argc` adalah pointer ke string
        // berakhiran NUL di stack awal, yang ditulis kernel saat `execve`.
        unsafe { CStr::from_ptr(*stack.add(1 + i) as *const c_char) }
    })
}

extern "C" fn start(stack: *mut u64) -> ! {
    INITIAL_STACK.store(stack, Ordering::Relaxed);
    // SAFETY: didefinisikan oleh `entry!` di setiap program.
    exit(unsafe { testprogs_main() })
}

// Kernel memulai program dengan RSP rata 16 byte dan menunjuk `argc`. RBP
// dinolkan supaya backtrace berhenti di sini.
global_asm!(
    r#"
    .global _start
    _start:
        xor ebp, ebp
        mov rdi, rsp
        and rsp, -16
        call {start}
        ud2
    "#,
    start = sym start,
);

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    println!("panic: {info}");
    exit(101)
}

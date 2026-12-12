//! Runtime kecil untuk program uji user mode: titik masuk `_start`,
//! syscall mentah (ABI Linux x86_64), `print!`, dan panic handler.
//!
//! Setiap program memakai [`entry!`] untuk menunjuk fungsi utamanya; nilai
//! kembaliannya menjadi kode exit.

#![no_std]

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};

pub const SYS_WRITE: u64 = 1;
pub const SYS_MMAP: u64 = 9;
pub const SYS_MPROTECT: u64 = 10;
pub const SYS_MUNMAP: u64 = 11;
pub const SYS_BRK: u64 = 12;
pub const SYS_MADVISE: u64 = 28;
pub const SYS_SCHED_YIELD: u64 = 24;
pub const SYS_GETPID: u64 = 39;
pub const SYS_EXIT: u64 = 60;
pub const SYS_EXIT_GROUP: u64 = 231;

pub const EBADF: i64 = 9;
pub const ENOMEM: i64 = 12;
pub const EFAULT: i64 = 14;
pub const EEXIST: i64 = 17;
pub const EINVAL: i64 = 22;
pub const ENOSYS: i64 = 38;

pub const PROT_NONE: u64 = 0;
pub const PROT_READ: u64 = 1;
pub const PROT_WRITE: u64 = 2;
pub const MAP_PRIVATE: u64 = 0x02;
pub const MAP_FIXED: u64 = 0x10;
pub const MAP_ANONYMOUS: u64 = 0x20;
pub const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;
pub const MADV_DONTNEED: u64 = 4;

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

pub fn getpid() -> i64 {
    // SAFETY: tanpa argumen.
    unsafe { syscall3(SYS_GETPID, 0, 0, 0) }
}

pub fn sched_yield() -> i64 {
    // SAFETY: tanpa argumen.
    unsafe { syscall3(SYS_SCHED_YIELD, 0, 0, 0) }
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

extern "C" fn start() -> ! {
    // SAFETY: didefinisikan oleh `entry!` di setiap program.
    exit(unsafe { testprogs_main() })
}

// Kernel memulai program dengan RSP rata 16 byte. RBP dinolkan supaya
// backtrace berhenti di sini.
global_asm!(
    r#"
    .global _start
    _start:
        xor ebp, ebp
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

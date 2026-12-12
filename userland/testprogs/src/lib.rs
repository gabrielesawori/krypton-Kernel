//! Runtime kecil untuk program uji user mode: titik masuk `_start`,
//! syscall mentah (ABI Linux x86_64), `print!`, dan panic handler.
//!
//! Setiap program memakai [`entry!`] untuk menunjuk fungsi utamanya; nilai
//! kembaliannya menjadi kode exit.

#![no_std]

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};

pub const SYS_WRITE: u64 = 1;
pub const SYS_SCHED_YIELD: u64 = 24;
pub const SYS_GETPID: u64 = 39;
pub const SYS_EXIT: u64 = 60;
pub const SYS_EXIT_GROUP: u64 = 231;

pub const EBADF: i64 = 9;
pub const EFAULT: i64 = 14;
pub const ENOSYS: i64 = 38;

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

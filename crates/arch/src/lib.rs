//! Lapisan abstraksi hardware (HAL) Krypton.
//!
//! Semua instruksi khusus arsitektur ada di crate ini. Subsistem lain memakai
//! API generik seperti [`cpu`], [`init_bsp`], dan [`TrapFrame`], sehingga port
//! ke aarch64 dan riscv64 nanti cukup menambah modul baru di sini.
//!
//! Kernel wajib memasang handler trap dengan [`trap_handler!`].

#![cfg_attr(not(test), no_std)]
// Di host hanya logika murni (encoding deskriptor, dekode exception) yang
// dikompilasi dan diuji; kode inisialisasi hardware tidak terjangkau. Build
// kernel tetap memeriksa kode mati dengan `-D warnings`.
#![cfg_attr(not(target_os = "none"), allow(dead_code))]

#[cfg(target_arch = "x86_64")]
pub mod x86_64;

#[cfg(target_arch = "x86_64")]
pub use self::x86_64::cpu;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64::trap::TrapFrame;
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
pub use self::x86_64::{init_bsp, stack_guard_pages};

/// Memasang fungsi `fn(&mut TrapFrame)` sebagai handler semua trap
/// (exception dan interrupt). Dipanggil tepat sekali, di crate kernel.
///
/// Handler berjalan dengan interrupt mati. Perubahan pada frame (misalnya
/// `rip`) berlaku saat kode yang terhenti dilanjutkan.
///
/// ```ignore
/// arch::trap_handler!(handle);
///
/// fn handle(frame: &mut arch::TrapFrame) { /* ... */ }
/// ```
#[macro_export]
macro_rules! trap_handler {
    ($handler:path) => {
        #[unsafe(no_mangle)]
        fn krypton_trap_handler(frame: &mut $crate::TrapFrame) {
            let handler: fn(&mut $crate::TrapFrame) = $handler;
            handler(frame)
        }
    };
}

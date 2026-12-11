//! Krypton Kernel.
//!
//! Titik masuk kernel dan perakitan subsistem. Arah proyek ada di `ROADMAP.md`.

#![no_std]
#![no_main]

extern crate alloc;

mod boot;
mod drivers;
mod logger;
mod mm;
mod panic;
mod sync;
mod trap;
mod units;

#[cfg(feature = "ktest")]
mod ktest_runner;
#[cfg(feature = "ktest")]
mod qemu;

use ::mm::GuardedStack;

/// Ukuran stack kernel bootstrap processor.
const BOOT_STACK_SIZE: usize = 256 * 1024;

/// Stack kernel bootstrap processor, dengan guard page di bawahnya.
static BOOT_STACK: GuardedStack<BOOT_STACK_SIZE> = GuardedStack::new();

/// Titik masuk dari Limine.
///
/// Berjalan di bootstrap processor dengan interrupt mati, paging aktif, dan
/// stack dari bootloader. Stack itu tidak punya guard page, jadi hal pertama
/// yang dilakukan adalah pindah ke [`BOOT_STACK`].
#[unsafe(no_mangle)]
extern "C" fn kmain() -> ! {
    // SAFETY: `BOOT_STACK` hanya dipakai di sini, rata 16 byte, dan sudah
    // dipetakan Limine sebagai bagian dari image kernel.
    unsafe { arch::cpu::run_on_stack(BOOT_STACK.top(), kernel_main) }
}

extern "C" fn kernel_main() -> ! {
    // IDT dari Limine kosong, jadi exception apa pun sebelum ini membuat CPU
    // reset. Muat tabel CPU sebelum melakukan hal lain.
    // SAFETY: dipanggil sekali, di BSP, dengan interrupt mati; CPU lain belum
    // dinyalakan.
    unsafe { arch::init_bsp() };

    logger::init();
    log::info!("Krypton Kernel v{}", env!("CARGO_PKG_VERSION"));
    log::debug!("CPU: GDT, TSS, and IDT loaded");

    let boot_info = boot::BootInfo::get();
    boot_info.log_summary();
    mm::init(&boot_info);

    #[cfg(feature = "ktest")]
    ktest_runner::run();

    #[cfg(not(feature = "ktest"))]
    idle()
}

/// Belum ada scheduler: berhenti setelah boot selesai.
#[cfg(not(feature = "ktest"))]
fn idle() -> ! {
    log::info!("boot complete; nothing to run yet, halting");
    arch::cpu::halt_forever()
}

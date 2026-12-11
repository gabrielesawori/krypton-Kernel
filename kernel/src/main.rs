//! Krypton Kernel.
//!
//! Titik masuk kernel dan perakitan subsistem. Arah proyek ada di `ROADMAP.md`.

#![no_std]
#![no_main]

mod boot;
mod drivers;
mod logger;
mod panic;
mod sync;

#[cfg(feature = "ktest")]
mod ktest_runner;
#[cfg(feature = "ktest")]
mod qemu;

/// Titik masuk dari Limine.
///
/// Berjalan di bootstrap processor dengan interrupt mati, paging aktif, dan
/// stack dari bootloader (lihat `boot::STACK_SIZE`).
#[unsafe(no_mangle)]
extern "C" fn kmain() -> ! {
    logger::init();
    log::info!("Krypton Kernel v{}", env!("CARGO_PKG_VERSION"));

    let boot_info = boot::BootInfo::get();
    boot_info.log_summary();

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

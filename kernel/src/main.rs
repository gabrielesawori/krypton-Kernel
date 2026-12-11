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
mod trap;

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

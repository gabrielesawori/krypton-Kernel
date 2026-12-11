//! Krypton Kernel.
//!
//! Titik masuk kernel dan perakitan subsistem. Arah proyek ada di `ROADMAP.md`.

#![no_std]
#![no_main]

extern crate alloc;

mod boot;
mod drivers;
mod irq;
mod logger;
mod mm;
mod panic;
mod platform;
mod sync;
mod time;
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

    if let Some(framebuffer) = &boot_info.framebuffer {
        match drivers::framebuffer::init(framebuffer) {
            Ok(console) => {
                let (columns, rows) = (console.columns(), console.rows());
                logger::attach_console(console);
                log::info!("console: {columns}x{rows} characters on the framebuffer");
            }
            Err(error) => log::warn!("console: framebuffer unusable: {error}"),
        }
    }

    let platform = platform::init(&boot_info);
    irq::init(platform.madt.as_ref());
    time::init(platform.hpet.as_ref());
    arch::cpu::enable_interrupts();
    log::debug!("interrupts enabled");

    #[cfg(feature = "ktest")]
    ktest_runner::run();

    #[cfg(not(feature = "ktest"))]
    idle()
}

/// Belum ada scheduler: CPU menunggu interrupt berikutnya, selamanya.
#[cfg(not(feature = "ktest"))]
fn idle() -> ! {
    log::info!("boot complete; nothing to run yet, idling");
    loop {
        arch::cpu::enable_interrupts_and_halt();
    }
}

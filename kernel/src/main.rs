//! Krypton Kernel.
//!
//! Titik masuk kernel dan perakitan subsistem. Arah proyek ada di `ROADMAP.md`.

#![no_std]
#![no_main]

extern crate alloc;

mod boot;
mod drivers;
mod fs;
mod irq;
mod keyboard;
mod logger;
mod mm;
mod panic;
mod platform;
mod process;
mod random;
mod sync;
mod tasks;
mod time;
mod trap;
mod tty;
mod units;

#[cfg(feature = "ktest")]
mod ktest_runner;
#[cfg(feature = "ktest")]
mod qemu;

use ::mm::GuardedStack;

/// Calon program pertama (pid 1), dicoba berurutan seperti di Linux. Dengan
/// initramfs bawaan, yang terpilih adalah `sh` dari busybox.
#[cfg(not(feature = "ktest"))]
const INIT_CANDIDATES: &[&str] = &["/init", "/sbin/init", "/etc/init", "/bin/init", "/bin/sh"];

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

    if let Some(archive) = boot_info.initramfs {
        fs::init(archive);
    }
    let (smep, smap) = arch::x86_64::user::protections();
    log::info!(
        "CPU: SMEP {}, SMAP {}",
        if smep { "on" } else { "off" },
        if smap { "on" } else { "off" }
    );

    let platform = platform::init(&boot_info);
    irq::init(platform.madt.as_ref());
    time::init(platform.hpet.as_ref());
    arch::cpu::enable_interrupts();
    log::debug!("interrupts enabled");
    tty::init();
    keyboard::init();

    #[cfg(feature = "ktest")]
    ktest_runner::run();

    #[cfg(not(feature = "ktest"))]
    {
        tasks::spawn(async {
            for &path in INIT_CANDIDATES {
                match process::spawn(path) {
                    Ok(init) => {
                        log::info!("boot complete; started {path} as pid {}", init.process.pid);
                        let status = init.exit.await;
                        log::info!("{path} {status}; nothing left to run");
                        return;
                    }
                    Err(process::SpawnError::NotFound) => {}
                    Err(error) => log::error!("cannot start {path}: {error}"),
                }
            }
            log::error!("no init found (tried {})", INIT_CANDIDATES.join(", "));
        });
        tasks::run()
    }
}

//! Panic handler kernel.

use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::drivers::uart16550::{COM1, Uart16550};

static PANICKING: AtomicBool = AtomicBool::new(false);

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    arch::cpu::disable_interrupts();

    // Panic di dalam panic handler: jangan mencoba mencetak lagi.
    if PANICKING.swap(true, Ordering::Relaxed) {
        arch::cpu::halt_forever();
    }

    // Lock logger mungkin sedang dipegang oleh kode yang panic, jadi tulis
    // langsung ke UART tanpa lewat logger.
    // SAFETY: sistem berhenti setelah ini. Risikonya hanya output yang
    // bercampur dengan baris log yang terpotong.
    let mut uart = unsafe { Uart16550::assume_initialized(COM1) };
    let _ = writeln!(uart, "\n*** KERNEL PANIC ***\n{info}");
    crate::logger::show_panic(info);

    #[cfg(feature = "ktest")]
    crate::qemu::exit(crate::qemu::ExitCode::Failure);

    #[cfg(not(feature = "ktest"))]
    arch::cpu::halt_forever()
}

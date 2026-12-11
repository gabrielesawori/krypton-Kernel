//! Backend untuk crate `log`: menulis setiap baris log ke COM1, diawali
//! waktu sejak boot seperti di Linux (`[    1.234567]`). Sebelum timer
//! dikalibrasi, waktunya nol.

use core::fmt::Write;

use log::{LevelFilter, Log, Metadata, Record};

use crate::drivers::uart16550::{COM1, Uart16550};
use crate::sync::SpinLock;

/// Level log bawaan. Nanti bisa diatur lewat command line kernel.
const DEFAULT_LEVEL: LevelFilter = if cfg!(debug_assertions) {
    LevelFilter::Debug
} else {
    LevelFilter::Info
};

static SERIAL: SpinLock<Option<Uart16550>> = SpinLock::new(None);
static LOGGER: KernelLogger = KernelLogger;

struct KernelLogger;

impl Log for KernelLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= log::max_level()
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let uptime = crate::time::uptime();
        if let Some(uart) = SERIAL.lock().as_mut() {
            // Kegagalan menulis log tidak bisa dilaporkan ke mana pun.
            let _ = writeln!(
                uart,
                "[{:5}.{:06}] [{:<5}] {}: {}",
                uptime.as_secs(),
                uptime.subsec_micros(),
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}

/// Menyiapkan COM1 dan memasang logger. Dipanggil sekali di awal `kmain`.
pub fn init() {
    // SAFETY: COM1 adalah port standar PC, dan logger adalah satu-satunya
    // pengguna port ini (kecuali panic handler, yang hanya menulis saat
    // sistem berhenti).
    *SERIAL.lock() = unsafe { Uart16550::init(COM1) };

    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(DEFAULT_LEVEL);
    }
}

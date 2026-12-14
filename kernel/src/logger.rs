//! Backend untuk crate `log`.
//!
//! Setiap baris log diawali waktu sejak boot seperti di Linux
//! (`[    1.234567]`; nol sebelum timer dikalibrasi) dan ditulis ke tiga
//! tempat:
//! - serial COM1, semua level;
//! - konsol framebuffer, level [`CONSOLE_LEVEL`] ke atas, berwarna sesuai
//!   level;
//! - riwayat di memori ([`HISTORY_SIZE`] byte terakhir). Riwayat diputar
//!   ulang ke konsol saat konsol dipasang, jadi layar juga menampilkan log
//!   dari awal boot. Nanti riwayat ini menjadi sumber `dmesg`.

use core::fmt::{self, Write};
use core::panic::PanicInfo;

use ::console::{Attributes, Console, DEFAULT_FOREGROUND, Rgb};
use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::drivers::uart16550::{COM1, Uart16550};
use crate::sync::SpinLock;

/// Level log bawaan untuk serial. Nanti bisa diatur lewat command line kernel.
const DEFAULT_LEVEL: LevelFilter = if cfg!(debug_assertions) {
    LevelFilter::Debug
} else {
    LevelFilter::Info
};
/// Level paling rinci yang tampil di layar. Log debug hanya ke serial.
const CONSOLE_LEVEL: Level = Level::Info;
const HISTORY_SIZE: usize = 64 * 1024;

const TIMESTAMP_COLOR: Rgb = Rgb::new(0x70, 0x70, 0x70);
const PANIC_COLOR: Rgb = Rgb::new(0xff, 0x40, 0x40);

fn level_color(level: Level) -> Rgb {
    match level {
        Level::Error => Rgb::new(0xff, 0x55, 0x55),
        Level::Warn => Rgb::new(0xff, 0xd7, 0x00),
        Level::Info => DEFAULT_FOREGROUND,
        Level::Debug | Level::Trace => Rgb::new(0x80, 0x80, 0x80),
    }
}

/// Byte terakhir log yang ditulis. Setiap baris diawali satu byte penanda
/// level (`Level as u8`, 1 sampai 5), yang tidak pernah muncul di teks log.
struct History {
    bytes: [u8; HISTORY_SIZE],
    written: usize,
}

impl History {
    const fn new() -> Self {
        Self {
            bytes: [0; HISTORY_SIZE],
            written: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        for &byte in data {
            self.bytes[self.written % HISTORY_SIZE] = byte;
            self.written += 1;
        }
    }

    /// Memanggil `f` untuk setiap byte, dari yang tertua. Jika riwayat sudah
    /// berputar, baris pertama yang terpotong dilewati.
    fn for_each(&self, mut f: impl FnMut(u8)) {
        let wrapped = self.written > HISTORY_SIZE;
        let (start, len) = if wrapped {
            (self.written % HISTORY_SIZE, HISTORY_SIZE)
        } else {
            (0, self.written)
        };
        let mut skipping = wrapped;
        for i in 0..len {
            let byte = self.bytes[(start + i) % HISTORY_SIZE];
            if skipping {
                skipping = byte != b'\n';
                continue;
            }
            f(byte);
        }
    }
}

fn level_from_marker(marker: u8) -> Option<Level> {
    [
        Level::Error,
        Level::Warn,
        Level::Info,
        Level::Debug,
        Level::Trace,
    ]
    .into_iter()
    .find(|&level| level as u8 == marker)
}

struct Sinks {
    serial: Option<Uart16550>,
    console: Option<Console<'static>>,
    history: History,
}

static SINKS: SpinLock<Sinks> = SpinLock::new(Sinks {
    serial: None,
    console: None,
    history: History::new(),
});
static LOGGER: KernelLogger = KernelLogger;

/// Menulis teks yang sama ke semua tujuan sekaligus.
struct Tee<'a> {
    serial: Option<&'a mut Uart16550>,
    console: Option<&'a mut Console<'static>>,
    history: &'a mut History,
}

impl Write for Tee<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        if let Some(serial) = self.serial.as_deref_mut() {
            serial.write_str(text)?;
        }
        if let Some(console) = self.console.as_deref_mut() {
            console.write_str(text);
        }
        self.history.push(text.as_bytes());
        Ok(())
    }
}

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
        let level = record.level();
        let mut sinks = SINKS.lock();
        let sinks = &mut *sinks;
        sinks.history.push(&[level as u8]);
        // Warna log tidak boleh mengubah atribut milik output program.
        let attributes = sinks.console.as_ref().map(Console::attributes);
        let mut out = Tee {
            serial: sinks.serial.as_mut(),
            console: sinks.console.as_mut().filter(|_| level <= CONSOLE_LEVEL),
            history: &mut sinks.history,
        };

        if let Some(console) = out.console.as_deref_mut() {
            console.set_foreground(TIMESTAMP_COLOR);
        }
        // Kegagalan menulis log tidak bisa dilaporkan ke mana pun.
        let _ = write!(
            out,
            "[{:5}.{:06}] ",
            uptime.as_secs(),
            uptime.subsec_micros()
        );
        if let Some(console) = out.console.as_deref_mut() {
            console.set_foreground(level_color(level));
        }
        let _ = writeln!(out, "[{:<5}] {}: {}", level, record.target(), record.args());
        if let Some(console) = out.console {
            console.flush();
        }
        if let (Some(console), Some(attributes)) = (sinks.console.as_mut(), attributes) {
            console.set_attributes(attributes);
        }
    }

    fn flush(&self) {}
}

/// Menyiapkan COM1 dan memasang logger. Dipanggil sekali di awal `kmain`.
pub fn init() {
    // SAFETY: COM1 adalah port standar PC, dan logger adalah satu-satunya
    // pengguna port ini (kecuali panic handler, yang hanya menulis saat
    // sistem berhenti).
    SINKS.lock().serial = unsafe { Uart16550::init(COM1) };

    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(DEFAULT_LEVEL);
    }
}

/// Memasang konsol framebuffer, lalu menampilkan riwayat log di dalamnya.
pub fn attach_console(mut console: Console<'static>) {
    let mut sinks = SINKS.lock();
    let mut level = None;
    let mut in_timestamp = false;
    let mut line_start = true;
    sinks.history.for_each(|byte| {
        if line_start && let Some(marker) = level_from_marker(byte) {
            level = Some(marker).filter(|&l| l <= CONSOLE_LEVEL);
            console.set_foreground(TIMESTAMP_COLOR);
            in_timestamp = true;
            line_start = false;
            return;
        }
        line_start = byte == b'\n';
        let Some(level) = level else {
            return;
        };
        console.write_byte(byte);
        // Warnanya sama dengan baris yang ditulis langsung: cap waktu abu-abu,
        // sisanya sesuai level.
        if in_timestamp && byte == b']' {
            console.set_foreground(level_color(level));
            in_timestamp = false;
        }
    });
    console.set_attributes(Attributes::DEFAULT);
    console.flush();
    sinks.console = Some(console);
}

/// Apakah port serial COM1 ditemukan saat [`init`].
pub fn serial_present() -> bool {
    SINKS.lock().serial.is_some()
}

/// Ukuran konsol layar dalam karakter, `(kolom, baris)`.
pub fn console_size() -> Option<(usize, usize)> {
    let sinks = SINKS.lock();
    let console = sinks.console.as_ref()?;
    Some((console.columns(), console.rows()))
}

/// Menulis byte mentah (output program user lewat TTY) ke serial dan layar,
/// tanpa cap waktu dan tanpa masuk riwayat log. Konversi `\n` sudah
/// dilakukan line discipline; escape sequence diurai konsol layar.
pub fn write_raw(bytes: &[u8]) {
    let mut sinks = SINKS.lock();
    if let Some(serial) = sinks.serial.as_mut() {
        for &byte in bytes {
            serial.write_byte(byte);
        }
    }
    if let Some(console) = sinks.console.as_mut() {
        console.write_bytes(bytes);
        console.flush();
    }
}

/// Menampilkan pesan panic di layar.
///
/// Jika lock logger sedang dipegang (panic terjadi di tengah menulis log),
/// layar dibiarkan; panic handler tetap menulis pesan ke serial.
pub fn show_panic(info: &PanicInfo<'_>) {
    let Some(mut sinks) = SINKS.try_lock() else {
        return;
    };
    if let Some(console) = sinks.console.as_mut() {
        console.set_foreground(PANIC_COLOR);
        let _ = write!(console, "\n*** KERNEL PANIC ***\n{info}\n");
        console.flush();
    }
}

/// Teks di layar, dari baris paling atas sampai baris kursor. `None` jika
/// tidak ada konsol.
#[cfg(feature = "ktest")]
pub fn console_lines() -> Option<alloc::vec::Vec<alloc::string::String>> {
    let sinks = SINKS.lock();
    let console = sinks.console.as_ref()?;
    let (_, row) = console.cursor();
    Some((0..=row).map(|r| console.row_text(r)).collect())
}

#[cfg(feature = "ktest")]
mod tests {
    use super::*;

    ktest::ktest! {
        fn console_shows_info_lines_but_not_debug_lines() {
            if console_lines().is_none() {
                log::warn!("no framebuffer console; skipping");
                return;
            }
            log::info!("console marker 4096");
            log::debug!("console debug marker 8192");
            let lines = console_lines().unwrap();
            let shown = |marker: &str| lines.iter().any(|line| line.contains(marker));
            assert!(shown("console marker 4096"), "info line missing from the screen");
            assert!(!shown("console debug marker"), "debug line shown on the screen");
        }

        fn history_drops_the_partial_first_line_after_wrapping() {
            // Catatan 12 byte tidak membagi habis ukuran riwayat, jadi titik
            // putarnya jatuh di tengah catatan nomor 538.
            let mut history = History::new();
            for i in 0..6000 {
                history.push(alloc::format!("\x03line {i:05}\n").as_bytes());
            }
            let mut first = alloc::vec::Vec::new();
            history.for_each(|byte| {
                if first.len() < 12 {
                    first.push(byte);
                }
            });
            assert_eq!(first, b"\x03line 00539\n");
        }
    }
}

//! TTY konsol: input dari serial COM1, output ke serial dan layar.
//!
//! Input mengikuti model top-half/bottom-half (ROADMAP §4.2):
//! - handler IRQ 4 (top-half) hanya menyalin byte dari UART ke ring buffer
//!   berukuran tetap, tanpa lock milik task dan tanpa alokasi, lalu
//!   menyalakan [`IrqSignal`];
//! - task input (bottom-half) mengolah byte itu lewat line discipline
//!   (echo, penyuntingan baris, `^C`), lalu membangunkan pembaca.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use ::tty::{LineDiscipline, Signal, Termios};
use kasync::sync::{Event, WaitQueue};
use kasync::{Either, IrqSignal, select};

use crate::drivers::uart16550::{COM1, UartReceiver};
use crate::sync::{Once, SpinLock};
use crate::{irq, logger, process, tasks};

/// IRQ ISA milik COM1.
const COM1_IRQ: u8 = 4;
const RING_SIZE: usize = 256;

/// Byte dari handler interrupt yang belum diolah.
struct Ring {
    bytes: [u8; RING_SIZE],
    head: usize,
    len: usize,
}

impl Ring {
    const fn new() -> Self {
        Self {
            bytes: [0; RING_SIZE],
            head: 0,
            len: 0,
        }
    }

    /// Menambah byte; byte dibuang jika ring penuh (seperti FIFO hardware
    /// yang meluap).
    fn push(&mut self, byte: u8) {
        if self.len < RING_SIZE {
            self.bytes[(self.head + self.len) % RING_SIZE] = byte;
            self.len += 1;
        }
    }

    fn pop(&mut self) -> Option<u8> {
        if self.len == 0 {
            return None;
        }
        let byte = self.bytes[self.head];
        self.head = (self.head + 1) % RING_SIZE;
        self.len -= 1;
        Some(byte)
    }
}

static RX: SpinLock<Ring> = SpinLock::new(Ring::new());
static RX_SIGNAL: IrqSignal = IrqSignal::new();
static RECEIVER: Once<UartReceiver> = Once::new();
static LDISC: SpinLock<LineDiscipline> = SpinLock::new(LineDiscipline::new());
static READERS: WaitQueue = WaitQueue::new();
/// Process group yang berada di depan (menerima `^C`).
static FOREGROUND: AtomicU32 = AtomicU32::new(0);

/// Menyalakan input serial dan task pengolahnya. Dipanggil setelah
/// interrupt dan executor siap.
pub fn init() {
    // SAFETY: COM1 sudah diinisialisasi logger, dan ini satu-satunya
    // penerima.
    let receiver = RECEIVER.set(unsafe { UartReceiver::new(COM1) });
    let vector = irq::allocate_vector();
    irq::register(vector, serial_interrupt);
    irq::route_isa_irq(COM1_IRQ, vector);
    receiver.enable_interrupts();
    tasks::spawn(input_task());
    log::debug!("tty: console input on COM1 (IRQ {COM1_IRQ}, vector {vector:#x})");
}

/// Top-half: ambil semua byte dari UART, bangunkan task input.
fn serial_interrupt() {
    if let Some(receiver) = RECEIVER.get() {
        let mut ring = RX.lock();
        while let Some(byte) = receiver.read_byte() {
            ring.push(byte);
        }
    }
    RX_SIGNAL.raise();
}

/// Bottom-half: line discipline, echo, dan sinyal.
async fn input_task() {
    loop {
        RX_SIGNAL.wait().await;
        let mut echo = Vec::new();
        let mut signals = Vec::new();
        while let Some(byte) = RX.lock().pop() {
            if let Some(signal) = LDISC.lock().receive(byte, &mut echo) {
                signals.push(signal);
            }
        }
        if !echo.is_empty() {
            write(&echo);
        }
        for signal in signals {
            let number = match signal {
                Signal::Interrupt => process::SIGINT,
                Signal::Quit => process::SIGQUIT,
                Signal::Suspend => process::SIGTSTP,
            };
            process::signal_group(FOREGROUND.load(Ordering::Relaxed), number);
        }
        READERS.notify_all();
    }
}

/// Menulis output program ke konsol, setelah diproses line discipline
/// (misalnya `\n` menjadi `\r\n`).
pub fn write(bytes: &[u8]) {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    LDISC.lock().output(bytes, &mut out);
    logger::write_raw(&out);
}

/// Membaca dari konsol: menunggu sampai ada data (satu baris di mode
/// kanonik). `Err` jika `cancel` menyala lebih dulu.
pub async fn read(buffer: &mut [u8], cancel: &Event) -> Result<usize, ()> {
    loop {
        if let Some(n) = LDISC.lock().read(buffer) {
            return Ok(n);
        }
        let ready = READERS.wait_until(|| LDISC.lock().readable());
        if let Either::Right(()) = select(ready, cancel.wait()).await {
            return Err(());
        }
    }
}

/// Apakah `read` sekarang tidak akan menunggu.
pub fn readable() -> bool {
    LDISC.lock().readable()
}

pub fn termios() -> Termios {
    *LDISC.lock().termios()
}

/// Mengganti pengaturan terminal; `flush` membuang input yang belum dibaca
/// (`TCSETSF`).
pub fn set_termios(termios: Termios, flush: bool) {
    let mut ldisc = LDISC.lock();
    if flush {
        ldisc.flush_input();
    }
    ldisc.set_termios(termios);
    drop(ldisc);
    READERS.notify_all();
}

/// Jumlah byte yang siap dibaca (`FIONREAD`).
pub fn pending() -> usize {
    LDISC.lock().pending()
}

pub fn foreground_group() -> u32 {
    FOREGROUND.load(Ordering::Relaxed)
}

pub fn set_foreground_group(pgid: u32) {
    FOREGROUND.store(pgid, Ordering::Relaxed);
}

/// Seolah `bytes` diketik di serial, untuk tes: lewat jalur yang sama dengan
/// handler interrupt.
#[cfg(feature = "ktest")]
pub fn inject(bytes: &[u8]) {
    let mut ring = RX.lock();
    for &byte in bytes {
        ring.push(byte);
    }
    drop(ring);
    RX_SIGNAL.raise();
}

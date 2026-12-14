//! Keyboard PS/2 sebagai input TTY konsol, dengan model yang sama seperti
//! serial:
//! - handler IRQ 1 (top-half) hanya menyalin byte dari controller ke ring
//!   buffer lalu menyalakan [`IrqSignal`];
//! - task keyboard (bottom-half) menerjemahkan scancode lewat crate
//!   `keyboard`, mengirim byte terjemahannya ke TTY seperti byte dari
//!   serial, dan menjalankan protokol lampu keyboard.

use alloc::vec::Vec;

use ::keyboard::Keyboard;
use kasync::IrqSignal;

use crate::drivers::i8042::I8042;
use crate::sync::{Once, SpinLock};
use crate::tty::Ring;
use crate::{irq, tasks, tty};

/// IRQ ISA milik keyboard PS/2.
const KEYBOARD_IRQ: u8 = 1;

static CONTROLLER: Once<I8042> = Once::new();
static SCANCODES: SpinLock<Ring> = SpinLock::new(Ring::new());
static SIGNAL: IrqSignal = IrqSignal::new();

/// Menyalakan keyboard PS/2 jika ada. Dipanggil setelah [`tty::init`].
pub fn init() {
    // SAFETY: ini satu-satunya pengguna port 0x60 dan 0x64.
    let Some(controller) = (unsafe { I8042::init() }) else {
        log::info!("keyboard: no PS/2 controller found");
        return;
    };
    CONTROLLER.set(controller);
    let vector = irq::allocate_vector();
    irq::register(vector, keyboard_interrupt);
    irq::route_isa_irq(KEYBOARD_IRQ, vector);
    tasks::spawn(keyboard_task());
    log::info!("keyboard: PS/2 on IRQ {KEYBOARD_IRQ} (vector {vector:#x})");
}

/// Apakah keyboard PS/2 terpasang.
#[cfg(feature = "ktest")]
pub fn present() -> bool {
    CONTROLLER.get().is_some()
}

/// Top-half: ambil semua byte dari controller, bangunkan task keyboard.
fn keyboard_interrupt() {
    if let Some(controller) = CONTROLLER.get() {
        let mut ring = SCANCODES.lock();
        // Controller menyimpan satu byte; batasnya menjaga handler tetap
        // singkat.
        for _ in 0..16 {
            let Some(byte) = controller.read() else {
                break;
            };
            ring.push(byte);
        }
    }
    SIGNAL.raise();
}

/// Bottom-half: terjemahkan scancode menjadi input terminal.
async fn keyboard_task() {
    let mut keyboard = Keyboard::new();
    send(keyboard.sync_leds());
    let mut input = Vec::new();
    loop {
        SIGNAL.wait().await;
        while let Some(scancode) = SCANCODES.lock().pop() {
            let reply = keyboard.receive(scancode, &mut input);
            send(reply);
        }
        if !input.is_empty() {
            tty::input(&input);
            input.clear();
        }
    }
}

fn send(byte: Option<u8>) {
    if let (Some(byte), Some(controller)) = (byte, CONTROLLER.get())
        && !controller.send(byte)
    {
        log::debug!("keyboard: controller not ready for {byte:#04x}");
    }
}

/// Seolah `scancodes` datang dari keyboard, untuk tes: lewat jalur yang sama
/// dengan handler interrupt.
#[cfg(feature = "ktest")]
pub fn inject(scancodes: &[u8]) {
    let mut ring = SCANCODES.lock();
    for &byte in scancodes {
        ring.push(byte);
    }
    drop(ring);
    SIGNAL.raise();
}

#[cfg(feature = "ktest")]
mod tests {
    use ::tty::Termios;
    use ::tty::flags::{ECHO, ICANON};
    use kasync::sync::Event;

    use super::*;
    use crate::tasks::block_on;

    /// Satu `read` dari terminal.
    fn read_terminal() -> Vec<u8> {
        block_on(async {
            let mut buffer = [0u8; 64];
            let never = Event::new();
            let n = tty::read(&mut buffer, &never).await.expect("not cancelled");
            buffer[..n].to_vec()
        })
    }

    ktest::ktest! {
        fn keys_reach_the_terminal_as_linux_console_bytes() {
            if !present() {
                log::warn!("no PS/2 controller; skipping");
                return;
            }
            tty::set_termios(Termios::DEFAULT, true);
            // Shift+H, i, Enter, setiap tombol ditekan lalu dilepas. Enter
            // mengirim `\r`, yang diubah line discipline menjadi `\n`.
            inject(&[0x2a, 0x23, 0xa3, 0xaa, 0x17, 0x97, 0x1c, 0x9c]);
            assert_eq!(read_terminal(), b"Hi\n");

            // Di mode raw, panah atas dan Ctrl+C sampai apa adanya.
            let mut raw = Termios::DEFAULT;
            raw.lflag &= !(ICANON | ECHO | ::tty::flags::ISIG);
            tty::set_termios(raw, true);
            inject(&[0xe0, 0x48, 0xe0, 0xc8, 0x1d, 0x2e, 0xae, 0x9d]);
            let mut received = Vec::new();
            while received.len() < 4 {
                received.extend(read_terminal());
            }
            assert_eq!(received, b"\x1b[A\x03");
            tty::set_termios(Termios::DEFAULT, true);
        }
    }
}

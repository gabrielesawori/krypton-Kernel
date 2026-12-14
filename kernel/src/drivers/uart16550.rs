//! Driver UART 16550 (port serial PC), dipakai untuk log sejak awal boot.

use arch::x86_64::port::Port;
use core::fmt;

/// Port I/O dasar COM1.
pub const COM1: u16 = 0x3f8;

// Offset register, relatif terhadap port dasar.
const DATA: u16 = 0; // DLAB=1: byte rendah divisor
const INTERRUPT_ENABLE: u16 = 1; // DLAB=1: byte tinggi divisor
const FIFO_CONTROL: u16 = 2;
const LINE_CONTROL: u16 = 3;
const MODEM_CONTROL: u16 = 4;
const LINE_STATUS: u16 = 5;

const LINE_CONTROL_DLAB: u8 = 1 << 7;
const LINE_CONTROL_8N1: u8 = 0b11;
const LINE_STATUS_DATA_READY: u8 = 1 << 0;
const LINE_STATUS_TX_EMPTY: u8 = 1 << 5;
/// IER: interrupt saat ada byte masuk.
const INTERRUPT_RX_READY: u8 = 1 << 0;
const MODEM_CONTROL_NORMAL: u8 = 0x0f; // DTR, RTS, OUT1, OUT2
const MODEM_CONTROL_LOOPBACK: u8 = 0x1e;
const LOOPBACK_TEST_BYTE: u8 = 0xae;

/// Satu UART 16550.
pub struct Uart16550 {
    base: u16,
}

impl Uart16550 {
    /// Menginisialisasi UART di port `base` (115200 baud, 8N1, tanpa interrupt)
    /// lalu mengujinya lewat mode loopback.
    ///
    /// Mengembalikan `None` jika tidak ada UART yang merespons, misalnya di
    /// mesin fisik tanpa port serial.
    ///
    /// # Safety
    ///
    /// `base` harus port dasar sebuah UART 16550, dan pemanggil harus menjadi
    /// satu-satunya pengguna port itu.
    pub unsafe fn init(base: u16) -> Option<Self> {
        let uart = Self { base };
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            uart.write_reg(INTERRUPT_ENABLE, 0);
            uart.write_reg(LINE_CONTROL, LINE_CONTROL_DLAB);
            uart.write_reg(DATA, 1); // divisor 1 = 115200 baud
            uart.write_reg(INTERRUPT_ENABLE, 0);
            uart.write_reg(LINE_CONTROL, LINE_CONTROL_8N1);
            uart.write_reg(FIFO_CONTROL, 0xc7); // aktifkan dan kosongkan FIFO
            uart.write_reg(MODEM_CONTROL, MODEM_CONTROL_LOOPBACK);
            uart.write_reg(DATA, LOOPBACK_TEST_BYTE);
            if uart.read_reg(DATA) != LOOPBACK_TEST_BYTE {
                return None;
            }
            uart.write_reg(MODEM_CONTROL, MODEM_CONTROL_NORMAL);
        }
        Some(uart)
    }

    /// Membuat handle untuk UART yang dianggap sudah diinisialisasi.
    ///
    /// Hanya untuk panic handler, yang tidak boleh menunggu lock logger.
    ///
    /// # Safety
    ///
    /// `base` harus port dasar sebuah UART 16550. Handle lain untuk port yang
    /// sama boleh masih ada hanya jika sistem sedang berhenti, karena output
    /// keduanya bisa bercampur.
    pub unsafe fn assume_initialized(base: u16) -> Self {
        Self { base }
    }

    /// Mengirim satu byte, menunggu sampai buffer kirim kosong.
    pub fn write_byte(&mut self, byte: u8) {
        // SAFETY: invariant tipe: `base` adalah UART 16550.
        unsafe {
            while self.read_reg(LINE_STATUS) & LINE_STATUS_TX_EMPTY == 0 {
                core::hint::spin_loop();
            }
            self.write_reg(DATA, byte);
        }
    }

    /// # Safety
    ///
    /// `self.base` harus port dasar sebuah UART 16550.
    unsafe fn read_reg(&self, offset: u16) -> u8 {
        // SAFETY: dijamin oleh pemanggil; semua offset register < 8.
        unsafe { Port::new(self.base + offset).read_u8() }
    }

    /// # Safety
    ///
    /// `self.base` harus port dasar sebuah UART 16550.
    unsafe fn write_reg(&self, offset: u16, value: u8) {
        // SAFETY: dijamin oleh pemanggil; semua offset register < 8.
        unsafe { Port::new(self.base + offset).write_u8(value) }
    }
}

/// Sisi penerima sebuah UART, untuk handler interrupt. Hanya membaca
/// register data dan status, jadi bisa hidup berdampingan dengan
/// [`Uart16550`] yang dipakai logger untuk menulis.
pub struct UartReceiver {
    base: u16,
}

impl UartReceiver {
    /// # Safety
    ///
    /// `base` harus port dasar UART 16550 yang sudah diinisialisasi, dan
    /// hanya ada satu penerima untuk port itu.
    pub unsafe fn new(base: u16) -> Self {
        Self { base }
    }

    /// Menyalakan interrupt "ada byte masuk".
    pub fn enable_interrupts(&self) {
        // SAFETY: invariant tipe; OUT2 (yang meneruskan interrupt ke
        // pengendali) sudah menyala sejak `Uart16550::init`.
        unsafe { Port::new(self.base + INTERRUPT_ENABLE).write_u8(INTERRUPT_RX_READY) };
    }

    /// Byte berikutnya yang diterima, jika ada.
    pub fn read_byte(&self) -> Option<u8> {
        // SAFETY: invariant tipe; membaca DATA saat status "data ready"
        // mengambil byte dari FIFO penerima.
        unsafe {
            if Port::new(self.base + LINE_STATUS).read_u8() & LINE_STATUS_DATA_READY == 0 {
                return None;
            }
            Some(Port::new(self.base + DATA).read_u8())
        }
    }
}

impl fmt::Write for Uart16550 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}

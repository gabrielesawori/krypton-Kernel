//! Controller keyboard PS/2 (Intel 8042 dan turunannya): port data `0x60`
//! serta port status dan perintah `0x64`.
//!
//! Hanya port pertama (keyboard) yang dipakai; port kedua (mouse) dimatikan.
//! Translasi controller dinyalakan, jadi keyboard selalu terbaca sebagai
//! scancode set 1. Keyboard internal laptop umumnya tersambung lewat jalur
//! ini, dan firmware PC biasanya mengemulasikan keyboard USB sebagai PS/2.

use arch::x86_64::port::Port;

const DATA: Port = Port::new(0x60);
/// Dibaca: status. Ditulis: perintah controller.
const STATUS_COMMAND: Port = Port::new(0x64);

const STATUS_OUTPUT_FULL: u8 = 1 << 0;
const STATUS_INPUT_FULL: u8 = 1 << 1;
/// Byte di port data berasal dari port kedua.
const STATUS_AUX: u8 = 1 << 5;

const READ_CONFIG: u8 = 0x20;
const WRITE_CONFIG: u8 = 0x60;
const DISABLE_SECOND: u8 = 0xa7;
const SELF_TEST: u8 = 0xaa;
const TEST_FIRST: u8 = 0xab;
const DISABLE_FIRST: u8 = 0xad;
const ENABLE_FIRST: u8 = 0xae;
const SELF_TEST_PASSED: u8 = 0x55;

const CONFIG_FIRST_IRQ: u8 = 1 << 0;
const CONFIG_SECOND_IRQ: u8 = 1 << 1;
const CONFIG_FIRST_CLOCK_OFF: u8 = 1 << 4;
const CONFIG_SECOND_CLOCK_OFF: u8 = 1 << 5;
const CONFIG_TRANSLATE: u8 = 1 << 6;

/// Perintah keyboard: mulai mengirim scancode.
const KEYBOARD_ENABLE_SCANNING: u8 = 0xf4;

/// Batas putaran saat menunggu controller. Satu akses port butuh sekitar
/// satu mikrodetik, jadi batasnya sekitar 100 ms.
const SPINS: u32 = 100_000;

/// Controller yang sudah disiapkan. Hanya ada satu, dibuat oleh
/// [`I8042::init`].
pub struct I8042 {
    _private: (),
}

impl I8042 {
    /// Mencari dan menyiapkan controller: port kedua mati, translasi
    /// menyala, interrupt port pertama (IRQ 1) menyala. `None` jika tidak ada
    /// controller atau self-test-nya gagal.
    ///
    /// # Safety
    ///
    /// Pemanggil harus satu-satunya pengguna port `0x60` dan `0x64`.
    pub unsafe fn init() -> Option<Self> {
        // SAFETY: dijamin pemanggil.
        if unsafe { STATUS_COMMAND.read_u8() } == 0xff {
            // Bus ISA tanpa perangkat membaca 0xFF.
            return None;
        }
        let controller = Self { _private: () };
        controller.command(DISABLE_FIRST)?;
        controller.command(DISABLE_SECOND)?;
        controller.flush();

        let config = controller.query(READ_CONFIG)?;
        let config = (config | CONFIG_TRANSLATE | CONFIG_SECOND_CLOCK_OFF)
            & !(CONFIG_FIRST_IRQ | CONFIG_SECOND_IRQ | CONFIG_FIRST_CLOCK_OFF);
        controller.command_with(WRITE_CONFIG, config)?;
        if controller.query(SELF_TEST)? != SELF_TEST_PASSED {
            return None;
        }
        // Self-test bisa mereset controller di sebagian hardware.
        controller.command_with(WRITE_CONFIG, config)?;
        if controller.query(TEST_FIRST)? != 0 {
            return None;
        }

        controller.command(ENABLE_FIRST)?;
        // Keyboard biasanya sudah mengirim scancode sejak firmware, tapi tidak
        // selalu. Jawabannya (`0xFA`) tidak penting, dan tidak ada jawaban
        // berarti tidak ada keyboard yang terpasang: controller tetap dipakai
        // supaya keyboard yang dicolok belakangan bisa bekerja.
        if controller.send(KEYBOARD_ENABLE_SCANNING) {
            let _ = controller.wait_output();
        }
        controller.flush();
        controller.command_with(WRITE_CONFIG, config | CONFIG_FIRST_IRQ)?;
        Some(controller)
    }

    /// Byte dari keyboard, jika ada. Dipanggil handler IRQ 1.
    pub fn read(&self) -> Option<u8> {
        let status = self.status();
        if status & STATUS_OUTPUT_FULL == 0 {
            return None;
        }
        // SAFETY: `I8042` hanya ada jika pemanggil `init` menjamin akses
        // tunggal ke port controller.
        let byte = unsafe { DATA.read_u8() };
        (status & STATUS_AUX == 0).then_some(byte)
    }

    /// Mengirim byte ke keyboard (misalnya perintah lampu). `false` jika
    /// controller tidak siap menerima.
    pub fn send(&self, byte: u8) -> bool {
        if !self.wait_input_empty() {
            return false;
        }
        // SAFETY: lihat `read`.
        unsafe { DATA.write_u8(byte) };
        true
    }

    fn status(&self) -> u8 {
        // SAFETY: lihat `read`. Membaca status tidak mengubah apa pun.
        unsafe { STATUS_COMMAND.read_u8() }
    }

    fn wait_input_empty(&self) -> bool {
        (0..SPINS).any(|_| self.status() & STATUS_INPUT_FULL == 0)
    }

    /// Menunggu byte di port data, lalu membacanya.
    fn wait_output(&self) -> Option<u8> {
        if !(0..SPINS).any(|_| self.status() & STATUS_OUTPUT_FULL != 0) {
            return None;
        }
        // SAFETY: lihat `read`.
        Some(unsafe { DATA.read_u8() })
    }

    /// Membuang byte yang tersisa di buffer controller.
    fn flush(&self) {
        for _ in 0..16 {
            if self.status() & STATUS_OUTPUT_FULL == 0 {
                break;
            }
            // SAFETY: lihat `read`.
            unsafe { DATA.read_u8() };
        }
    }

    fn command(&self, command: u8) -> Option<()> {
        if !self.wait_input_empty() {
            return None;
        }
        // SAFETY: lihat `read`.
        unsafe { STATUS_COMMAND.write_u8(command) };
        Some(())
    }

    fn command_with(&self, command: u8, data: u8) -> Option<()> {
        self.command(command)?;
        self.send(data).then_some(())
    }

    /// Perintah controller yang dijawab satu byte.
    fn query(&self, command: u8) -> Option<u8> {
        self.command(command)?;
        self.wait_output()
    }
}

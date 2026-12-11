//! PIT 8254: timer lama, hanya dipakai untuk menunggu selama kalibrasi jika
//! tidak ada HPET.
//!
//! Channel 2 dipakai karena gerbangnya bisa dikendalikan lewat port 0x61 dan
//! keluarannya bisa dibaca tanpa interrupt. Channel 0 (yang tersambung ke
//! IRQ 0) tidak disentuh.

use arch::x86_64::port::Port;

/// Frekuensi masukan PIT.
pub const FREQUENCY_HZ: u64 = 1_193_182;

const CHANNEL2_DATA: Port = Port::new(0x42);
const COMMAND: Port = Port::new(0x43);
/// Port kendali speaker/NMI: gerbang channel 2 dan status keluarannya.
const CONTROL: Port = Port::new(0x61);

const CONTROL_GATE2: u8 = 1 << 0;
const CONTROL_SPEAKER: u8 = 1 << 1;
const CONTROL_OUT2: u8 = 1 << 5;
/// Channel 2, akses byte rendah lalu tinggi, mode 0 (sekali hitung), biner.
const COMMAND_CHANNEL2_ONESHOT: u8 = 0b1011_0000;

/// Menunggu sekitar `micros` mikrodetik, paling lama 54 ms.
///
/// Harus dipanggil dengan interrupt mati supaya penantian tidak molor, dan
/// tidak boleh dipanggil dari dua CPU sekaligus.
pub fn wait_micros(micros: u64) {
    let count = (FREQUENCY_HZ * micros / 1_000_000).clamp(1, 0xffff) as u16;
    // SAFETY: port PIT dan port 0x61 standar di PC. Hanya bit gerbang dan
    // speaker yang diubah; speaker dimatikan supaya tidak berbunyi.
    unsafe {
        let control = CONTROL.read_u8() & !(CONTROL_GATE2 | CONTROL_SPEAKER);
        CONTROL.write_u8(control);
        COMMAND.write_u8(COMMAND_CHANNEL2_ONESHOT);
        CHANNEL2_DATA.write_u8(count as u8);
        CHANNEL2_DATA.write_u8((count >> 8) as u8);
        // Hitungan dimulai saat gerbang naik; OUT2 menjadi 1 saat mencapai nol.
        CONTROL.write_u8(control | CONTROL_GATE2);
        while CONTROL.read_u8() & CONTROL_OUT2 == 0 {
            core::hint::spin_loop();
        }
        CONTROL.write_u8(control);
    }
}

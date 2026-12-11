//! PIC 8259 lama: hanya untuk dimatikan.
//!
//! Krypton memakai APIC. PIC tetap harus diprogram ulang sebelum dimatikan:
//! setelah reset, PIC memakai vektor 0x08–0x0f, yang bertabrakan dengan
//! exception CPU. Meskipun semua IRQ-nya di-mask, PIC masih bisa mengirim
//! interrupt palsu (spurious) di IRQ 7 atau 15, jadi vektornya dipindah ke
//! wilayah yang aman.

use super::port::Port;

const MASTER_COMMAND: Port = Port::new(0x20);
const MASTER_DATA: Port = Port::new(0x21);
const SLAVE_COMMAND: Port = Port::new(0xa0);
const SLAVE_DATA: Port = Port::new(0xa1);
/// Port tak terpakai; menulisinya memberi jeda singkat untuk PIC yang lambat.
const DELAY: Port = Port::new(0x80);

const ICW1_INIT: u8 = 0x10;
const ICW1_ICW4: u8 = 0x01;
const ICW4_8086: u8 = 0x01;
/// Slave tersambung ke IRQ 2 milik master.
const CASCADE_IRQ: u8 = 2;

/// Memindahkan vektor PIC ke `base..base + 16` lalu me-mask semua IRQ-nya.
///
/// # Safety
///
/// Dipanggil sekali saat boot, dengan interrupt mati. `base` harus kelipatan
/// 8 dan bukan vektor exception.
pub unsafe fn disable(base: u8) {
    let delay = || {
        // SAFETY: port 0x80 adalah port POST yang aman ditulisi.
        unsafe { DELAY.write_u8(0) }
    };
    // SAFETY: urutan ICW1–ICW4 standar 8259, dijamin dipanggil saat boot.
    unsafe {
        MASTER_COMMAND.write_u8(ICW1_INIT | ICW1_ICW4);
        delay();
        SLAVE_COMMAND.write_u8(ICW1_INIT | ICW1_ICW4);
        delay();
        MASTER_DATA.write_u8(base);
        delay();
        SLAVE_DATA.write_u8(base + 8);
        delay();
        MASTER_DATA.write_u8(1 << CASCADE_IRQ);
        delay();
        SLAVE_DATA.write_u8(CASCADE_IRQ);
        delay();
        MASTER_DATA.write_u8(ICW4_8086);
        delay();
        SLAVE_DATA.write_u8(ICW4_8086);
        delay();
        MASTER_DATA.write_u8(0xff);
        SLAVE_DATA.write_u8(0xff);
    }
}

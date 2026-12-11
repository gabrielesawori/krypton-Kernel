//! I/O APIC: meneruskan IRQ perangkat ke local APIC.
//!
//! Setiap I/O APIC melayani rentang *global system interrupt* (GSI) mulai
//! dari `gsi_base`, satu entri redirection per GSI. Registernya diakses tidak
//! langsung: tulis nomor register ke `IOREGSEL`, lalu baca atau tulis
//! `IOWIN`. Karena aksesnya dua langkah, [`IoApic`] butuh `&mut self` dan
//! harus dibungkus lock jika dipakai bersama.

use core::ops::Range;

use mm::VirtAddr;

const IOREGSEL: u64 = 0x00;
const IOWIN: u64 = 0x10;

const REG_ID: u32 = 0x00;
const REG_VERSION: u32 = 0x01;
const REG_REDIRECTION: u32 = 0x10;

/// Satu entri tabel redirection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RedirectionEntry(u64);

impl RedirectionEntry {
    const ACTIVE_LOW: u64 = 1 << 13;
    const LEVEL: u64 = 1 << 15;
    const MASKED: u64 = 1 << 16;
    const DESTINATION_SHIFT: u32 = 56;

    /// Entri yang di-mask; tidak meneruskan apa pun.
    pub const DISABLED: Self = Self(Self::MASKED);

    /// Meneruskan IRQ sebagai `vector` (delivery fixed) ke CPU dengan ID
    /// APIC `destination` (mode fisik).
    pub const fn new(vector: u8, destination: u8, active_low: bool, level: bool) -> Self {
        let mut bits = vector as u64 | (destination as u64) << Self::DESTINATION_SHIFT;
        if active_low {
            bits |= Self::ACTIVE_LOW;
        }
        if level {
            bits |= Self::LEVEL;
        }
        Self(bits)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn vector(self) -> u8 {
        self.0 as u8
    }

    pub const fn is_masked(self) -> bool {
        self.0 & Self::MASKED != 0
    }

    pub const fn with_mask(self, masked: bool) -> Self {
        if masked {
            Self(self.0 | Self::MASKED)
        } else {
            Self(self.0 & !Self::MASKED)
        }
    }
}

/// Satu I/O APIC.
#[derive(Debug)]
pub struct IoApic {
    base: VirtAddr,
    gsi_base: u32,
    entries: u32,
}

impl IoApic {
    /// # Safety
    ///
    /// `base` memetakan halaman MMIO I/O APIC ini tanpa cache selama
    /// `IoApic` dipakai, dan tidak ada pihak lain yang mengaksesnya.
    pub unsafe fn new(base: VirtAddr, gsi_base: u32) -> Self {
        let mut ioapic = Self {
            base,
            gsi_base,
            entries: 0,
        };
        ioapic.entries = ((ioapic.read(REG_VERSION) >> 16) & 0xff) + 1;
        ioapic
    }

    fn read(&mut self, reg: u32) -> u32 {
        // SAFETY: `base` memetakan MMIO I/O APIC (kontrak `new`), dan `&mut
        // self` menjamin pasangan IOREGSEL/IOWIN tidak diselingi akses lain.
        unsafe {
            (self.base + IOREGSEL)
                .as_mut_ptr::<u32>()
                .write_volatile(reg);
            (self.base + IOWIN).as_ptr::<u32>().read_volatile()
        }
    }

    fn write(&mut self, reg: u32, value: u32) {
        // SAFETY: seperti `read`.
        unsafe {
            (self.base + IOREGSEL)
                .as_mut_ptr::<u32>()
                .write_volatile(reg);
            (self.base + IOWIN)
                .as_mut_ptr::<u32>()
                .write_volatile(value);
        }
    }

    pub fn id(&mut self) -> u8 {
        ((self.read(REG_ID) >> 24) & 0x0f) as u8
    }

    /// GSI yang dilayani I/O APIC ini.
    pub fn gsis(&self) -> Range<u32> {
        self.gsi_base..self.gsi_base + self.entries
    }

    fn index(&self, gsi: u32) -> u32 {
        assert!(
            self.gsis().contains(&gsi),
            "GSI {gsi} is not handled by this I/O APIC ({:?})",
            self.gsis()
        );
        gsi - self.gsi_base
    }

    pub fn entry(&mut self, gsi: u32) -> RedirectionEntry {
        let reg = REG_REDIRECTION + 2 * self.index(gsi);
        let low = u64::from(self.read(reg));
        let high = u64::from(self.read(reg + 1));
        RedirectionEntry(high << 32 | low)
    }

    /// Mengganti entri redirection untuk `gsi`.
    pub fn set_entry(&mut self, gsi: u32, entry: RedirectionEntry) {
        let reg = REG_REDIRECTION + 2 * self.index(gsi);
        // Mask dulu, supaya tidak ada interrupt yang diteruskan dengan
        // setengah entri lama dan setengah entri baru.
        self.write(reg, RedirectionEntry::DISABLED.0 as u32);
        self.write(reg + 1, (entry.0 >> 32) as u32);
        self.write(reg, entry.0 as u32);
    }

    /// Me-mask semua entri.
    pub fn disable_all(&mut self) {
        for gsi in self.gsis() {
            self.set_entry(gsi, RedirectionEntry::DISABLED);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirection_entry_encoding() {
        let edge = RedirectionEntry::new(0x31, 0, false, false);
        assert_eq!(edge.bits(), 0x31);
        assert_eq!(edge.vector(), 0x31);
        assert!(!edge.is_masked());

        let level = RedirectionEntry::new(0x40, 3, true, true);
        assert_eq!(level.bits(), 0x0300_0000_0000_a040);

        let masked = level.with_mask(true);
        assert!(masked.is_masked());
        assert_eq!(masked.bits(), 0x0300_0000_0001_a040);
        assert_eq!(masked.with_mask(false), level);
        assert!(RedirectionEntry::DISABLED.is_masked());
    }
}

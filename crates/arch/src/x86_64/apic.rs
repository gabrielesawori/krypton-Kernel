//! Local APIC: pengendali interrupt milik setiap CPU, sekaligus timer per CPU.
//!
//! Ada dua cara mengakses register-nya:
//! - **x2APIC**: lewat MSR `0x800 + offset / 16`. ID APIC 32 bit.
//! - **xAPIC**: lewat halaman MMIO (biasanya di `0xfee0_0000`). ID 8 bit.
//!
//! Limine menyalakan x2APIC jika CPU mendukungnya, jadi mode yang dipakai
//! dibaca dari MSR `IA32_APIC_BASE` ([`ApicBase::read`]), bukan dipilih
//! sendiri. Semua CPU memakai mode yang sama dan alamat MMIO yang sama
//! (setiap CPU melihat APIC-nya sendiri di alamat itu), jadi satu
//! [`LocalApic`] bisa dipakai bersama.

use mm::{PhysAddr, VirtAddr};

use super::registers::{read_msr, write_msr};

const IA32_APIC_BASE: u32 = 0x1b;
const APIC_BASE_X2APIC: u64 = 1 << 10;
const APIC_BASE_ENABLE: u64 = 1 << 11;
const APIC_BASE_ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const X2APIC_MSR_BASE: u32 = 0x800;

/// Offset register dalam mode xAPIC.
mod reg {
    pub const ID: u32 = 0x20;
    pub const VERSION: u32 = 0x30;
    pub const TASK_PRIORITY: u32 = 0x80;
    pub const EOI: u32 = 0xb0;
    pub const SPURIOUS: u32 = 0xf0;
    pub const ERROR_STATUS: u32 = 0x280;
    pub const ICR_LOW: u32 = 0x300;
    pub const ICR_HIGH: u32 = 0x310;
    pub const LVT_TIMER: u32 = 0x320;
    pub const LVT_LINT0: u32 = 0x350;
    pub const LVT_LINT1: u32 = 0x360;
    pub const LVT_ERROR: u32 = 0x370;
    pub const TIMER_INITIAL: u32 = 0x380;
    pub const TIMER_CURRENT: u32 = 0x390;
    pub const TIMER_DIVIDE: u32 = 0x3e0;
    /// Hanya ada di x2APIC.
    pub const SELF_IPI: u32 = 0x3f0;
}

const SPURIOUS_ENABLE: u32 = 1 << 8;
const LVT_MASKED: u32 = 1 << 16;
const LVT_LEVEL: u32 = 1 << 15;
const LVT_ACTIVE_LOW: u32 = 1 << 13;
const LVT_DELIVERY_NMI: u32 = 0b100 << 8;
const LVT_TIMER_PERIODIC: u32 = 1 << 17;
/// Pembagi timer 16: nilai register divide configuration.
const TIMER_DIVIDE_16: u32 = 0b0011;
const ICR_DELIVERY_PENDING: u32 = 1 << 12;
const ICR_ASSERT: u32 = 1 << 14;
const ICR_DESTINATION_SELF: u32 = 0b01 << 18;

/// Isi MSR `IA32_APIC_BASE`.
#[derive(Clone, Copy, Debug)]
pub struct ApicBase(u64);

impl ApicBase {
    pub fn read() -> Self {
        // SAFETY: MSR ini ada di semua CPU x86_64.
        Self(unsafe { read_msr(IA32_APIC_BASE) })
    }

    pub fn enabled(self) -> bool {
        self.0 & APIC_BASE_ENABLE != 0
    }

    pub fn x2apic(self) -> bool {
        self.0 & APIC_BASE_X2APIC != 0
    }

    /// Alamat fisik halaman MMIO xAPIC.
    pub fn address(self) -> PhysAddr {
        PhysAddr::new(self.0 & APIC_BASE_ADDRESS)
    }

    /// Menyalakan APIC di CPU ini (dalam mode xAPIC) jika firmware
    /// mematikannya.
    pub fn enable(self) {
        if !self.enabled() {
            // SAFETY: menyalakan bit enable global tidak mengubah mode atau
            // alamat APIC.
            unsafe { write_msr(IA32_APIC_BASE, self.0 | APIC_BASE_ENABLE) };
        }
    }
}

/// Cara mengakses register local APIC.
#[derive(Clone, Copy, Debug)]
pub enum Mode {
    X2Apic,
    /// `base`: alamat virtual halaman MMIO, dipetakan tanpa cache.
    XApic {
        base: VirtAddr,
    },
}

/// Kaki LINT local APIC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lint {
    Lint0,
    Lint1,
}

/// Akses ke local APIC milik CPU yang sedang berjalan.
#[derive(Debug)]
pub struct LocalApic {
    mode: Mode,
}

impl LocalApic {
    /// # Safety
    ///
    /// `mode` harus sesuai dengan [`ApicBase::read`] di setiap CPU yang
    /// memakainya, dan untuk xAPIC, `base` harus memetakan halaman MMIO APIC
    /// tanpa cache selama `LocalApic` ini dipakai.
    pub const unsafe fn new(mode: Mode) -> Self {
        Self { mode }
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    fn read(&self, reg: u32) -> u32 {
        match self.mode {
            // SAFETY: register APIC yang ada; register x2APIC yang dibaca
            // modul ini semuanya 32 bit.
            Mode::X2Apic => unsafe { read_msr(X2APIC_MSR_BASE + (reg >> 4)) as u32 },
            // SAFETY: `base` memetakan halaman MMIO APIC (kontrak `new`), dan
            // register rata 16 byte di dalamnya.
            Mode::XApic { base } => unsafe {
                (base + u64::from(reg)).as_ptr::<u32>().read_volatile()
            },
        }
    }

    fn write(&self, reg: u32, value: u32) {
        match self.mode {
            // SAFETY: register APIC yang ada dengan nilai yang sah untuknya.
            Mode::X2Apic => unsafe { write_msr(X2APIC_MSR_BASE + (reg >> 4), u64::from(value)) },
            // SAFETY: seperti `read`.
            Mode::XApic { base } => unsafe {
                (base + u64::from(reg))
                    .as_mut_ptr::<u32>()
                    .write_volatile(value);
            },
        }
    }

    /// ID APIC CPU ini.
    pub fn id(&self) -> u32 {
        match self.mode {
            Mode::X2Apic => self.read(reg::ID),
            Mode::XApic { .. } => self.read(reg::ID) >> 24,
        }
    }

    /// Versi APIC dan jumlah entri LVT.
    pub fn version(&self) -> (u8, u8) {
        let version = self.read(reg::VERSION);
        (version as u8, ((version >> 16) as u8) + 1)
    }

    /// Menyiapkan APIC CPU ini: semua LVT di-mask (kecuali error), lalu APIC
    /// dinyalakan lewat register spurious.
    ///
    /// `spurious_vector` sebaiknya 0xff: di CPU lama, 4 bit terendahnya
    /// dipaksa 1.
    pub fn enable(&self, spurious_vector: u8, error_vector: u8) {
        self.write(reg::TASK_PRIORITY, 0);
        self.write(reg::LVT_TIMER, LVT_MASKED);
        // LINT0 tersambung ke PIC 8259 (ExtINT), yang tidak dipakai.
        self.write(reg::LVT_LINT0, LVT_MASKED);
        self.write(reg::LVT_LINT1, LVT_MASKED);
        self.write(reg::LVT_ERROR, u32::from(error_vector));
        self.clear_errors();
        self.write(reg::SPURIOUS, SPURIOUS_ENABLE | u32::from(spurious_vector));
        self.eoi();
    }

    /// Mengarahkan kaki `lint` sebagai NMI, sesuai entri NMI di tabel MADT.
    pub fn set_nmi(&self, lint: Lint, active_low: bool, level: bool) {
        let mut value = LVT_DELIVERY_NMI;
        if active_low {
            value |= LVT_ACTIVE_LOW;
        }
        if level {
            value |= LVT_LEVEL;
        }
        let reg = match lint {
            Lint::Lint0 => reg::LVT_LINT0,
            Lint::Lint1 => reg::LVT_LINT1,
        };
        self.write(reg, value);
    }

    /// Menandai interrupt yang sedang dilayani sudah selesai.
    pub fn eoi(&self) {
        self.write(reg::EOI, 0);
    }

    /// Membaca lalu mengosongkan register status error.
    pub fn clear_errors(&self) -> u32 {
        // Register ini harus ditulis dulu agar isinya diperbarui.
        self.write(reg::ERROR_STATUS, 0);
        self.read(reg::ERROR_STATUS)
    }

    /// Mengirim interrupt `vector` ke CPU ini sendiri.
    pub fn send_self_ipi(&self, vector: u8) {
        match self.mode {
            Mode::X2Apic => self.write(reg::SELF_IPI, u32::from(vector)),
            Mode::XApic { .. } => {
                while self.read(reg::ICR_LOW) & ICR_DELIVERY_PENDING != 0 {
                    core::hint::spin_loop();
                }
                self.write(reg::ICR_HIGH, 0);
                self.write(
                    reg::ICR_LOW,
                    ICR_DESTINATION_SELF | ICR_ASSERT | u32::from(vector),
                );
            }
        }
    }

    /// Menjalankan timer: menghitung mundur dari `initial` dengan laju bus
    /// APIC dibagi 16, lalu memicu `vector`. Mode periodik mengulang dari
    /// `initial`. `vector` `None` berarti timer berjalan tanpa interrupt,
    /// untuk kalibrasi.
    pub fn start_timer(&self, vector: Option<u8>, initial: u32, periodic: bool) {
        let mut lvt = match vector {
            Some(vector) => u32::from(vector),
            None => LVT_MASKED,
        };
        if periodic {
            lvt |= LVT_TIMER_PERIODIC;
        }
        self.write(reg::TIMER_DIVIDE, TIMER_DIVIDE_16);
        self.write(reg::LVT_TIMER, lvt);
        self.write(reg::TIMER_INITIAL, initial);
    }

    pub fn stop_timer(&self) {
        self.write(reg::TIMER_INITIAL, 0);
        self.write(reg::LVT_TIMER, LVT_MASKED);
    }

    /// Sisa hitungan timer.
    pub fn timer_current(&self) -> u32 {
        self.read(reg::TIMER_CURRENT)
    }
}

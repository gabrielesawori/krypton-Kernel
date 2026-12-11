//! HPET (High Precision Event Timer).
//!
//! Dipakai sebagai jam rujukan: main counter-nya berdetak dengan periode
//! tetap yang diumumkan hardware (dalam femtodetik), tidak bergantung pada
//! frekuensi CPU. Kernel memakainya untuk mengkalibrasi timer local APIC dan
//! TSC, dan sebagai sumber jam jika TSC tidak invariant.

use arch::x86_64::paging::MapError;
use mm::{PageFlags, PhysAddr, VirtAddr};

use crate::mm::mmio;

const REG_CAPABILITIES: u64 = 0x000;
const REG_CONFIG: u64 = 0x010;
const REG_COUNTER: u64 = 0x0f0;
/// Ukuran blok register untuk 32 comparator.
const REGISTER_BLOCK: u64 = 0x400;

const CAP_COUNTER_64BIT: u64 = 1 << 13;
const CONFIG_ENABLE: u64 = 1 << 0;
const CONFIG_LEGACY_REPLACEMENT: u64 = 1 << 1;
/// Spesifikasi HPET: periode paling lama 100 ns.
const MAX_PERIOD_FS: u64 = 100_000_000;
const FEMTOS_PER_NANO: u128 = 1_000_000;
const FEMTOS_PER_SECOND: u64 = 1_000_000_000_000_000;

#[derive(Debug)]
pub enum Error {
    Map(MapError),
    /// Periode counter di luar batas spesifikasi; hardware tidak bisa dipercaya.
    BadPeriod(u64),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Map(error) => write!(f, "cannot map its registers ({error:?})"),
            Self::BadPeriod(fs) => write!(f, "counter period of {fs} fs is out of range"),
        }
    }
}

/// Satu blok HPET yang main counter-nya sudah berjalan.
#[derive(Debug)]
pub struct Hpet {
    base: VirtAddr,
    period_fs: u64,
    counter_mask: u64,
}

impl Hpet {
    /// Memetakan register HPET dan menjalankan main counter-nya.
    pub fn new(table: &::acpi::Hpet) -> Result<Self, Error> {
        let base = mmio::map_physical(
            PhysAddr::new(table.address),
            REGISTER_BLOCK,
            PageFlags::WRITE | PageFlags::UNCACHED,
        )
        .map_err(Error::Map)?;
        let mut hpet = Self {
            base,
            period_fs: 0,
            counter_mask: 0,
        };
        let capabilities = hpet.read(REG_CAPABILITIES);
        hpet.period_fs = capabilities >> 32;
        if hpet.period_fs == 0 || hpet.period_fs > MAX_PERIOD_FS {
            return Err(Error::BadPeriod(hpet.period_fs));
        }
        hpet.counter_mask = if capabilities & CAP_COUNTER_64BIT != 0 {
            u64::MAX
        } else {
            u64::from(u32::MAX)
        };
        // Mode legacy replacement mengambil alih IRQ 0 dan 8 dari PIT dan
        // RTC; Krypton tidak memakainya.
        let config = hpet.read(REG_CONFIG) & !CONFIG_LEGACY_REPLACEMENT;
        hpet.write(REG_CONFIG, config | CONFIG_ENABLE);
        Ok(hpet)
    }

    fn read(&self, reg: u64) -> u64 {
        // SAFETY: `base` memetakan blok register HPET tanpa cache, dan
        // register 64 bit ini rata 8 byte.
        unsafe { (self.base + reg).as_ptr::<u64>().read_volatile() }
    }

    fn write(&self, reg: u64, value: u64) {
        // SAFETY: seperti `read`.
        unsafe { (self.base + reg).as_mut_ptr::<u64>().write_volatile(value) }
    }

    pub fn frequency_hz(&self) -> u64 {
        FEMTOS_PER_SECOND / self.period_fs
    }

    /// Main counter selebar 64 bit, sehingga praktis tidak pernah kembali ke
    /// nol dan aman dipakai sebagai jam.
    pub fn is_64bit(&self) -> bool {
        self.counter_mask == u64::MAX
    }

    pub fn counter(&self) -> u64 {
        self.read(REG_COUNTER) & self.counter_mask
    }

    /// Detak counter dari `start` sampai `end`, memperhitungkan putaran
    /// counter 32 bit.
    pub fn elapsed(&self, start: u64, end: u64) -> u64 {
        end.wrapping_sub(start) & self.counter_mask
    }

    pub fn ticks_to_nanos(&self, ticks: u64) -> u64 {
        (u128::from(ticks) * u128::from(self.period_fs) / FEMTOS_PER_NANO) as u64
    }

    pub fn nanos_to_ticks(&self, nanos: u64) -> u64 {
        (u128::from(nanos) * FEMTOS_PER_NANO / u128::from(self.period_fs)) as u64
    }
}

/// Register comparator `n`.
#[cfg(feature = "ktest")]
const fn timer_config(n: u64) -> u64 {
    0x100 + 0x20 * n
}

#[cfg(feature = "ktest")]
const fn timer_comparator(n: u64) -> u64 {
    0x108 + 0x20 * n
}

#[cfg(feature = "ktest")]
const TIMER_LEVEL: u64 = 1 << 1;
#[cfg(feature = "ktest")]
const TIMER_INTERRUPT_ENABLE: u64 = 1 << 2;
#[cfg(feature = "ktest")]
const TIMER_PERIODIC: u64 = 1 << 3;

/// Pemicu interrupt HPET untuk menguji jalur IRQ perangkat sampai ke CPU.
#[cfg(feature = "ktest")]
impl Hpet {
    /// Memicu comparator 0 sekali setelah `nanos`, dalam mode legacy
    /// replacement (IRQ ISA 0, edge).
    pub fn fire_legacy_timer0(&self, nanos: u64) {
        self.write(
            REG_CONFIG,
            self.read(REG_CONFIG) | CONFIG_LEGACY_REPLACEMENT,
        );
        let config = self.read(timer_config(0)) & !(TIMER_LEVEL | TIMER_PERIODIC);
        self.write(timer_config(0), config | TIMER_INTERRUPT_ENABLE);
        let target = self.counter().wrapping_add(self.nanos_to_ticks(nanos)) & self.counter_mask;
        self.write(timer_comparator(0), target);
    }

    pub fn stop_legacy_timer0(&self) {
        let config = self.read(timer_config(0)) & !TIMER_INTERRUPT_ENABLE;
        self.write(timer_config(0), config);
        self.write(
            REG_CONFIG,
            self.read(REG_CONFIG) & !CONFIG_LEGACY_REPLACEMENT,
        );
    }
}

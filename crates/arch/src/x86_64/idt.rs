//! IDT (Interrupt Descriptor Table).
//!
//! Semua 256 vektor diarahkan ke stub di `entry`. Satu IDT dipakai bersama
//! oleh semua CPU, karena isinya sama.

use core::mem::size_of;

#[cfg(target_os = "none")]
use core::arch::asm;
#[cfg(target_os = "none")]
use core::cell::UnsafeCell;

use super::gdt::KERNEL_CODE_SELECTOR;

const PRESENT: u8 = 1 << 7;
/// Interrupt gate: CPU mematikan interrupt (IF = 0) saat masuk handler.
/// Semua vektor memakai jenis gate ini supaya handler tidak pernah
/// terinterupsi sebelum sempat menyimpan state.
const TYPE_INTERRUPT_GATE: u8 = 0xe;

/// Satu entri IDT (gate descriptor) 64-bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Gate {
    offset_low: u16,
    selector: u16,
    /// Bit 0-2: slot IST (0 berarti tidak memakai IST).
    ist: u8,
    attributes: u8,
    offset_middle: u16,
    offset_high: u32,
    _reserved: u32,
}

const _: () = assert!(size_of::<Gate>() == 16);

impl Gate {
    const MISSING: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        attributes: 0,
        offset_middle: 0,
        offset_high: 0,
        _reserved: 0,
    };

    /// Gate ke `handler` dengan slot IST `ist` (0 = tanpa IST) dan level
    /// privilese minimum `dpl` untuk memicunya dengan instruksi `int`.
    pub const fn new(handler: u64, ist: u8, dpl: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector: KERNEL_CODE_SELECTOR,
            ist: ist & 0b111,
            attributes: PRESENT | ((dpl & 0b11) << 5) | TYPE_INTERRUPT_GATE,
            offset_middle: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            _reserved: 0,
        }
    }

    pub const fn handler(&self) -> u64 {
        self.offset_low as u64 | (self.offset_middle as u64) << 16 | (self.offset_high as u64) << 32
    }
}

/// Interrupt Descriptor Table.
#[repr(C, align(16))]
pub struct Idt([Gate; 256]);

#[cfg(target_os = "none")]
struct IdtCell(UnsafeCell<Idt>);

// SAFETY: IDT hanya ditulis oleh `init`, yang menurut kontraknya dipanggil
// sekali sebelum CPU mana pun memuat IDT. Setelah itu hanya dibaca.
#[cfg(target_os = "none")]
unsafe impl Sync for IdtCell {}

#[cfg(target_os = "none")]
static IDT: IdtCell = IdtCell(UnsafeCell::new(Idt([Gate::MISSING; 256])));

/// Gate untuk satu vektor: slot IST dan DPL-nya.
pub const fn gate_options(vector: u8) -> (u8, u8) {
    use super::gdt::{IST_DOUBLE_FAULT, IST_MACHINE_CHECK, IST_NMI};
    match vector {
        2 => (IST_NMI, 0),
        8 => (IST_DOUBLE_FAULT, 0),
        18 => (IST_MACHINE_CHECK, 0),
        // `int3` dan `into` boleh dipanggil dari user mode (dipakai debugger).
        3 | 4 => (0, 3),
        _ => (0, 0),
    }
}

/// Mengisi IDT dengan stub untuk setiap vektor.
///
/// # Safety
///
/// Dipanggil tepat sekali, sebelum CPU mana pun memanggil [`load`].
#[cfg(target_os = "none")]
pub(crate) unsafe fn init() {
    // SAFETY: dijamin oleh pemanggil: belum ada yang membaca IDT.
    let idt = unsafe { &mut *IDT.0.get() };
    for (vector, gate) in (0..=u8::MAX).zip(idt.0.iter_mut()) {
        let (ist, dpl) = gate_options(vector);
        *gate = Gate::new(super::entry::stub_address(vector), ist, dpl);
    }
}

/// Memuat IDT ke CPU yang sedang berjalan.
///
/// # Safety
///
/// [`init`] harus sudah dipanggil.
#[cfg(target_os = "none")]
pub(crate) unsafe fn load() {
    // SAFETY: IDT adalah static, jadi alamatnya tetap selamanya.
    let pointer = super::DescriptorTablePointer::new(unsafe { &*IDT.0.get() });
    // SAFETY: dijamin oleh pemanggil: semua gate sudah valid.
    unsafe { asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_splits_handler_address() {
        let gate = Gate::new(0xffff_ffff_8012_3456, 0, 0);
        assert_eq!(gate.offset_low, 0x3456);
        assert_eq!(gate.offset_middle, 0x8012);
        assert_eq!(gate.offset_high, 0xffff_ffff);
        assert_eq!(gate.handler(), 0xffff_ffff_8012_3456);
        assert_eq!(gate.selector, KERNEL_CODE_SELECTOR);
    }

    #[test]
    fn gate_encodes_attributes() {
        assert_eq!(Gate::new(0, 0, 0).attributes, 0x8e);
        assert_eq!(Gate::new(0, 0, 3).attributes, 0xee);
        assert_eq!(Gate::new(0, 1, 0).ist, 1);
    }

    #[test]
    fn critical_exceptions_use_ist() {
        assert_ne!(gate_options(2).0, 0, "NMI");
        assert_ne!(gate_options(8).0, 0, "double fault");
        assert_ne!(gate_options(18).0, 0, "machine check");
        assert_eq!(gate_options(14).0, 0, "page fault");
    }

    #[test]
    fn only_breakpoint_and_overflow_are_user_callable() {
        for vector in 0..=u8::MAX {
            let (_, dpl) = gate_options(vector);
            assert_eq!(dpl == 3, matches!(vector, 3 | 4), "vector {vector}");
        }
    }
}

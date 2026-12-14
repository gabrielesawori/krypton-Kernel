//! Interrupt perangkat: PIC 8259 dimatikan, local APIC di setiap CPU, dan
//! I/O APIC untuk IRQ dari perangkat.
//!
//! Tata letak vektor:
//!
//! | Vektor | Isi |
//! |---|---|
//! | `0x00`–`0x1f` | exception CPU |
//! | `0x20`–`0x2f` | PIC 8259 (semua di-mask; hanya interrupt palsu yang bisa datang) |
//! | `0x30` | timer local APIC |
//! | `0x31`–`0xef` | dialokasikan dinamis ([`allocate_vector`]) |
//! | `0xfe` | error local APIC |
//! | `0xff` | interrupt palsu local APIC |
//!
//! Handler berjalan dengan interrupt mati, jadi harus pendek: catat status,
//! bangunkan yang menunggu, selesai (ROADMAP §4.2).

use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

use ::acpi::{Madt, Polarity, Trigger};
use ::mm::{PAGE_SIZE, PageFlags, PhysAddr};
use arch::x86_64::apic::{ApicBase, Lint, LocalApic, Mode};
use arch::x86_64::ioapic::{IoApic, RedirectionEntry};
use arch::x86_64::pic;

use crate::mm::mmio;
use crate::platform;
use crate::sync::{Once, SpinLock};

/// Vektor yang ditetapkan kernel.
pub mod vector {
    pub const LEGACY_PIC: u8 = 0x20;
    pub const TIMER: u8 = 0x30;
    pub const DYNAMIC_FIRST: u8 = 0x31;
    pub const DYNAMIC_LAST: u8 = 0xef;
    pub const APIC_ERROR: u8 = 0xfe;
    pub const SPURIOUS: u8 = 0xff;
}

static LOCAL_APIC: Once<LocalApic> = Once::new();
static IO_APICS: Once<Vec<SpinLock<IoApic>>> = Once::new();
/// Handler per vektor, disimpan sebagai pointer `fn()`; null berarti kosong.
static HANDLERS: [AtomicPtr<()>; 256] = [const { AtomicPtr::new(ptr::null_mut()) }; 256];
static NEXT_VECTOR: AtomicU8 = AtomicU8::new(vector::DYNAMIC_FIRST);

/// Menyiapkan pengendali interrupt di BSP. Interrupt tetap mati sampai
/// kernel menyalakannya.
pub fn init(madt: Option<&Madt>) {
    // Tanpa MADT, anggap PC biasa yang punya PIC.
    if madt.is_none_or(|madt| madt.has_legacy_pics) {
        // SAFETY: dipanggil sekali saat boot dengan interrupt mati; vektor
        // 0x20–0x2f tidak dipakai exception.
        unsafe { pic::disable(vector::LEGACY_PIC) };
    }

    ApicBase::read().enable();
    let base = ApicBase::read();
    let mode = if base.x2apic() {
        Mode::X2Apic
    } else {
        let mmio = mmio::map_physical(
            base.address(),
            PAGE_SIZE,
            PageFlags::WRITE | PageFlags::UNCACHED,
        )
        .expect("cannot map the local APIC");
        Mode::XApic { base: mmio }
    };
    // SAFETY: mode dibaca dari MSR APIC CPU ini, dan halaman MMIO (untuk
    // xAPIC) baru saja dipetakan tanpa cache secara permanen.
    let apic = LOCAL_APIC.set(unsafe { LocalApic::new(mode) });
    apic.enable(vector::SPURIOUS, vector::APIC_ERROR);
    if let Some(madt) = madt {
        configure_nmis(apic, madt);
    }

    let io_apics = madt.map_or_else(Vec::new, |madt| {
        madt.io_apics
            .iter()
            .map(|io| {
                let mmio = mmio::map_physical(
                    PhysAddr::new(u64::from(io.address)),
                    PAGE_SIZE,
                    PageFlags::WRITE | PageFlags::UNCACHED,
                )
                .expect("cannot map an I/O APIC");
                // SAFETY: halaman MMIO I/O APIC ini baru dipetakan tanpa
                // cache dan hanya diakses lewat lock ini.
                let mut ioapic = unsafe { IoApic::new(mmio, io.gsi_base) };
                ioapic.disable_all();
                log::debug!(
                    "interrupts: I/O APIC {} at {:#x}, GSIs {:?}",
                    ioapic.id(),
                    io.address,
                    ioapic.gsis()
                );
                SpinLock::new(ioapic)
            })
            .collect()
    });

    let (version, lvt_entries) = apic.version();
    log::info!(
        "interrupts: local APIC id {} ({}, version {version:#x}, {lvt_entries} LVT entries), \
         {} I/O APIC(s)",
        apic.id(),
        match mode {
            Mode::X2Apic => "x2APIC",
            Mode::XApic { .. } => "xAPIC",
        },
        io_apics.len(),
    );
    IO_APICS.set(io_apics);
}

/// Memasang NMI di kaki LINT sesuai MADT untuk CPU ini.
fn configure_nmis(apic: &LocalApic, madt: &Madt) {
    let id = apic.id();
    let Some(uid) = madt
        .processors
        .iter()
        .find(|p| p.apic_id == id)
        .map(|p| p.uid)
    else {
        log::warn!("interrupts: APIC id {id} is not in the MADT; NMIs left masked");
        return;
    };
    for nmi in madt
        .local_apic_nmis
        .iter()
        .filter(|nmi| nmi.applies_to(uid))
    {
        let lint = match nmi.lint {
            0 => Lint::Lint0,
            1 => Lint::Lint1,
            other => {
                log::warn!("interrupts: MADT names invalid LINT{other} for NMI");
                continue;
            }
        };
        apic.set_nmi(
            lint,
            nmi.polarity == Polarity::ActiveLow,
            nmi.trigger == Trigger::Level,
        );
    }
}

pub fn local_apic() -> &'static LocalApic {
    LOCAL_APIC.get().expect("interrupts not initialized")
}

/// Mengambil satu vektor yang belum dipakai. Vektor tidak pernah
/// dikembalikan; jumlahnya cukup untuk perangkat platform.
pub fn allocate_vector() -> u8 {
    let vector = NEXT_VECTOR.fetch_add(1, Ordering::Relaxed);
    assert!(
        (vector::DYNAMIC_FIRST..=vector::DYNAMIC_LAST).contains(&vector),
        "out of interrupt vectors"
    );
    vector
}

/// Memasang `handler` untuk `vector`. Panic jika vektor sudah punya handler.
pub fn register(vector: u8, handler: fn()) {
    let previous = HANDLERS[usize::from(vector)].compare_exchange(
        ptr::null_mut(),
        handler as *mut (),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    assert!(previous.is_ok(), "vector {vector:#x} already has a handler");
}

#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "drivers do not unload yet")
)]
pub fn unregister(vector: u8) {
    HANDLERS[usize::from(vector)].store(ptr::null_mut(), Ordering::Release);
}

/// Meneruskan IRQ ISA `irq` sebagai `vector` ke CPU ini, mengikuti override
/// di MADT (misalnya IRQ 0 yang tersambung ke GSI 2).
pub fn route_isa_irq(irq: u8, vector: u8) {
    let (gsi, active_low, level) = match platform::get()
        .madt
        .as_ref()
        .and_then(|madt| madt.isa_override(irq))
    {
        // Sinyal "conforming" mengikuti standar ISA: aktif tinggi, edge.
        Some(o) => (
            o.gsi,
            o.polarity == Polarity::ActiveLow,
            o.trigger == Trigger::Level,
        ),
        None => (u32::from(irq), false, false),
    };
    let destination = local_apic().id();
    let destination = u8::try_from(destination)
        .expect("I/O APIC destinations above 255 need interrupt remapping");
    set_gsi(
        gsi,
        Some(RedirectionEntry::new(
            vector,
            destination,
            active_low,
            level,
        )),
    );
}

/// Mengubah entri redirection untuk `gsi`; `None` me-mask-nya.
pub fn set_gsi(gsi: u32, entry: Option<RedirectionEntry>) {
    let io_apics = IO_APICS.get().expect("interrupts not initialized");
    let ioapic = io_apics
        .iter()
        .find(|io| io.lock().gsis().contains(&gsi))
        .unwrap_or_else(|| panic!("no I/O APIC handles GSI {gsi}"));
    ioapic
        .lock()
        .set_entry(gsi, entry.unwrap_or(RedirectionEntry::DISABLED));
}

/// Me-mask IRQ ISA `irq` di GSI-nya (setelah override MADT).
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "drivers do not unload yet")
)]
pub fn mask_isa_irq(irq: u8) {
    let gsi = platform::get()
        .madt
        .as_ref()
        .and_then(|madt| madt.isa_override(irq))
        .map_or(u32::from(irq), |o| o.gsi);
    set_gsi(gsi, None);
}

/// Menangani interrupt `vector` (bukan exception). Dipanggil dari trap
/// handler dengan interrupt mati.
pub fn handle(vector: u8) {
    match vector {
        // Interrupt palsu tidak boleh di-EOI.
        vector::SPURIOUS => {}
        v if (vector::LEGACY_PIC..vector::LEGACY_PIC + 16).contains(&v) => {}
        vector::APIC_ERROR => {
            let apic = local_apic();
            log::warn!("local APIC error, status {:#x}", apic.clear_errors());
            apic.eoi();
        }
        _ => {
            let handler = HANDLERS[usize::from(vector)].load(Ordering::Acquire);
            assert!(!handler.is_null(), "unexpected interrupt {vector:#x}");
            // SAFETY: pointer non-null di tabel hanya berasal dari `register`,
            // yang menyimpan `fn()` apa adanya.
            let handler: fn() = unsafe { core::mem::transmute(handler) };
            handler();
            local_apic().eoi();
        }
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use core::sync::atomic::AtomicU32;

    use super::*;
    use crate::time::wait_until;

    static SELF_IPIS: AtomicU32 = AtomicU32::new(0);

    fn count_self_ipi() {
        SELF_IPIS.fetch_add(1, Ordering::Relaxed);
    }

    ktest::ktest! {
        fn self_ipi_reaches_registered_handler() {
            let vector = allocate_vector();
            register(vector, count_self_ipi);
            let before = SELF_IPIS.load(Ordering::Relaxed);
            local_apic().send_self_ipi(vector);
            assert!(
                wait_until(100, || SELF_IPIS.load(Ordering::Relaxed) == before + 1),
                "self IPI was not delivered"
            );
            unregister(vector);
        }

        /// Entri I/O APIC mulai ter-mask; hanya driver yang sudah memasang
        /// handler (misalnya TTY untuk COM1) yang membukanya.
        fn only_io_apic_entries_with_handlers_are_unmasked() {
            let io_apics = IO_APICS.get().expect("interrupts initialized");
            assert!(!io_apics.is_empty());
            for ioapic in io_apics {
                let mut ioapic = ioapic.lock();
                for gsi in ioapic.gsis() {
                    let entry = ioapic.entry(gsi);
                    let handler = &HANDLERS[usize::from(entry.vector())];
                    assert!(
                        entry.is_masked() || !handler.load(Ordering::Acquire).is_null(),
                        "GSI {gsi} is unmasked without a handler (vector {:#x})",
                        entry.vector()
                    );
                }
            }
        }
    }
}

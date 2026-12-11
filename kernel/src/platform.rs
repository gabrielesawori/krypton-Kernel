//! Deskripsi platform dari ACPI: CPU, pengendali interrupt, dan HPET.
//!
//! Tabel dibaca sekali saat boot. Hasilnya disimpan di [`Platform`] dan
//! dipakai subsistem lain lewat [`get`].

use core::slice;

use ::acpi::{Hpet, Madt, PhysicalMemory, Tables};
use ::mm::{PageFlags, PhysAddr};

use crate::boot::BootInfo;
use crate::mm;
use crate::sync::Once;

/// Hasil penelusuran tabel ACPI. Tabel yang tidak ada atau rusak bernilai
/// `None`, dan kernel memakai cadangan (PIC/PIT) bila perlu.
#[derive(Debug, Default)]
pub struct Platform {
    pub madt: Option<Madt>,
    pub hpet: Option<Hpet>,
}

static PLATFORM: Once<Platform> = Once::new();

/// Akses ke tabel ACPI: lewat direct map jika tabelnya ada di RAM, atau lewat
/// pemetaan baru di jendela MMIO jika tidak.
struct AcpiMemory;

impl PhysicalMemory for AcpiMemory {
    fn read(&self, phys: u64, len: usize) -> Option<&[u8]> {
        let phys = PhysAddr::new(phys);
        let virt = if mm::direct_map_covers(phys, len as u64) {
            mm::phys_to_virt(phys)
        } else {
            mm::mmio::map_physical(phys, len as u64, PageFlags::READ_ONLY).ok()?
        };
        // SAFETY: `virt` memetakan `len` byte mulai dari `phys` secara
        // permanen, dan firmware tidak mengubah tabel ACPI selama kernel
        // berjalan.
        Some(unsafe { slice::from_raw_parts(virt.as_ptr(), len) })
    }
}

/// Membaca tabel ACPI. Dipanggil sekali, setelah [`mm::init`].
pub fn init(boot_info: &BootInfo) -> &'static Platform {
    let platform = match boot_info.rsdp {
        Some(rsdp) => discover(rsdp),
        None => Platform::default(),
    };
    PLATFORM.set(platform)
}

pub fn get() -> &'static Platform {
    PLATFORM.get().expect("platform not discovered yet")
}

fn discover(rsdp: PhysAddr) -> Platform {
    let tables = match Tables::new(&AcpiMemory, rsdp.as_u64()) {
        Ok(tables) => tables,
        Err(error) => {
            log::warn!("ACPI: {error}; continuing without ACPI");
            return Platform::default();
        }
    };
    let oem = core::str::from_utf8(&tables.oem_id)
        .unwrap_or("?")
        .trim_end();
    log::info!("ACPI: revision {}, OEM {oem}", tables.revision);
    for signature in tables.signatures() {
        match signature {
            Ok(signature) => log::debug!("ACPI: table {signature}"),
            Err(error) => log::warn!("ACPI: {error}"),
        }
    }

    let madt = tables.madt().unwrap_or_else(|error| {
        log::warn!("ACPI: {error}");
        None
    });
    let hpet = tables.hpet().unwrap_or_else(|error| {
        log::warn!("ACPI: {error}");
        None
    });

    match &madt {
        Some(madt) => log::info!(
            "ACPI: {} CPUs ({} enabled), {} I/O APIC(s), {} IRQ overrides",
            madt.processors.len(),
            madt.processors.iter().filter(|p| p.enabled).count(),
            madt.io_apics.len(),
            madt.overrides.len(),
        ),
        None => log::warn!("ACPI: no MADT"),
    }
    match &hpet {
        Some(hpet) => log::info!(
            "ACPI: HPET at {:#x}, {} comparators",
            hpet.address,
            hpet.comparators
        ),
        None => log::info!("ACPI: no HPET"),
    }
    Platform { madt, hpet }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::*;

    ktest::ktest! {
        fn madt_describes_this_machine() {
            let madt = get().madt.as_ref().expect("QEMU provides a MADT");
            let id = crate::irq::local_apic().id();
            assert!(
                madt.processors.iter().any(|p| p.apic_id == id && p.enabled),
                "boot CPU (APIC id {id}) missing from the MADT"
            );
            assert!(!madt.io_apics.is_empty(), "QEMU has an I/O APIC");
        }
    }
}

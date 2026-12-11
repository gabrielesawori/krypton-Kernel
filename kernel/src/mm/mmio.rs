//! Pemetaan memori fisik di luar direct map: register perangkat (MMIO) dan
//! tabel firmware yang tidak berada di RAM.
//!
//! Alamat virtualnya diambil berurutan dari jendela khusus. Pemetaan tidak
//! pernah dilepas: perangkat platform (APIC, HPET) dipakai sampai mesin mati.
//! Pelepasan menyusul bersama driver yang bisa dicabut (PCI hotplug).

use arch::x86_64::paging::MapError;
use mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr, align_up};

use super::paging;
use crate::sync::SpinLock;

/// Awal jendela MMIO: satu entri PML4 (512 GiB), jauh di atas direct map.
pub const WINDOW_START: u64 = 0xffff_e000_0000_0000;
const WINDOW_END: u64 = WINDOW_START + (512 << 30);
const HUGE_PAGE: u64 = 2 << 20;

/// Alamat virtual berikutnya yang belum dipakai.
static NEXT: SpinLock<u64> = SpinLock::new(WINDOW_START);

/// Memetakan `[phys, phys + len)` secara permanen dengan izin `flags`, lalu
/// mengembalikan alamat virtual untuk `phys`.
///
/// Untuk register perangkat, `flags` harus berisi [`PageFlags::UNCACHED`].
pub fn map_physical(phys: PhysAddr, len: u64, flags: PageFlags) -> Result<VirtAddr, MapError> {
    let start = phys.align_down(PAGE_SIZE);
    let size = align_up(phys.as_u64() + len.max(1), PAGE_SIZE) - start.as_u64();
    // Region besar (misalnya framebuffer) diberi alamat rata 2 MiB supaya
    // bisa memakai halaman besar jika alamat fisiknya juga rata.
    let align = if size >= HUGE_PAGE {
        HUGE_PAGE
    } else {
        PAGE_SIZE
    };
    let virt = {
        let mut next = NEXT.lock();
        let virt = align_up(*next, align);
        assert!(
            virt + size <= WINDOW_END,
            "MMIO window exhausted mapping {size:#x} bytes at {phys:#x}"
        );
        *next = virt + size;
        VirtAddr::new(virt)
    };
    paging::map_range(virt, start, size, flags | PageFlags::GLOBAL)?;
    Ok(virt + phys.offset_in(PAGE_SIZE))
}

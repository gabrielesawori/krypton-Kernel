//! Manajemen memori kernel: allocator frame fisik, page table kernel, dan heap.
//!
//! Tata letak ruang alamat virtual kernel (higher half):
//!
//! | Alamat | Isi | Izin |
//! |---|---|---|
//! | `hhdm_offset` + fisik | direct map seluruh RAM (offset dari Limine) | `rw-` |
//! | `0xffff_e000_0000_0000` | jendela MMIO, 512 GiB ([`mmio`]) | sesuai pemetaan |
//! | `0xffff_ffff_8000_0000` | image kernel: `.text`, `.rodata`, `.data`/`.bss` | `r-x`, `r--`, `rw-` |
//!
//! Halaman di bawah setiap stack kernel sengaja tidak dipetakan (guard page),
//! sehingga stack overflow memicu fault yang terlaporkan.

pub mod frame;
pub mod heap;
pub mod mmio;
pub(crate) mod paging;

use core::sync::atomic::{AtomicU64, Ordering};

use mm::buddy::MAX_ORDER;
use mm::{PAGE_SIZE, PhysAddr, VirtAddr, align_up};

use crate::boot::BootInfo;
use crate::units::Bytes;

static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);

/// Menyiapkan allocator frame lalu berpindah ke page table milik kernel.
pub fn init(boot_info: &BootInfo) {
    // Heap mengandalkan blok di direct map serata blok fisiknya.
    assert!(
        boot_info.hhdm_offset.is_multiple_of(PAGE_SIZE << MAX_ORDER),
        "direct map offset {:#x} is not aligned to the largest frame block",
        boot_info.hhdm_offset,
    );
    let top = boot_info
        .memory_map
        .entries()
        .iter()
        .map(|e| e.base + e.length)
        .max()
        .unwrap_or(0);
    assert!(
        boot_info.hhdm_offset + top <= mmio::WINDOW_START,
        "direct map would overlap the MMIO window"
    );
    HHDM_OFFSET.store(boot_info.hhdm_offset, Ordering::Relaxed);
    frame::init(boot_info.memory_map.entries());
    paging::init(boot_info);

    let stats = frame::stats();
    log::info!(
        "memory: {} free of {} managed",
        Bytes(stats.free_frames as u64 * PAGE_SIZE),
        Bytes(stats.managed_frames as u64 * PAGE_SIZE),
    );
}

/// Alamat virtual (direct map) untuk alamat fisik `addr`.
pub fn phys_to_virt(addr: PhysAddr) -> VirtAddr {
    VirtAddr::new(addr.as_u64() + HHDM_OFFSET.load(Ordering::Relaxed))
}

/// Alamat fisik untuk alamat `addr` di direct map (kebalikan [`phys_to_virt`]).
pub fn virt_to_phys(addr: VirtAddr) -> PhysAddr {
    let offset = HHDM_OFFSET.load(Ordering::Relaxed);
    assert!(addr.as_u64() >= offset, "{addr:?} is not in the direct map");
    PhysAddr::new(addr.as_u64() - offset)
}

/// Apakah seluruh `[phys, phys + len)` bisa dibaca lewat direct map.
pub fn direct_map_covers(phys: PhysAddr, len: u64) -> bool {
    let start = phys.align_down(PAGE_SIZE).as_u64();
    let end = align_up(phys.as_u64() + len.max(1), PAGE_SIZE);
    (start..end).step_by(PAGE_SIZE as usize).all(|page| {
        let page = PhysAddr::new(page);
        paging::translate(phys_to_virt(page)).is_some_and(|t| t.phys == page)
    })
}

/// Semua guard page stack kernel, beserta nama stack-nya.
fn stack_guard_pages() -> impl Iterator<Item = (&'static str, VirtAddr)> {
    arch::stack_guard_pages()
        .into_iter()
        .chain([("boot stack", crate::BOOT_STACK.guard_page())])
}

/// Nama stack yang guard page-nya mengenai `addr`, jika ada.
///
/// Batas atasnya inklusif: saat `push` gagal karena stack penuh, RSP masih
/// menunjuk tepat ke dasar stack, satu byte di atas guard page.
pub fn stack_overflowed_into(addr: VirtAddr) -> Option<&'static str> {
    stack_guard_pages()
        .find(|&(_, guard)| addr >= guard && addr <= guard + PAGE_SIZE)
        .map(|(name, _)| name)
}

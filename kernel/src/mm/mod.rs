//! Manajemen memori kernel: allocator frame fisik dan page table kernel.
//!
//! Tata letak ruang alamat virtual kernel (higher half):
//!
//! | Alamat | Isi | Izin |
//! |---|---|---|
//! | `hhdm_offset` + fisik | direct map seluruh RAM (offset dari Limine) | `rw-` |
//! | `0xffff_ffff_8000_0000` | image kernel: `.text`, `.rodata`, `.data`/`.bss` | `r-x`, `r--`, `rw-` |
//!
//! Halaman di bawah setiap stack kernel sengaja tidak dipetakan (guard page),
//! sehingga stack overflow memicu fault yang terlaporkan.

pub mod frame;
mod paging;

use core::sync::atomic::{AtomicU64, Ordering};

use mm::{PAGE_SIZE, PhysAddr, VirtAddr};

use crate::boot::BootInfo;
use crate::units::Bytes;

static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);

/// Menyiapkan allocator frame lalu berpindah ke page table milik kernel.
pub fn init(boot_info: &BootInfo) {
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

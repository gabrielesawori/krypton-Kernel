//! Allocator frame fisik global.
//!
//! Membungkus [`mm::buddy::BuddyAllocator`] dengan lock. Metadata per frame
//! diletakkan di awal region RAM terbesar dan diakses lewat direct map.

use core::mem::{MaybeUninit, size_of};

use mm::buddy::{BuddyAllocator, FrameInfo};
use mm::{PAGE_SIZE, Pfn, PhysAddr, align_down, align_up};

use super::phys_to_virt;
use crate::boot::{MemmapEntry, MemoryKind};
use crate::sync::SpinLock;
use crate::units::Bytes;

static ALLOCATOR: SpinLock<Option<BuddyAllocator<'static>>> = SpinLock::new(None);

/// Statistik allocator frame.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub free_frames: usize,
    pub managed_frames: usize,
}

pub(super) fn init(memory_map: &[&MemmapEntry]) {
    // Rentang frame utuh di setiap region RAM yang bebas dipakai.
    let usable = || {
        memory_map
            .iter()
            .filter(|e| e.kind() == MemoryKind::Usable)
            .filter_map(|e| {
                let start = align_up(e.base, PAGE_SIZE) / PAGE_SIZE;
                let end = align_down(e.base + e.length, PAGE_SIZE) / PAGE_SIZE;
                (start < end).then_some((start, end))
            })
    };

    let start = usable().map(|(s, _)| s).min().expect("no usable memory");
    let end = usable().map(|(_, e)| e).max().expect("no usable memory");
    let needed = BuddyAllocator::frames_needed(Pfn::new(start), Pfn::new(end));
    let metadata_frames = align_up((needed * size_of::<FrameInfo>()) as u64, PAGE_SIZE) / PAGE_SIZE;

    let (metadata_start, _) = usable()
        .filter(|(s, e)| e - s >= metadata_frames)
        .max_by_key(|(s, e)| e - s)
        .expect("no usable region is large enough for frame metadata");

    let storage_ptr = phys_to_virt(Pfn::new(metadata_start).addr()).as_mut_ptr();
    // SAFETY: region ini bertipe Usable, jadi tidak dipakai siapa pun, dan
    // terpetakan di direct map (baik oleh Limine maupun page table kernel).
    // Bagian ini tidak pernah diserahkan ke allocator (lihat di bawah), jadi
    // hidup selamanya dan hanya diakses lewat slice ini.
    let storage: &'static mut [MaybeUninit<FrameInfo>] =
        unsafe { core::slice::from_raw_parts_mut(storage_ptr, needed) };

    let mut allocator = BuddyAllocator::new(storage, Pfn::new(start), Pfn::new(end));
    for (s, e) in usable() {
        let s = if s == metadata_start {
            s + metadata_frames
        } else {
            s
        };
        allocator.add_free_range(Pfn::new(s), Pfn::new(e));
    }

    log::debug!(
        "frame allocator: metadata {} at {:#x}",
        Bytes(metadata_frames * PAGE_SIZE),
        Pfn::new(metadata_start).addr(),
    );
    *ALLOCATOR.lock() = Some(allocator);
}

fn with_allocator<R>(f: impl FnOnce(&mut BuddyAllocator<'static>) -> R) -> R {
    f(ALLOCATOR
        .lock()
        .as_mut()
        .expect("frame allocator not initialized"))
}

/// Mengalokasikan 2^`order` frame yang bersebelahan dan rata terhadap ukurannya.
pub fn alloc(order: usize) -> Option<PhysAddr> {
    with_allocator(|a| a.alloc(order)).map(Pfn::addr)
}

/// Seperti [`alloc`], tetapi isinya sudah dinolkan.
pub fn alloc_zeroed(order: usize) -> Option<PhysAddr> {
    let addr = alloc(order)?;
    let len = (PAGE_SIZE << order) as usize;
    // SAFETY: frame baru dialokasikan sehingga tidak dipakai pihak lain, dan
    // seluruhnya terpetakan di direct map.
    unsafe { phys_to_virt(addr).as_mut_ptr::<u8>().write_bytes(0, len) };
    Some(addr)
}

/// Mengembalikan blok yang didapat dari [`alloc`] dengan `order` yang sama.
///
/// # Safety
///
/// Tidak boleh ada yang memakai memori blok ini lagi setelah dibebaskan.
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first user is the kernel heap")
)]
pub unsafe fn free(addr: PhysAddr, order: usize) {
    with_allocator(|a| a.free(addr.pfn(), order));
}

pub fn stats() -> Stats {
    with_allocator(|a| Stats {
        free_frames: a.free_frames(),
        managed_frames: a.managed_frames(),
    })
}

#[cfg(feature = "ktest")]
mod tests {
    use super::*;

    ktest::ktest! {
        fn frames_round_trip_through_direct_map() {
            let before = stats().free_frames;

            let single = alloc_zeroed(0).expect("one frame");
            let block = alloc(3).expect("eight frames");
            assert!(block.is_aligned(8 * PAGE_SIZE));
            assert_eq!(stats().free_frames, before - 9);

            let ptr = phys_to_virt(single).as_mut_ptr::<u64>();
            // SAFETY: frame ini baru dialokasikan dan terpetakan di direct map.
            unsafe {
                assert_eq!(ptr.read(), 0, "alloc_zeroed must zero the frame");
                ptr.write_volatile(0x1234_5678_9abc_def0);
                assert_eq!(ptr.read_volatile(), 0x1234_5678_9abc_def0);
                free(single, 0);
                free(block, 3);
            }
            assert_eq!(stats().free_frames, before);
        }
    }
}

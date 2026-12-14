//! Allocator frame fisik global.
//!
//! Membungkus [`mm::buddy::BuddyAllocator`] dengan lock. Metadata per frame
//! diletakkan di awal region RAM terbesar dan diakses lewat direct map.
//!
//! Halaman user punya refcount sendiri (atomik, di luar lock allocator):
//! copy-on-write membuat satu frame dipetakan beberapa proses, dan frame baru
//! dikembalikan saat referensi terakhirnya dilepas.

use core::mem::{MaybeUninit, size_of};
use core::sync::atomic::{AtomicU32, Ordering};

use mm::buddy::{BuddyAllocator, FrameInfo};
use mm::{PAGE_SIZE, Pfn, PhysAddr, align_down, align_up};

use super::phys_to_virt;
use crate::boot::{MemmapEntry, MemoryKind};
use crate::sync::SpinLock;
use crate::units::Bytes;

static ALLOCATOR: SpinLock<Option<BuddyAllocator<'static>>> = SpinLock::new(None);

/// Refcount halaman user, satu per frame di `[first, first + counts.len())`.
struct RefTable {
    first: u64,
    counts: &'static [AtomicU32],
}

static REFS: crate::sync::Once<RefTable> = crate::sync::Once::new();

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
    // Metadata buddy, lalu tabel refcount untuk setiap frame yang dikelola.
    let refs_offset = align_up((needed * size_of::<FrameInfo>()) as u64, 8);
    let ref_count = (end - start) as usize;
    let metadata_bytes = refs_offset + (ref_count * size_of::<AtomicU32>()) as u64;
    let metadata_frames = align_up(metadata_bytes, PAGE_SIZE) / PAGE_SIZE;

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

    let refs_ptr = storage_ptr
        .cast::<u8>()
        .wrapping_add(refs_offset as usize)
        .cast::<AtomicU32>();
    // SAFETY: tabel refcount ada di bagian region metadata yang sama, sesudah
    // metadata buddy dan rata 8 byte. Diisi nol dulu, yang merupakan
    // `AtomicU32` yang sah.
    let counts = unsafe {
        refs_ptr.write_bytes(0, ref_count);
        core::slice::from_raw_parts(refs_ptr, ref_count)
    };
    REFS.set(RefTable {
        first: start,
        counts,
    });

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
pub unsafe fn free(addr: PhysAddr, order: usize) {
    with_allocator(|a| a.free(addr.pfn(), order));
}

fn refs(frame: PhysAddr) -> &'static AtomicU32 {
    let table = REFS.get().expect("frame allocator not initialized");
    let index = frame.pfn().as_u64().checked_sub(table.first);
    index
        .and_then(|i| table.counts.get(i as usize))
        .unwrap_or_else(|| panic!("frame {frame:#x} is not managed by the frame allocator"))
}

/// Frame baru berisi nol untuk halaman user, dengan satu referensi.
pub fn alloc_user_page() -> Option<PhysAddr> {
    let frame = alloc_zeroed(0)?;
    refs(frame).store(1, Ordering::Relaxed);
    Some(frame)
}

/// Menambah referensi ke halaman user (copy-on-write saat `fork`).
pub fn get_user_page(frame: PhysAddr) {
    let previous = refs(frame).fetch_add(1, Ordering::Relaxed);
    assert!(previous > 0, "get_user_page on a free frame {frame:#x}");
}

/// Jumlah address space yang memetakan halaman user ini.
pub fn user_page_refs(frame: PhysAddr) -> u32 {
    refs(frame).load(Ordering::Acquire)
}

/// Melepas satu referensi ke halaman user; frame dikembalikan ke allocator
/// jika itu referensi terakhir.
///
/// # Safety
///
/// Pemanggil memegang referensi itu dan tidak memakai frame lagi lewat
/// referensi tersebut.
pub unsafe fn put_user_page(frame: PhysAddr) {
    let previous = refs(frame).fetch_sub(1, Ordering::AcqRel);
    assert!(previous > 0, "put_user_page on a free frame {frame:#x}");
    if previous == 1 {
        // SAFETY: referensi terakhir baru saja dilepas.
        unsafe { free(frame, 0) };
    }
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

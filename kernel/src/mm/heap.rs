//! Heap kernel: allocator global untuk `Box`, `Vec`, `String`, dan lainnya.
//!
//! Membungkus [`mm::heap::Heap`] dengan lock. Halamannya diambil dari
//! allocator frame dan diakses lewat direct map, jadi heap tidak perlu
//! memetakan apa pun sendiri.
//!
//! Heap baru bisa dipakai setelah [`super::init`]. Alokasi sebelum itu
//! menyebabkan panic "frame allocator not initialized".

use core::alloc::{GlobalAlloc, Layout};
use core::ptr::{self, NonNull};

use mm::heap::{Block, Heap, PageSource, Stats};
use mm::{PhysAddr, VirtAddr};

use super::{frame, phys_to_virt, virt_to_phys};
use crate::sync::SpinLock;

/// Sumber halaman heap: allocator frame, dilihat lewat direct map.
struct FramePages;

// SAFETY: `frame::alloc(order)` mengembalikan blok 2^order frame yang rata
// terhadap ukurannya dan tidak dipakai siapa pun. Direct map memetakannya
// `rw-`, dan offset direct map rata terhadap blok terbesar (diperiksa di
// `mm::init`), jadi alamat virtualnya juga rata.
unsafe impl PageSource for FramePages {
    fn alloc_pages(&mut self, order: usize) -> Option<NonNull<u8>> {
        let virt = phys_to_virt(frame::alloc(order)?);
        NonNull::new(virt.as_mut_ptr())
    }

    unsafe fn free_pages(&mut self, block: NonNull<u8>, order: usize) {
        let phys: PhysAddr = virt_to_phys(VirtAddr::from_ptr(block.as_ptr()));
        // SAFETY: dijamin pemanggil: blok ini dari `alloc_pages(order)` dan
        // tidak dipakai lagi.
        unsafe { frame::free(phys, order) };
    }
}

struct KernelHeap(SpinLock<Heap<FramePages>>);

#[global_allocator]
static HEAP: KernelHeap = KernelHeap(SpinLock::new(Heap::new(FramePages)));

// SAFETY: semua akses ke heap melewati lock, dan `Heap` memenuhi kontrak
// `GlobalAlloc`: blok yang dikembalikan muat untuk `layout`, rata sesuai
// permintaan, dan tidak tumpang tindih dengan alokasi lain yang hidup.
unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0
            .lock()
            .alloc(layout)
            .map_or(ptr::null_mut(), NonNull::as_ptr)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: kontrak `GlobalAlloc::dealloc`: `ptr` (tidak null) didapat
        // dari allocator ini dengan `layout` yang sama.
        unsafe { self.0.lock().dealloc(NonNull::new_unchecked(ptr), layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: kontrak `GlobalAlloc::realloc`: `new_size` yang dibulatkan
        // ke `layout.align()` tidak melebihi `isize::MAX`.
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // Selama ukuran baru masih memetakan ke blok yang sama, blok lama
        // tetap dipakai tanpa menyalin.
        if Block::for_layout(layout) == Block::for_layout(new_layout) {
            return ptr;
        }
        // SAFETY: `new_layout` valid (lihat di atas) dan ukurannya tidak nol.
        let new_ptr = unsafe { self.alloc(new_layout) };
        if !new_ptr.is_null() {
            // SAFETY: kedua blok hidup, tidak tumpang tindih, dan masing-masing
            // muat untuk ukuran yang lebih kecil. Blok lama lalu dibebaskan
            // sesuai kontrak `realloc`.
            unsafe {
                ptr::copy_nonoverlapping(ptr, new_ptr, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
        }
        new_ptr
    }
}

#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first user outside tests is a memory report")
)]
pub fn stats() -> Stats {
    HEAP.0.lock().stats()
}

#[cfg(feature = "ktest")]
mod tests {
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::fmt::Write;

    use mm::PAGE_SIZE;

    use super::*;

    ktest::ktest! {
        fn collections_work_and_leak_nothing() {
            let before = stats().allocations;
            {
                let boxed = Box::new(0x1234_5678_u64);
                assert_eq!(*boxed, 0x1234_5678);

                // Tumbuh melewati semua kelas slab sampai blok halaman.
                let mut numbers = Vec::new();
                for i in 0..10_000u32 {
                    numbers.push(i);
                }
                assert!(numbers.iter().enumerate().all(|(i, &n)| n == i as u32));

                let mut text = String::new();
                for i in 0..100 {
                    write!(text, "{i},").unwrap();
                }
                assert!(text.starts_with("0,1,2,") && text.ends_with("98,99,"));

                let mut map = BTreeMap::new();
                for i in 0..1000u32 {
                    map.insert(i.wrapping_mul(2_654_435_761), i);
                }
                for i in (0..1000u32).step_by(2) {
                    assert_eq!(map.remove(&i.wrapping_mul(2_654_435_761)), Some(i));
                }
                assert_eq!(map.len(), 500);
                assert!(stats().allocations > before);
            }
            assert_eq!(stats().allocations, before, "heap allocations leaked");
        }

        fn large_and_overaligned_allocations() {
            let mut big = Vec::<u8>::with_capacity(1 << 20);
            big.resize(1 << 20, 0x5a);
            assert!(big.iter().all(|&b| b == 0x5a));

            let layout = Layout::from_size_align(64, 64 * 1024).unwrap();
            // SAFETY: layout tidak berukuran nol.
            let ptr = unsafe { alloc::alloc::alloc(layout) };
            assert!(!ptr.is_null());
            assert!(ptr.addr().is_multiple_of(64 * 1024));
            // SAFETY: `ptr` baru dialokasikan dengan `layout`.
            unsafe { alloc::alloc::dealloc(ptr, layout) };
        }

        fn random_allocations_keep_their_contents() {
            let before = stats();
            let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
            let mut random = move |n: u64| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed % n
            };
            let mut live: Vec<(Box<[u8]>, u8)> = Vec::new();
            for step in 0..20_000u32 {
                if live.is_empty() || random(100) < 55 {
                    let len = match random(10) {
                        0..=6 => 1 + random(256),
                        7..=8 => 1 + random(4096),
                        _ => 1 + random(64 * 1024),
                    } as usize;
                    let tag = step as u8;
                    live.push((alloc::vec![tag; len].into_boxed_slice(), tag));
                } else {
                    let (data, tag) = live.swap_remove(random(live.len() as u64) as usize);
                    assert!(data.iter().all(|&b| b == tag), "allocation was overwritten");
                }
            }
            for (data, tag) in &live {
                assert!(data.iter().all(|b| b == tag), "allocation was overwritten");
            }
            drop(live);
            assert_eq!(stats().allocations, before.allocations, "heap allocations leaked");
        }

        fn freed_heap_pages_return_to_frame_allocator() {
            let frames_before = frame::stats().free_frames;
            // Kapasitas dipesan sekaligus (satu blok halaman), jadi slab yang
            // terlibat hanya milik kelas 16 byte.
            let mut boxes: Vec<Box<[u8; 16]>> = Vec::with_capacity(10_000);
            boxes.extend((0..10_000).map(|_| Box::new([7; 16])));
            let used = frames_before - frame::stats().free_frames;
            assert!(used as u64 >= 10_000 * 16 / PAGE_SIZE, "slabs came from frames");
            drop(boxes);
            // Kelas 16 byte boleh menyimpan satu slab kosong.
            let kept = frames_before.saturating_sub(frame::stats().free_frames);
            assert!(kept <= 1, "{kept} frames were not returned");
        }
    }
}

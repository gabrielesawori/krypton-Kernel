//! Allocator frame fisik dengan algoritma buddy.
//!
//! Memori dibagi menjadi blok berukuran 2^order frame, dari order 0 (4 KiB)
//! sampai [`MAX_ORDER`] (4 MiB). Setiap blok rata terhadap ukurannya sendiri,
//! jadi "buddy" sebuah blok (pasangan yang bisa digabung dengannya) cukup
//! dihitung dengan XOR. Saat blok dibebaskan dan buddy-nya juga bebas dengan
//! order yang sama, keduanya digabung menjadi satu blok order berikutnya.
//!
//! Metadata disimpan per frame di array [`FrameInfo`], mirip `struct page` di
//! Linux, bukan di dalam memori bebas itu sendiri. Allocator jadi tidak perlu
//! menyentuh memori yang dikelolanya, dan array ini nanti juga menampung
//! refcount untuk copy-on-write (v0.3).
//!
//! Setiap frame selalu berada di salah satu keadaan berikut:
//! - `Reserved`: bukan milik allocator (lubang, kernel, metadata, MMIO);
//! - `Free` / `Allocated`: frame pertama (head) dari sebuah blok, beserta order-nya;
//! - `Tail`: frame di dalam blok, selain head.
//!
//! Berkat invariant ini, membebaskan frame yang bukan head dari blok yang
//! sedang dialokasikan (double free, order salah, atau alamat ngawur)
//! langsung terdeteksi.

use core::mem::MaybeUninit;

use crate::Pfn;

/// Order terbesar: blok 2^10 frame = 4 MiB.
pub const MAX_ORDER: usize = 10;
const ORDER_COUNT: usize = MAX_ORDER + 1;
const MAX_BLOCK_FRAMES: u64 = 1 << MAX_ORDER;
/// Penanda "tidak ada" di daftar berantai.
const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum State {
    Reserved,
    Free,
    Allocated,
    Tail,
}

/// Metadata satu frame fisik.
#[derive(Clone, Copy, Debug)]
pub struct FrameInfo {
    /// Tetangga di daftar blok bebas (hanya berarti untuk head yang `Free`).
    next: u32,
    prev: u32,
    order: u8,
    state: State,
}

impl FrameInfo {
    const RESERVED: Self = Self {
        next: NONE,
        prev: NONE,
        order: 0,
        state: State::Reserved,
    };
}

/// Allocator buddy untuk satu rentang frame fisik yang bersebelahan.
pub struct BuddyAllocator<'a> {
    frames: &'a mut [FrameInfo],
    /// PFN dari `frames[0]`. Rata terhadap blok `MAX_ORDER`, supaya
    /// perhitungan buddy lewat indeks cocok dengan perataan fisik.
    base: u64,
    free_lists: [u32; ORDER_COUNT],
    free_frames: usize,
    managed_frames: usize,
}

impl<'a> BuddyAllocator<'a> {
    /// Jumlah entri [`FrameInfo`] yang dibutuhkan untuk mengelola frame
    /// `[start, end)`. Rentang dibulatkan keluar ke batas blok `MAX_ORDER`.
    pub const fn frames_needed(start: Pfn, end: Pfn) -> usize {
        let base = crate::align_down(start.as_u64(), MAX_BLOCK_FRAMES);
        let top = crate::align_up(end.as_u64(), MAX_BLOCK_FRAMES);
        (top - base) as usize
    }

    /// Membuat allocator yang mencakup frame `[start, end)`, dengan semua frame
    /// berstatus reserved. Memori bebas ditambahkan lewat [`Self::add_free_range`].
    ///
    /// `storage` minimal sebesar [`Self::frames_needed`].
    pub fn new(storage: &'a mut [MaybeUninit<FrameInfo>], start: Pfn, end: Pfn) -> Self {
        assert!(start <= end, "invalid frame range {start:?}..{end:?}");
        let needed = Self::frames_needed(start, end);
        assert!(
            u32::try_from(needed).is_ok(),
            "too many frames for 32-bit indices"
        );
        assert!(
            storage.len() >= needed,
            "metadata storage too small: {} < {needed}",
            storage.len()
        );

        let storage = &mut storage[..needed];
        for entry in storage.iter_mut() {
            entry.write(FrameInfo::RESERVED);
        }
        // SAFETY: semua elemen sudah diinisialisasi tepat di atas, dan
        // `MaybeUninit<T>` punya layout yang sama dengan `T`.
        let frames =
            unsafe { &mut *(storage as *mut [MaybeUninit<FrameInfo>] as *mut [FrameInfo]) };

        Self {
            frames,
            base: crate::align_down(start.as_u64(), MAX_BLOCK_FRAMES),
            free_lists: [NONE; ORDER_COUNT],
            free_frames: 0,
            managed_frames: 0,
        }
    }

    /// Menyerahkan frame `[start, end)` ke allocator sebagai memori bebas.
    ///
    /// Panic jika rentang di luar cakupan allocator atau sudah pernah ditambahkan.
    pub fn add_free_range(&mut self, start: Pfn, end: Pfn) {
        let (mut pfn, end) = (start.as_u64(), end.as_u64());
        assert!(
            pfn <= end,
            "invalid frame range {start:?}..{:?}",
            Pfn::new(end)
        );

        while pfn < end {
            // Blok terbesar yang rata di `pfn` dan masih muat sebelum `end`.
            let mut order = MAX_ORDER;
            while order > 0 && (pfn % (1 << order) != 0 || pfn + (1 << order) > end) {
                order -= 1;
            }

            let index = self.index(Pfn::new(pfn));
            let block = &mut self.frames[index..index + (1 << order)];
            for frame in block {
                assert_eq!(
                    frame.state,
                    State::Reserved,
                    "frame range {start:?}..{:?} overlaps memory already managed",
                    Pfn::new(end)
                );
                frame.state = State::Tail;
            }

            self.managed_frames += 1 << order;
            self.free_frames += 1 << order;
            self.release(index, order);
            pfn += 1 << order;
        }
    }

    /// Mengalokasikan blok 2^`order` frame yang bersebelahan dan rata
    /// terhadap ukurannya. Mengembalikan frame pertamanya.
    pub fn alloc(&mut self, order: usize) -> Option<Pfn> {
        assert!(order <= MAX_ORDER, "order {order} exceeds MAX_ORDER");

        let mut current = (order..=MAX_ORDER).find(|&o| self.free_lists[o] != NONE)?;
        let index = self.free_lists[current] as usize;
        self.remove_free(index, current);

        // Pecah blok besar; separuh atasnya kembali ke daftar bebas.
        while current > order {
            current -= 1;
            let upper = index + (1 << current);
            self.push_free(upper, current);
        }

        let head = &mut self.frames[index];
        head.state = State::Allocated;
        head.order = order as u8;
        self.free_frames -= 1 << order;
        Some(Pfn::new(self.base + index as u64))
    }

    /// Membebaskan blok yang sebelumnya dikembalikan [`Self::alloc`] dengan
    /// `order` yang sama.
    ///
    /// Panic jika `pfn` bukan awal blok yang sedang dialokasikan dengan order
    /// itu (double free, order salah, atau alamat yang bukan milik allocator).
    pub fn free(&mut self, pfn: Pfn, order: usize) {
        let index = self.index(pfn);
        let info = self.frames[index];
        assert!(
            info.state == State::Allocated && usize::from(info.order) == order,
            "invalid free of {pfn:?} with order {order}: frame is {:?} (order {})",
            info.state,
            info.order,
        );

        self.frames[index].state = State::Tail;
        self.free_frames += 1 << order;
        self.release(index, order);
    }

    /// Jumlah frame yang sedang bebas.
    pub fn free_frames(&self) -> usize {
        self.free_frames
    }

    /// Jumlah frame yang dikelola (bebas maupun teralokasi).
    pub fn managed_frames(&self) -> usize {
        self.managed_frames
    }

    /// Jumlah blok bebas dengan order tertentu.
    pub fn free_blocks(&self, order: usize) -> usize {
        let mut count = 0;
        let mut index = self.free_lists[order];
        while index != NONE {
            count += 1;
            index = self.frames[index as usize].next;
        }
        count
    }

    /// Memasukkan blok `[index, index + 2^order)` yang semua framenya `Tail`
    /// ke daftar bebas, sambil menggabungkannya dengan buddy yang bebas.
    fn release(&mut self, mut index: usize, mut order: usize) {
        while order < MAX_ORDER {
            // Panjang `frames` kelipatan blok MAX_ORDER, jadi buddy selalu
            // berada di dalam array.
            let buddy = index ^ (1 << order);
            let info = self.frames[buddy];
            if info.state != State::Free || usize::from(info.order) != order {
                break;
            }
            self.remove_free(buddy, order);
            self.frames[buddy].state = State::Tail;
            index = index.min(buddy);
            order += 1;
        }
        self.push_free(index, order);
    }

    fn push_free(&mut self, index: usize, order: usize) {
        let head = self.free_lists[order];
        let frame = &mut self.frames[index];
        frame.state = State::Free;
        frame.order = order as u8;
        frame.prev = NONE;
        frame.next = head;
        if head != NONE {
            self.frames[head as usize].prev = index as u32;
        }
        self.free_lists[order] = index as u32;
    }

    fn remove_free(&mut self, index: usize, order: usize) {
        let FrameInfo { next, prev, .. } = self.frames[index];
        if prev == NONE {
            self.free_lists[order] = next;
        } else {
            self.frames[prev as usize].next = next;
        }
        if next != NONE {
            self.frames[next as usize].prev = prev;
        }
    }

    /// Indeks metadata untuk `pfn`. Panic jika di luar cakupan allocator.
    fn index(&self, pfn: Pfn) -> usize {
        pfn.as_u64()
            .checked_sub(self.base)
            .map(|i| i as usize)
            .filter(|&i| i < self.frames.len())
            .unwrap_or_else(|| panic!("{pfn:?} is outside the frame allocator"))
    }

    /// Memeriksa semua invariant struktur data. Hanya untuk tes.
    #[cfg(test)]
    fn check_invariants(&self) {
        let mut free = 0;
        let mut covered = vec![false; self.frames.len()];
        for order in 0..ORDER_COUNT {
            let mut prev = NONE;
            let mut index = self.free_lists[order];
            while index != NONE {
                let info = self.frames[index as usize];
                assert_eq!(info.state, State::Free);
                assert_eq!(usize::from(info.order), order);
                assert_eq!(info.prev, prev, "broken back link");
                assert_eq!(index as usize % (1 << order), 0, "misaligned free block");
                let start = index as usize;
                let block = &mut covered[start..start + (1 << order)];
                for (offset, seen) in block.iter_mut().enumerate() {
                    let i = start + offset;
                    assert!(!*seen, "free blocks overlap at index {i}");
                    *seen = true;
                    if offset != 0 {
                        assert_eq!(self.frames[i].state, State::Tail);
                    }
                }
                free += 1 << order;
                prev = index;
                index = info.next;
            }
        }
        assert_eq!(free, self.free_frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn storage(start: u64, end: u64) -> Vec<MaybeUninit<FrameInfo>> {
        let needed = BuddyAllocator::frames_needed(Pfn::new(start), Pfn::new(end));
        (0..needed).map(|_| MaybeUninit::uninit()).collect()
    }

    /// Generator acak deterministik (xorshift64) supaya tes bisa diulang.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    #[test]
    fn metadata_covers_whole_max_order_blocks() {
        assert_eq!(
            BuddyAllocator::frames_needed(Pfn::new(0), Pfn::new(1)),
            1024
        );
        assert_eq!(
            BuddyAllocator::frames_needed(Pfn::new(1000), Pfn::new(1030)),
            2048
        );
        assert_eq!(
            BuddyAllocator::frames_needed(Pfn::new(1024), Pfn::new(2048)),
            1024
        );
    }

    #[test]
    fn aligned_range_becomes_one_max_order_block() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(1024));
        assert_eq!(buddy.free_frames(), 1024);
        assert_eq!(buddy.free_blocks(MAX_ORDER), 1);
        buddy.check_invariants();
    }

    #[test]
    fn unaligned_range_is_split_into_aligned_blocks() {
        let mut storage = storage(3, 1000);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(3), Pfn::new(1000));
        buddy.add_free_range(Pfn::new(3), Pfn::new(1000));
        assert_eq!(buddy.free_frames(), 997);
        assert_eq!(buddy.managed_frames(), 997);
        buddy.check_invariants();

        let mut seen = Vec::new();
        while let Some(pfn) = buddy.alloc(0) {
            assert!(
                (3..1000).contains(&pfn.as_u64()),
                "{pfn:?} outside the added range"
            );
            seen.push(pfn);
        }
        assert_eq!(seen.len(), 997);
    }

    #[test]
    fn allocations_are_aligned_to_their_size() {
        let mut storage = storage(0, 4096);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(4096));
        buddy.add_free_range(Pfn::new(1), Pfn::new(4096));
        for order in 0..=MAX_ORDER {
            let pfn = buddy.alloc(order).expect("enough memory");
            assert_eq!(
                pfn.as_u64() % (1 << order),
                0,
                "order {order} block misaligned"
            );
        }
        buddy.check_invariants();
    }

    #[test]
    fn freeing_everything_merges_back() {
        let mut storage = storage(0, 2048);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(2048));
        buddy.add_free_range(Pfn::new(0), Pfn::new(2048));

        let frames: Vec<Pfn> = core::iter::from_fn(|| buddy.alloc(0)).collect();
        assert_eq!(frames.len(), 2048);
        assert_eq!(buddy.free_frames(), 0);
        assert_eq!(buddy.alloc(0), None);

        // Urutan pembebasan acak tetap harus menghasilkan blok yang utuh.
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        let mut frames = frames;
        for i in (1..frames.len()).rev() {
            frames.swap(i, rng.below(i as u64 + 1) as usize);
        }
        for pfn in frames {
            buddy.free(pfn, 0);
        }
        assert_eq!(buddy.free_frames(), 2048);
        assert_eq!(buddy.free_blocks(MAX_ORDER), 2);
        buddy.check_invariants();
    }

    #[test]
    fn adjacent_ranges_added_separately_merge() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(512));
        buddy.add_free_range(Pfn::new(512), Pfn::new(1024));
        assert_eq!(buddy.free_blocks(MAX_ORDER), 1);
        buddy.check_invariants();
    }

    #[test]
    fn nonzero_base_is_supported() {
        let (start, end) = (0x12_3456, 0x12_3456 + 5000);
        let mut storage = storage(start, end);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(start), Pfn::new(end));
        buddy.add_free_range(Pfn::new(start), Pfn::new(end));
        let block = buddy.alloc(4).unwrap();
        assert!(block.as_u64() >= start && block.as_u64() + 16 <= end);
        buddy.free(block, 4);
        assert_eq!(buddy.free_frames(), 5000);
        buddy.check_invariants();
    }

    #[test]
    #[should_panic(expected = "invalid free")]
    fn double_free_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(1024));
        let pfn = buddy.alloc(0).unwrap();
        // Alokasi kedua mencegah blok tergabung kembali menjadi head bebas
        // yang kebetulan sama dengan `pfn`.
        let _other = buddy.alloc(0).unwrap();
        buddy.free(pfn, 0);
        buddy.free(pfn, 0);
    }

    #[test]
    #[should_panic(expected = "invalid free")]
    fn wrong_order_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(1024));
        let pfn = buddy.alloc(2).unwrap();
        buddy.free(pfn, 1);
    }

    #[test]
    #[should_panic(expected = "invalid free")]
    fn freeing_middle_of_block_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(1024));
        let pfn = buddy.alloc(2).unwrap();
        buddy.free(Pfn::new(pfn.as_u64() + 1), 0);
    }

    #[test]
    #[should_panic(expected = "invalid free")]
    fn freeing_reserved_frame_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(16), Pfn::new(1024));
        buddy.free(Pfn::new(3), 0);
    }

    #[test]
    #[should_panic(expected = "outside the frame allocator")]
    fn freeing_foreign_frame_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.free(Pfn::new(5000), 0);
    }

    #[test]
    #[should_panic(expected = "overlaps memory already managed")]
    fn adding_a_range_twice_is_detected() {
        let mut storage = storage(0, 1024);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(1024));
        buddy.add_free_range(Pfn::new(0), Pfn::new(100));
        buddy.add_free_range(Pfn::new(50), Pfn::new(150));
    }

    #[test]
    fn random_alloc_free_never_overlaps() {
        const FRAMES: u64 = 8192;
        let mut storage = storage(0, FRAMES);
        let mut buddy = BuddyAllocator::new(&mut storage, Pfn::new(0), Pfn::new(FRAMES));
        // Rentang dengan lubang, seperti memory map sungguhan.
        buddy.add_free_range(Pfn::new(1), Pfn::new(3000));
        buddy.add_free_range(Pfn::new(3100), Pfn::new(FRAMES));
        let initial_free = buddy.free_frames();

        let mut rng = Rng(42);
        let mut owner = vec![false; FRAMES as usize];
        let mut live: Vec<(Pfn, usize)> = Vec::new();

        for step in 0..20_000 {
            if live.is_empty() || rng.below(3) != 0 {
                let order = rng.below(6) as usize;
                if let Some(pfn) = buddy.alloc(order) {
                    let start = pfn.as_u64() as usize;
                    for (i, taken) in owner[start..start + (1 << order)].iter_mut().enumerate() {
                        assert!(!*taken, "step {step}: frame {} handed out twice", start + i);
                        *taken = true;
                    }
                    assert!(!(3000..3100).contains(&start), "allocated from the hole");
                    live.push((pfn, order));
                }
            } else {
                let (pfn, order) = live.swap_remove(rng.below(live.len() as u64) as usize);
                let start = pfn.as_u64() as usize;
                owner[start..start + (1 << order)].fill(false);
                buddy.free(pfn, order);
            }
            if step % 1000 == 0 {
                buddy.check_invariants();
            }
        }

        for (pfn, order) in live.drain(..) {
            buddy.free(pfn, order);
        }
        assert_eq!(buddy.free_frames(), initial_free);
        buddy.check_invariants();
    }
}

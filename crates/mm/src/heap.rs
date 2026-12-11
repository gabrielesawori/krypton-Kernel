//! Heap kernel: allocator slab di atas sumber halaman (buddy).
//!
//! Permintaan kecil, sampai 2 KiB, dilayani dari *slab*: blok halaman yang
//! dipotong menjadi objek berukuran sama. Ada satu cache slab per kelas ukuran
//! ([`SIZE_CLASSES`]), mirip `kmalloc-*` di Linux. Permintaan yang lebih besar
//! langsung mengambil blok 2^order halaman dari sumbernya.
//!
//! Setiap slab diawali header berisi daftar objek bebas (berantai lewat objek
//! bebas itu sendiri) dan bitmap objek yang sedang dipakai. Slab selalu rata
//! terhadap ukurannya, jadi header sebuah objek ditemukan cukup dengan
//! membulatkan alamat objek ke bawah. Ukuran slab diketahui dari `Layout`,
//! yang juga diberikan saat dealokasi.
//!
//! Pemeriksaan yang selalu aktif: free ganda, free pointer yang bukan awal
//! objek slab atau dengan ukuran yang salah, dan daftar bebas yang rusak. Di
//! build debug, objek bebas juga diisi pola racun `0x6b` (sama dengan Linux)
//! yang diperiksa saat objek dialokasikan lagi, sehingga penulisan setelah
//! free (use-after-free) ikut terdeteksi.
//!
//! Heap ini belum per-CPU: di kernel ia dibungkus satu lock. Cache per-CPU
//! menyusul bersama dukungan SMP.

use core::alloc::Layout;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::slice;

use crate::PAGE_SIZE;
use crate::buddy::MAX_ORDER;

/// Ukuran objek setiap cache slab, dari kecil ke besar.
pub const SIZE_CLASSES: [usize; 10] = [16, 32, 64, 96, 128, 192, 256, 512, 1024, 2048];
const CLASS_COUNT: usize = SIZE_CLASSES.len();
const PAGE_BYTES: usize = PAGE_SIZE as usize;
/// Slab terbesar: 2^3 halaman = 32 KiB.
const MAX_SLAB_ORDER: usize = 3;
/// Batas jumlah slot per slab, sesuai panjang bitmap di header.
const MAX_SLOTS: usize = 256;
const SLAB_MAGIC: u32 = u32::from_be_bytes(*b"SLAB");
/// Pola pengisi objek bebas.
const POISON_FREE: u8 = 0x6b;
/// Peracunan objek bebas hanya di build debug karena biayanya sebanding
/// dengan ukuran objek.
const POISON: bool = cfg!(debug_assertions);
/// Byte di awal objek bebas yang dipakai untuk pointer daftar bebas.
const LINK_BYTES: usize = size_of::<*mut u8>();

/// Sumber halaman untuk [`Heap`].
///
/// # Safety
///
/// `alloc_pages(order)` harus mengembalikan blok `PAGE_SIZE << order` byte
/// yang rata terhadap ukurannya, bisa dibaca dan ditulis, dan tidak dipakai
/// pihak lain sampai diserahkan kembali lewat `free_pages`.
pub unsafe trait PageSource {
    fn alloc_pages(&mut self, order: usize) -> Option<NonNull<u8>>;

    /// Mengembalikan blok ke sumbernya.
    ///
    /// # Safety
    ///
    /// `block` didapat dari `alloc_pages(order)` dengan `order` yang sama dan
    /// tidak dipakai lagi.
    unsafe fn free_pages(&mut self, block: NonNull<u8>, order: usize);
}

/// Jenis blok yang melayani sebuah `Layout`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// Objek dari cache slab dengan indeks kelas ini di [`SIZE_CLASSES`].
    Small(usize),
    /// Blok 2^order halaman langsung dari sumber halaman.
    Large(usize),
}

impl Block {
    /// Blok terkecil yang muat untuk `layout`, atau `None` jika `layout`
    /// melebihi blok terbesar (4 MiB).
    pub const fn for_layout(layout: Layout) -> Option<Self> {
        let size = layout.size();
        let align = layout.align();
        let mut class = 0;
        while class < CLASS_COUNT {
            let class_size = SIZE_CLASSES[class];
            if class_size >= size && object_align(class_size) >= align {
                return Some(Self::Small(class));
            }
            class += 1;
        }
        // Blok buddy rata terhadap ukurannya, jadi cukup pastikan blok minimal
        // sebesar perataan yang diminta.
        let bytes = if size > align { size } else { align };
        let order = bytes
            .div_ceil(PAGE_BYTES)
            .next_power_of_two()
            .trailing_zeros() as usize;
        if order <= MAX_ORDER {
            Some(Self::Large(order))
        } else {
            None
        }
    }

    /// Ukuran blok dalam byte. Isi `layout` boleh berubah ukuran di tempat
    /// selama tetap memetakan ke blok yang sama.
    pub const fn size(self) -> usize {
        match self {
            Self::Small(class) => SIZE_CLASSES[class],
            Self::Large(order) => PAGE_BYTES << order,
        }
    }
}

/// Perataan alami objek berukuran `size` di dalam slab yang rata halaman.
const fn object_align(size: usize) -> usize {
    1 << size.trailing_zeros()
}

/// Tata letak slab untuk satu kelas ukuran.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    size: usize,
    order: usize,
    /// Indeks slot pertama yang menjadi objek; slot sebelumnya ditempati header.
    first: usize,
    /// Jumlah slot, termasuk yang ditempati header.
    slots: usize,
}

impl Geometry {
    /// Memilih order slab terkecil yang membuang paling banyak 1/16 ruangnya
    /// (untuk header dan sisa di ujung slab).
    const fn new(size: usize) -> Self {
        let first = size_of::<SlabHeader>().div_ceil(size);
        let mut order = 0;
        loop {
            let bytes = PAGE_BYTES << order;
            let slots = bytes / size;
            let waste = bytes - (slots - first) * size;
            if waste * 16 <= bytes || order == MAX_SLAB_ORDER {
                assert!(slots <= MAX_SLOTS, "slab bitmap too small");
                return Self {
                    size,
                    order,
                    first,
                    slots,
                };
            }
            order += 1;
        }
    }

    const fn bytes(self) -> usize {
        PAGE_BYTES << self.order
    }

    #[cfg(test)]
    const fn objects(self) -> usize {
        self.slots - self.first
    }

    /// Alamat slot ke-`index` di slab `slab`.
    fn slot(self, slab: *mut SlabHeader, index: usize) -> *mut u8 {
        slab.cast::<u8>().wrapping_add(index * self.size)
    }

    /// Indeks objek di slab `slab` yang dimulai tepat di `obj`, jika ada.
    fn index_of(self, slab: *mut SlabHeader, obj: *mut u8) -> Option<usize> {
        let offset = obj.addr().wrapping_sub(slab.addr());
        let index = offset / self.size;
        let valid = offset < self.bytes()
            && offset.is_multiple_of(self.size)
            && index >= self.first
            && index < self.slots;
        valid.then_some(index)
    }
}

/// Header di awal setiap slab.
#[repr(C)]
struct SlabHeader {
    magic: u32,
    class: u8,
    in_use: u16,
    /// Objek bebas pertama, atau null jika slab penuh.
    free: *mut u8,
    /// Tetangga di daftar slab parsial milik cache.
    next: *mut SlabHeader,
    prev: *mut SlabHeader,
    /// Bit ke-i menyala jika slot ke-i berisi objek yang sedang dipakai.
    used: [u64; MAX_SLOTS / 64],
}

const _: () = assert!(size_of::<SlabHeader>() <= 64);

impl SlabHeader {
    fn is_used(&self, index: usize) -> bool {
        self.used[index / 64] & (1 << (index % 64)) != 0
    }

    fn set_used(&mut self, index: usize, used: bool) {
        let bit = 1 << (index % 64);
        if used {
            self.used[index / 64] |= bit;
        } else {
            self.used[index / 64] &= !bit;
        }
    }
}

/// Cache slab untuk satu kelas ukuran.
struct SlabCache {
    class: usize,
    geometry: Geometry,
    /// Daftar slab yang masih punya objek bebas, termasuk yang kosong sama
    /// sekali. Slab penuh tidak dicatat di daftar mana pun.
    partial: *mut SlabHeader,
    /// Slab tanpa objek terpakai yang disimpan untuk dipakai lagi (0 atau 1).
    /// Slab kosong berikutnya langsung dikembalikan ke sumber halaman.
    empty_slabs: usize,
    slabs: usize,
    objects: usize,
}

impl SlabCache {
    const fn new(class: usize) -> Self {
        Self {
            class,
            geometry: Geometry::new(SIZE_CLASSES[class]),
            partial: ptr::null_mut(),
            empty_slabs: 0,
            slabs: 0,
            objects: 0,
        }
    }

    fn alloc(&mut self, source: &mut impl PageSource) -> Option<NonNull<u8>> {
        if self.partial.is_null() {
            let block = source.alloc_pages(self.geometry.order)?;
            // SAFETY: kontrak `PageSource`: blok berukuran `geometry.bytes()`,
            // rata terhadap ukurannya, dan sepenuhnya milik heap.
            unsafe { self.add_slab(block.as_ptr()) };
        }
        // SAFETY: daftar parsial tidak kosong (baru saja diisi jika perlu).
        Some(unsafe { self.take_object() })
    }

    /// Menjadikan `block` slab baru dengan semua objek bebas.
    ///
    /// # Safety
    ///
    /// `block` berukuran `geometry.bytes()`, rata terhadap ukurannya, bisa
    /// ditulis, dan sepenuhnya milik cache ini.
    unsafe fn add_slab(&mut self, block: *mut u8) {
        let g = self.geometry;
        let slab = block.cast::<SlabHeader>();
        if POISON {
            // SAFETY: seluruh blok milik cache ini dan bisa ditulis.
            unsafe { block.write_bytes(POISON_FREE, g.bytes()) };
        }
        for index in g.first..g.slots {
            let next = if index + 1 < g.slots {
                g.slot(slab, index + 1)
            } else {
                ptr::null_mut()
            };
            // SAFETY: slot ada di dalam blok dan rata minimal 16 byte, cukup
            // untuk sebuah pointer.
            unsafe { g.slot(slab, index).cast::<*mut u8>().write(next) };
        }
        // SAFETY: header muat di slot-slot pertama, dan blok rata halaman.
        unsafe {
            slab.write(SlabHeader {
                magic: SLAB_MAGIC,
                class: self.class as u8,
                in_use: 0,
                free: g.slot(slab, g.first),
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
                used: [0; MAX_SLOTS / 64],
            });
        }
        // SAFETY: slab ini baru dan belum ada di daftar.
        unsafe { self.push(slab) };
        self.slabs += 1;
        self.empty_slabs += 1;
    }

    /// Mengambil objek bebas dari slab pertama di daftar parsial.
    ///
    /// # Safety
    ///
    /// Daftar parsial tidak kosong.
    unsafe fn take_object(&mut self) -> NonNull<u8> {
        let g = self.geometry;
        let slab = self.partial;
        let (obj, became_full) = {
            // SAFETY: slab di daftar parsial adalah slab hidup milik cache ini,
            // dan referensi ini satu-satunya akses ke header-nya.
            let header = unsafe { &mut *slab };
            let obj = header.free;
            let index = g
                .index_of(slab, obj)
                .expect("slab free list points outside its slab");
            // SAFETY: `obj` adalah objek bebas di slab ini, yang menyimpan
            // pointer ke objek bebas berikutnya di awalnya.
            let next = unsafe { obj.cast::<*mut u8>().read() };
            let next_is_valid = next.is_null()
                || g.index_of(slab, next)
                    .is_some_and(|next| !header.is_used(next));
            assert!(
                next_is_valid,
                "slab free list corrupted at {obj:p} (use after free?)"
            );
            if POISON {
                // SAFETY: `obj` adalah objek bebas di dalam slab.
                if let Some(byte) = unsafe { first_unpoisoned(obj, g.size) } {
                    panic!(
                        "{}-byte object at {obj:p} was written at byte {byte} after free \
                         (use after free)",
                        g.size
                    );
                }
            }
            header.set_used(index, true);
            header.free = next;
            if header.in_use == 0 {
                self.empty_slabs -= 1;
            }
            header.in_use += 1;
            (obj, next.is_null())
        };
        self.objects += 1;
        if became_full {
            // SAFETY: slab ini ada di daftar parsial.
            unsafe { self.unlink(slab) };
        }
        // SAFETY: `obj` berada di dalam slab, jadi tidak null.
        unsafe { NonNull::new_unchecked(obj) }
    }

    /// Mengembalikan objek ke slab-nya.
    ///
    /// # Safety
    ///
    /// Jika `obj` berada di slab kelas ini, slab itu masih hidup. Untuk pointer
    /// lain, header yang dibaca harus tetap bisa dibaca: pemeriksaan di sini
    /// menangkap kesalahan umum, bukan pointer sembarang.
    unsafe fn free(&mut self, obj: NonNull<u8>, source: &mut impl PageSource) {
        let g = self.geometry;
        let obj = obj.as_ptr();
        let slab = obj
            .map_addr(|addr| addr & !(g.bytes() - 1))
            .cast::<SlabHeader>();
        let (became_partial, became_empty) = {
            // SAFETY: dijamin pemanggil; isi header diperiksa sebelum dipercaya.
            let header = unsafe { &mut *slab };
            assert!(
                header.magic == SLAB_MAGIC && usize::from(header.class) == self.class,
                "invalid free of {obj:p}: not a {}-byte heap object",
                g.size
            );
            let index = g.index_of(slab, obj).unwrap_or_else(|| {
                panic!(
                    "invalid free of {obj:p}: not the start of a {}-byte object",
                    g.size
                )
            });
            assert!(
                header.is_used(index),
                "double free of {}-byte object at {obj:p}",
                g.size
            );
            header.set_used(index, false);
            if POISON {
                // SAFETY: objek ini milik slab dan baru saja dibebaskan.
                unsafe {
                    obj.add(LINK_BYTES)
                        .write_bytes(POISON_FREE, g.size - LINK_BYTES)
                };
            }
            // SAFETY: objek bebas rata minimal 16 byte, cukup untuk pointer.
            unsafe { obj.cast::<*mut u8>().write(header.free) };
            let was_full = header.free.is_null();
            header.free = obj;
            header.in_use -= 1;
            (was_full, header.in_use == 0)
        };
        self.objects -= 1;
        if became_partial {
            // SAFETY: slab penuh tidak ada di daftar mana pun.
            unsafe { self.push(slab) };
        }
        if became_empty {
            if self.empty_slabs == 0 {
                self.empty_slabs = 1;
            } else {
                // SAFETY: slab kosong ada di daftar parsial, dan tidak ada
                // objeknya yang masih dipakai.
                unsafe {
                    self.unlink(slab);
                    // Pointer basi ke slab ini tidak akan lolos pemeriksaan.
                    (*slab).magic = 0;
                    source.free_pages(NonNull::new_unchecked(slab.cast()), g.order);
                }
                self.slabs -= 1;
            }
        }
    }

    /// # Safety
    ///
    /// `slab` adalah slab hidup milik cache ini yang tidak ada di daftar.
    unsafe fn push(&mut self, slab: *mut SlabHeader) {
        // SAFETY: `slab` dan kepala daftar adalah slab hidup milik cache ini.
        unsafe {
            (*slab).prev = ptr::null_mut();
            (*slab).next = self.partial;
            if !self.partial.is_null() {
                (*self.partial).prev = slab;
            }
        }
        self.partial = slab;
    }

    /// # Safety
    ///
    /// `slab` ada di daftar parsial cache ini.
    unsafe fn unlink(&mut self, slab: *mut SlabHeader) {
        // SAFETY: `slab` dan tetangganya adalah slab hidup di daftar ini.
        unsafe {
            let (prev, next) = ((*slab).prev, (*slab).next);
            if prev.is_null() {
                self.partial = next;
            } else {
                (*prev).next = next;
            }
            if !next.is_null() {
                (*next).prev = prev;
            }
            (*slab).prev = ptr::null_mut();
            (*slab).next = ptr::null_mut();
        }
    }

    /// Memeriksa semua invariant cache. Hanya untuk tes.
    #[cfg(test)]
    fn check_invariants(&self) {
        let g = self.geometry;
        let mut prev = ptr::null_mut();
        let mut slab = self.partial;
        let mut empty = 0;
        while !slab.is_null() {
            // SAFETY: slab di daftar parsial masih hidup.
            let header = unsafe { &*slab };
            assert_eq!(header.magic, SLAB_MAGIC);
            assert_eq!(usize::from(header.class), self.class);
            assert_eq!(header.prev, prev, "broken back link");
            let used: u32 = header.used.iter().map(|word| word.count_ones()).sum();
            assert_eq!(used as usize, usize::from(header.in_use));

            let mut free = 0;
            let mut obj = header.free;
            while !obj.is_null() {
                let index = g.index_of(slab, obj).expect("free object outside slab");
                assert!(!header.is_used(index), "free object marked used");
                free += 1;
                assert!(free <= g.objects(), "free list has a cycle");
                // SAFETY: objek bebas menyimpan pointer berikutnya di awalnya.
                obj = unsafe { obj.cast::<*mut u8>().read() };
            }
            assert!(free > 0, "full slab on the partial list");
            assert_eq!(free + usize::from(header.in_use), g.objects());
            if header.in_use == 0 {
                empty += 1;
            }
            prev = slab;
            slab = header.next;
        }
        assert_eq!(empty, self.empty_slabs);
        assert!(self.empty_slabs <= 1);
    }
}

/// Posisi byte pertama di badan objek bebas yang tidak lagi berisi racun.
///
/// # Safety
///
/// `obj` menunjuk objek `size` byte yang bisa dibaca.
unsafe fn first_unpoisoned(obj: *const u8, size: usize) -> Option<usize> {
    // SAFETY: dijamin pemanggil; badan objek dimulai setelah pointer daftar bebas.
    let body = unsafe { slice::from_raw_parts(obj.add(LINK_BYTES), size - LINK_BYTES) };
    body.iter()
        .position(|&byte| byte != POISON_FREE)
        .map(|offset| offset + LINK_BYTES)
}

/// Statistik heap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Alokasi yang masih hidup.
    pub allocations: usize,
    /// Total ukuran blok dari alokasi yang masih hidup.
    pub allocated_bytes: usize,
    /// Byte halaman yang sedang dipegang heap dari sumbernya.
    pub page_bytes: usize,
}

/// Heap: cache slab untuk objek kecil, blok halaman untuk objek besar.
pub struct Heap<P> {
    source: P,
    caches: [SlabCache; CLASS_COUNT],
    large_allocations: usize,
    large_bytes: usize,
}

// SAFETY: pointer di dalam heap hanya menunjuk ke halaman milik heap ini
// sendiri, yang tidak dibagi dengan siapa pun. Memindahkan heap ke CPU lain
// ikut memindahkan seluruh halaman itu.
unsafe impl<P: Send> Send for Heap<P> {}

const EMPTY_CACHES: [SlabCache; CLASS_COUNT] = {
    let mut caches = [const { SlabCache::new(0) }; CLASS_COUNT];
    let mut class = 0;
    while class < CLASS_COUNT {
        caches[class] = SlabCache::new(class);
        class += 1;
    }
    caches
};

impl<P: PageSource> Heap<P> {
    pub const fn new(source: P) -> Self {
        Self {
            source,
            caches: EMPTY_CACHES,
            large_allocations: 0,
            large_bytes: 0,
        }
    }

    /// Mengalokasikan memori untuk `layout`. `None` jika sumber halaman habis
    /// atau `layout` terlalu besar.
    pub fn alloc(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        match Block::for_layout(layout)? {
            Block::Small(class) => self.caches[class].alloc(&mut self.source),
            Block::Large(order) => {
                let block = self.source.alloc_pages(order)?;
                self.large_allocations += 1;
                self.large_bytes += PAGE_BYTES << order;
                Some(block)
            }
        }
    }

    /// Membebaskan memori dari [`Heap::alloc`].
    ///
    /// # Safety
    ///
    /// `ptr` didapat dari `alloc` heap ini dengan `layout` yang memetakan ke
    /// [`Block`] yang sama, belum dibebaskan, dan tidak dipakai lagi. Free
    /// ganda dan pointer yang salah untuk objek kecil dideteksi semampunya,
    /// tetapi tidak dijamin.
    pub unsafe fn dealloc(&mut self, ptr: NonNull<u8>, layout: Layout) {
        match Block::for_layout(layout) {
            // SAFETY: dijamin pemanggil.
            Some(Block::Small(class)) => unsafe { self.caches[class].free(ptr, &mut self.source) },
            Some(Block::Large(order)) => {
                self.large_allocations -= 1;
                self.large_bytes -= PAGE_BYTES << order;
                // SAFETY: dijamin pemanggil; blok ini didapat dari
                // `alloc_pages(order)`.
                unsafe { self.source.free_pages(ptr, order) };
            }
            None => panic!("invalid free of {ptr:p}: {layout:?} is never allocated"),
        }
    }

    pub fn stats(&self) -> Stats {
        let mut stats = Stats {
            allocations: self.large_allocations,
            allocated_bytes: self.large_bytes,
            page_bytes: self.large_bytes,
        };
        for cache in &self.caches {
            stats.allocations += cache.objects;
            stats.allocated_bytes += cache.objects * cache.geometry.size;
            stats.page_bytes += cache.slabs * cache.geometry.bytes();
        }
        stats
    }

    #[cfg(test)]
    fn check_invariants(&self) {
        for cache in &self.caches {
            cache.check_invariants();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::alloc as host;
    use std::collections::HashMap;

    use super::*;
    use crate::test_rng::Rng;

    /// Sumber halaman dari allocator host yang mencatat blok yang beredar.
    #[derive(Default)]
    struct HostPages {
        blocks: HashMap<usize, (NonNull<u8>, usize)>,
        /// Batas jumlah blok yang boleh beredar, untuk menguji kehabisan memori.
        limit: Option<usize>,
    }

    fn block_layout(order: usize) -> Layout {
        let bytes = PAGE_BYTES << order;
        Layout::from_size_align(bytes, bytes).unwrap()
    }

    // SAFETY: setiap blok berasal dari allocator host dengan ukuran dan
    // perataan `PAGE_SIZE << order`, dan hanya dibebaskan lewat `free_pages`
    // atau saat `HostPages` di-drop.
    unsafe impl PageSource for HostPages {
        fn alloc_pages(&mut self, order: usize) -> Option<NonNull<u8>> {
            if self.limit.is_some_and(|limit| self.blocks.len() >= limit) {
                return None;
            }
            // SAFETY: ukuran layout tidak nol.
            let block = NonNull::new(unsafe { host::alloc(block_layout(order)) })?;
            self.blocks.insert(block.addr().get(), (block, order));
            Some(block)
        }

        unsafe fn free_pages(&mut self, block: NonNull<u8>, order: usize) {
            let (_, recorded) = self
                .blocks
                .remove(&block.addr().get())
                .expect("freeing a block that was never allocated");
            assert_eq!(recorded, order, "freeing a block with the wrong order");
            // SAFETY: blok ini didapat dari `host::alloc` dengan layout yang sama.
            unsafe { host::dealloc(block.as_ptr(), block_layout(order)) };
        }
    }

    impl Drop for HostPages {
        fn drop(&mut self) {
            for &(block, order) in self.blocks.values() {
                // SAFETY: blok ini didapat dari `host::alloc` dan belum dibebaskan.
                unsafe { host::dealloc(block.as_ptr(), block_layout(order)) };
            }
        }
    }

    fn heap() -> Heap<HostPages> {
        Heap::new(HostPages::default())
    }

    fn layout(size: usize, align: usize) -> Layout {
        Layout::from_size_align(size, align).unwrap()
    }

    fn fill(ptr: NonNull<u8>, len: usize, tag: u8) {
        // SAFETY: tes hanya mengisi alokasi hidup sepanjang ukurannya.
        unsafe { ptr.write_bytes(tag, len) };
    }

    fn verify(ptr: NonNull<u8>, len: usize, tag: u8) {
        // SAFETY: tes hanya membaca alokasi hidup sepanjang ukurannya.
        let bytes = unsafe { slice::from_raw_parts(ptr.as_ptr(), len) };
        assert!(
            bytes.iter().all(|&byte| byte == tag),
            "allocation at {ptr:p} was overwritten"
        );
    }

    #[test]
    fn slab_geometry_bounds_waste_and_fits_bitmap() {
        for cache in &EMPTY_CACHES {
            let g = cache.geometry;
            assert!(g.slots <= MAX_SLOTS, "{g:?}");
            assert!(g.first * g.size >= size_of::<SlabHeader>(), "{g:?}");
            let waste = g.bytes() - g.objects() * g.size;
            assert!(waste * 16 <= g.bytes(), "{g:?} wastes {waste} bytes");
            assert!(g.objects() >= 15, "{g:?}");
        }
    }

    #[test]
    fn layouts_map_to_the_smallest_fitting_block() {
        use Block::{Large, Small};
        let cases = [
            ((0, 1), Some(Small(0))),
            ((1, 1), Some(Small(0))),
            ((16, 16), Some(Small(0))),
            ((17, 8), Some(Small(1))),
            ((65, 8), Some(Small(3))),
            ((97, 8), Some(Small(4))),
            ((2048, 8), Some(Small(9))),
            // 96 dan 192 hanya rata 32 dan 64 byte.
            ((8, 64), Some(Small(2))),
            ((80, 64), Some(Small(4))),
            ((150, 64), Some(Small(5))),
            ((150, 128), Some(Small(6))),
            ((2049, 8), Some(Large(0))),
            ((4096, 8), Some(Large(0))),
            ((4097, 8), Some(Large(1))),
            ((5 * 4096, 8), Some(Large(3))),
            ((16, 4096), Some(Large(0))),
            ((16, 8192), Some(Large(1))),
            ((4 << 20, 8), Some(Large(10))),
            (((4 << 20) + 1, 8), None),
            ((16, 8 << 20), None),
        ];
        for ((size, align), expected) in cases {
            assert_eq!(
                Block::for_layout(layout(size, align)),
                expected,
                "size {size}, align {align}"
            );
        }
    }

    #[test]
    fn small_objects_are_aligned_disjoint_and_writable() {
        let mut heap = heap();
        let mut live = Vec::new();
        for (class, &size) in SIZE_CLASSES.iter().enumerate() {
            let l = layout(size, object_align(size));
            for i in 0..100 {
                let ptr = heap.alloc(l).unwrap();
                assert!(ptr.addr().get().is_multiple_of(l.align()));
                let tag = (class * 100 + i) as u8;
                fill(ptr, size, tag);
                live.push((ptr, l, tag));
            }
        }
        // Mengisi objek tidak boleh merusak header slab.
        heap.check_invariants();

        let mut ranges: Vec<_> = live
            .iter()
            .map(|(ptr, l, _)| (ptr.addr().get(), ptr.addr().get() + l.size()))
            .collect();
        ranges.sort_unstable();
        assert!(
            ranges.windows(2).all(|w| w[0].1 <= w[1].0),
            "objects overlap"
        );

        for (ptr, l, tag) in live {
            verify(ptr, l.size(), tag);
            // SAFETY: alokasi hidup dengan layout yang sama.
            unsafe { heap.dealloc(ptr, l) };
        }
        heap.check_invariants();
        assert_eq!(heap.stats().allocations, 0);
    }

    #[test]
    fn freed_object_is_reused_first() {
        let mut heap = heap();
        let l = layout(48, 8);
        let a = heap.alloc(l).unwrap();
        let b = heap.alloc(l).unwrap();
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe { heap.dealloc(a, l) };
        assert_eq!(heap.alloc(l), Some(a));
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe {
            heap.dealloc(a, l);
            heap.dealloc(b, l);
        }
    }

    #[test]
    fn empty_slabs_go_back_to_the_page_source() {
        let mut heap = heap();
        let l = layout(16, 16);
        let per_slab = EMPTY_CACHES[0].geometry.objects();
        let objects: Vec<_> = (0..10 * per_slab).map(|_| heap.alloc(l).unwrap()).collect();
        assert_eq!(heap.source.blocks.len(), 10);
        assert_eq!(heap.stats().page_bytes, 10 * PAGE_BYTES);

        for ptr in objects {
            // SAFETY: alokasi hidup dengan layout yang sama.
            unsafe { heap.dealloc(ptr, l) };
        }
        heap.check_invariants();
        assert_eq!(heap.source.blocks.len(), 1, "one empty slab stays cached");
        assert_eq!(
            heap.stats(),
            Stats {
                allocations: 0,
                allocated_bytes: 0,
                page_bytes: PAGE_BYTES,
            }
        );
    }

    #[test]
    fn large_allocations_are_whole_aligned_blocks() {
        let mut heap = heap();
        let big = layout(3 * PAGE_BYTES, 8);
        let aligned = layout(100, 64 * 1024);
        let p = heap.alloc(big).unwrap();
        let q = heap.alloc(aligned).unwrap();
        assert!(q.addr().get().is_multiple_of(64 * 1024));
        fill(p, big.size(), 0xaa);
        assert_eq!(
            heap.stats(),
            Stats {
                allocations: 2,
                allocated_bytes: (4 + 16) * PAGE_BYTES,
                page_bytes: (4 + 16) * PAGE_BYTES,
            }
        );
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe {
            heap.dealloc(p, big);
            heap.dealloc(q, aligned);
        }
        assert!(heap.source.blocks.is_empty());
        assert_eq!(heap.stats(), Stats::default());
    }

    #[test]
    fn running_out_of_pages_fails_cleanly() {
        let mut pages = HostPages::default();
        pages.limit = Some(1);
        let mut heap = Heap::new(pages);
        let small = layout(32, 8);
        let first = heap.alloc(small).unwrap();
        assert_eq!(heap.alloc(layout(8192, 8)), None);
        assert_eq!(heap.alloc(layout(1024, 8)), None);
        // Slab yang sudah ada tetap melayani kelasnya.
        let second = heap.alloc(small).unwrap();
        heap.check_invariants();
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe {
            heap.dealloc(first, small);
            heap.dealloc(second, small);
        }
        assert_eq!(heap.stats().allocations, 0);
    }

    #[test]
    #[should_panic(expected = "double free")]
    fn double_free_panics() {
        let mut heap = heap();
        let l = layout(64, 8);
        let ptr = heap.alloc(l).unwrap();
        let _keep_slab_alive = heap.alloc(l).unwrap();
        // SAFETY: pemanggilan kedua sengaja salah; heap harus menolaknya.
        unsafe {
            heap.dealloc(ptr, l);
            heap.dealloc(ptr, l);
        }
    }

    #[test]
    #[should_panic(expected = "not the start of")]
    fn freeing_an_interior_pointer_panics() {
        let mut heap = heap();
        let l = layout(32, 8);
        let ptr = heap.alloc(l).unwrap();
        // SAFETY: pointer di tengah objek; heap harus menolaknya.
        unsafe { heap.dealloc(ptr.byte_add(16), l) };
    }

    #[test]
    #[should_panic(expected = "not a 64-byte heap object")]
    fn freeing_with_the_wrong_size_panics() {
        let mut heap = heap();
        let ptr = heap.alloc(layout(16, 8)).unwrap();
        // SAFETY: layout berbeda dari saat alokasi; heap harus menolaknya.
        unsafe { heap.dealloc(ptr, layout(64, 8)) };
    }

    #[test]
    #[should_panic(expected = "use after free")]
    fn corrupted_free_list_is_detected() {
        let mut heap = heap();
        let l = layout(128, 8);
        let a = heap.alloc(l).unwrap();
        let b = heap.alloc(l).unwrap();
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe {
            heap.dealloc(b, l);
            heap.dealloc(a, l);
        }
        // Menimpa pointer daftar bebas di objek `a` yang sudah dibebaskan.
        // SAFETY: memorinya masih milik slab yang hidup.
        unsafe { a.cast::<usize>().write(0x1234) };
        heap.alloc(l);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "use after free")]
    fn write_after_free_is_detected() {
        let mut heap = heap();
        let l = layout(64, 8);
        let ptr = heap.alloc(l).unwrap();
        // SAFETY: alokasi hidup dengan layout yang sama.
        unsafe { heap.dealloc(ptr, l) };
        // SAFETY: memorinya masih milik slab yang hidup.
        unsafe { ptr.byte_add(40).write(1) };
        heap.alloc(l);
    }

    #[test]
    fn random_alloc_and_free_keep_contents_intact() {
        let mut heap = heap();
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        let mut live: Vec<(NonNull<u8>, Layout, u8)> = Vec::new();
        for step in 0..20_000u32 {
            if live.is_empty() || rng.below(100) < 55 {
                let size = match rng.below(10) {
                    0..=6 => 1 + rng.below(256),
                    7..=8 => 1 + rng.below(4096),
                    _ => 1 + rng.below(64 * 1024),
                } as usize;
                let align = 1 << rng.below(13);
                let l = layout(size, align);
                let ptr = heap.alloc(l).expect("host memory");
                assert!(ptr.addr().get().is_multiple_of(align));
                let tag = step as u8;
                fill(ptr, size, tag);
                live.push((ptr, l, tag));
            } else {
                let index = rng.below(live.len() as u64) as usize;
                let (ptr, l, tag) = live.swap_remove(index);
                verify(ptr, l.size(), tag);
                // SAFETY: alokasi hidup dengan layout yang sama.
                unsafe { heap.dealloc(ptr, l) };
            }
            if step % 1000 == 0 {
                heap.check_invariants();
            }
        }
        for (ptr, l, tag) in live {
            verify(ptr, l.size(), tag);
            // SAFETY: alokasi hidup dengan layout yang sama.
            unsafe { heap.dealloc(ptr, l) };
        }
        heap.check_invariants();
        assert_eq!(heap.stats().allocations, 0);
        assert!(heap.source.blocks.len() <= CLASS_COUNT);
    }
}

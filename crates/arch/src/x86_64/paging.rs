//! Page table x86_64 (paging 4 level).
//!
//! Alamat virtual 48 bit dipecah menjadi empat indeks 9 bit (PML4, PDPT, PD,
//! PT) ditambah offset 12 bit. Entri di PDPT bisa langsung memetakan halaman
//! 1 GiB, dan entri di PD halaman 2 MiB (bit `HUGE`).
//!
//! [`Mapper`] memanipulasi page table lewat trait [`PhysMemory`], yang
//! menyediakan akses ke memori fisik dan frame baru untuk tabel. Di kernel,
//! akses itu lewat direct map. Di tes host, lewat memori tiruan. Mapper tidak
//! pernah membuang entri TLB sendiri; itu tanggung jawab pemanggil.

use core::fmt;

use mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};

const ENTRY_COUNT: usize = 512;
/// Indeks PML4 separuh bawah (user) dan separuh atas (kernel).
const USER_HALF: core::ops::Range<usize> = 0..256;
const KERNEL_HALF: core::ops::Range<usize> = 256..512;

/// Satu entri page table.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct PageTableEntry(u64);

impl PageTableEntry {
    pub const PRESENT: u64 = 1 << 0;
    pub const WRITABLE: u64 = 1 << 1;
    pub const USER: u64 = 1 << 2;
    pub const WRITE_THROUGH: u64 = 1 << 3;
    pub const NO_CACHE: u64 = 1 << 4;
    pub const ACCESSED: u64 = 1 << 5;
    pub const DIRTY: u64 = 1 << 6;
    /// Di PDPT/PD: entri ini memetakan halaman 1 GiB/2 MiB, bukan menunjuk tabel.
    pub const HUGE: u64 = 1 << 7;
    pub const GLOBAL: u64 = 1 << 8;
    pub const NO_EXECUTE: u64 = 1 << 63;
    const ADDRESS_MASK: u64 = 0x000f_ffff_ffff_f000;

    pub const fn new(addr: PhysAddr, bits: u64) -> Self {
        Self((addr.as_u64() & Self::ADDRESS_MASK) | bits)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn is_present(self) -> bool {
        self.0 & Self::PRESENT != 0
    }

    pub const fn is_huge(self) -> bool {
        self.0 & Self::HUGE != 0
    }

    pub const fn address(self) -> PhysAddr {
        PhysAddr::new(self.0 & Self::ADDRESS_MASK)
    }

    /// Izin pemetaan dalam bentuk bebas arsitektur.
    pub const fn flags(self) -> PageFlags {
        let mut flags = PageFlags::READ_ONLY;
        if self.0 & Self::WRITABLE != 0 {
            flags = flags.union(PageFlags::WRITE);
        }
        if self.0 & Self::NO_EXECUTE == 0 {
            flags = flags.union(PageFlags::EXECUTE);
        }
        if self.0 & Self::USER != 0 {
            flags = flags.union(PageFlags::USER);
        }
        if self.0 & Self::GLOBAL != 0 {
            flags = flags.union(PageFlags::GLOBAL);
        }
        if self.0 & Self::NO_CACHE != 0 {
            flags = flags.union(PageFlags::UNCACHED);
        } else if self.0 & Self::WRITE_THROUGH != 0 {
            // Dengan tata letak PAT Krypton, PWT tanpa PCD berarti WC.
            flags = flags.union(PageFlags::WRITE_COMBINING);
        }
        flags
    }
}

impl fmt::Debug for PageTableEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PageTableEntry({:#x})", self.0)
    }
}

/// Satu page table: 512 entri, tepat satu frame.
#[repr(C, align(4096))]
pub struct PageTable([PageTableEntry; ENTRY_COUNT]);

impl PageTable {
    pub const fn new() -> Self {
        Self([PageTableEntry(0); ENTRY_COUNT])
    }
}

impl Default for PageTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Ukuran halaman yang didukung.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PageSize {
    Size4K,
    Size2M,
    Size1G,
}

impl PageSize {
    pub const fn bytes(self) -> u64 {
        match self {
            Self::Size4K => PAGE_SIZE,
            Self::Size2M => 2 * 1024 * 1024,
            Self::Size1G => 1024 * 1024 * 1024,
        }
    }

    /// Level tabel tempat entri halaman ini berada (1 = PT, 4 = PML4).
    const fn level(self) -> usize {
        match self {
            Self::Size4K => 1,
            Self::Size2M => 2,
            Self::Size1G => 3,
        }
    }

    const fn at_level(level: usize) -> Self {
        match level {
            1 => Self::Size4K,
            2 => Self::Size2M,
            _ => Self::Size1G,
        }
    }
}

/// Kemampuan paging CPU yang memengaruhi isi page table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagingFeatures {
    /// Bit NX bisa dipakai (EFER.NXE aktif). Tanpa ini bit 63 dicadangkan dan
    /// memakainya memicu page fault.
    pub no_execute: bool,
    /// CPU mendukung halaman 1 GiB.
    pub huge_1g: bool,
    /// PAT sudah diprogram dengan tata letak Krypton ([`init_pat`]), sehingga
    /// bit PWT tanpa PCD berarti write-combining. Tanpa itu,
    /// [`PageFlags::WRITE_COMBINING`] dipetakan tanpa cache.
    pub write_combining: bool,
}

/// Akses ke memori fisik untuk [`Mapper`].
pub trait PhysMemory {
    /// Pointer yang bisa dipakai untuk membaca dan menulis page table di `addr`.
    fn table_ptr(&self, addr: PhysAddr) -> *mut PageTable;

    /// Mengalokasikan frame berisi nol untuk page table baru.
    fn alloc_table(&mut self) -> Option<PhysAddr>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapError {
    /// Alamat virtual bukan alamat kanonik 48 bit.
    NonCanonical,
    /// Alamat virtual atau fisik tidak rata terhadap ukuran halaman.
    Misaligned,
    /// Sebagian rentang sudah dipetakan.
    AlreadyMapped,
    /// Tidak ada frame untuk page table baru.
    OutOfMemory,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnmapError {
    NonCanonical,
    NotMapped,
    /// Alamat berada di tengah halaman besar. Memecah halaman besar belum didukung.
    InsideHugePage,
}

/// Apa yang dilepas [`Mapper::clear_user_half`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freed {
    /// Frame halaman yang dipetakan.
    Page(PageSize),
    /// Frame page table yang kini kosong.
    Table,
}

/// Hasil penerjemahan alamat virtual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    /// Alamat fisik, termasuk offset di dalam halaman.
    pub phys: PhysAddr,
    pub size: PageSize,
    pub flags: PageFlags,
}

/// Memanipulasi satu hierarki page table.
pub struct Mapper<M> {
    root: PhysAddr,
    memory: M,
    features: PagingFeatures,
}

impl<M: PhysMemory> Mapper<M> {
    /// # Safety
    ///
    /// `root` harus PML4 yang valid dan bisa diakses lewat `memory`, dan
    /// selama `Mapper` ini ada, tidak ada pihak lain yang mengubah hierarki
    /// tabel di bawahnya.
    pub unsafe fn new(root: PhysAddr, memory: M, features: PagingFeatures) -> Self {
        Self {
            root,
            memory,
            features,
        }
    }

    /// Alamat fisik PML4.
    pub fn root(&self) -> PhysAddr {
        self.root
    }

    /// Memetakan satu halaman `size` di `virt` ke `phys`.
    pub fn map(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        size: PageSize,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        if !is_canonical(virt) {
            return Err(MapError::NonCanonical);
        }
        if !virt.is_aligned(size.bytes()) || !phys.is_aligned(size.bytes()) {
            return Err(MapError::Misaligned);
        }

        let user = flags.contains(PageFlags::USER);
        let mut table = self.root;
        for level in (size.level() + 1..=4).rev() {
            let slot = self.entry(table, level, virt);
            // SAFETY: `slot` menunjuk entri di tabel yang valid (invariant
            // `Mapper`), dan kita punya akses eksklusif.
            let entry = unsafe { slot.read() };
            table = if !entry.is_present() {
                let new = self.memory.alloc_table().ok_or(MapError::OutOfMemory)?;
                let mut bits = PageTableEntry::PRESENT | PageTableEntry::WRITABLE;
                if user {
                    bits |= PageTableEntry::USER;
                }
                // SAFETY: sama seperti di atas.
                unsafe { slot.write(PageTableEntry::new(new, bits)) };
                new
            } else if entry.is_huge() {
                return Err(MapError::AlreadyMapped);
            } else {
                if user && entry.bits() & PageTableEntry::USER == 0 {
                    // Entri perantara harus mengizinkan akses user supaya
                    // izin di entri daun yang menentukan.
                    // SAFETY: sama seperti di atas.
                    unsafe { slot.write(PageTableEntry(entry.bits() | PageTableEntry::USER)) };
                }
                entry.address()
            };
        }

        let slot = self.entry(table, size.level(), virt);
        // SAFETY: sama seperti di atas.
        if unsafe { slot.read() }.is_present() {
            return Err(MapError::AlreadyMapped);
        }
        // SAFETY: sama seperti di atas.
        unsafe { slot.write(PageTableEntry::new(phys, self.leaf_bits(flags, size))) };
        Ok(())
    }

    /// Memetakan rentang `[virt, virt + len)` ke `[phys, phys + len)`, memakai
    /// halaman sebesar mungkin yang rata dan muat sepenuhnya di rentang itu.
    ///
    /// Jika gagal di tengah jalan, bagian yang sudah dipetakan tetap terpetakan.
    pub fn map_range(
        &mut self,
        virt: VirtAddr,
        phys: PhysAddr,
        len: u64,
        flags: PageFlags,
    ) -> Result<(), MapError> {
        if !virt.is_aligned(PAGE_SIZE)
            || !phys.is_aligned(PAGE_SIZE)
            || !len.is_multiple_of(PAGE_SIZE)
        {
            return Err(MapError::Misaligned);
        }
        let mut offset = 0;
        while offset < len {
            let (v, p, remaining) = (virt + offset, phys + offset, len - offset);
            let size = [PageSize::Size1G, PageSize::Size2M, PageSize::Size4K]
                .into_iter()
                .filter(|&s| s != PageSize::Size1G || self.features.huge_1g)
                .find(|s| {
                    v.is_aligned(s.bytes()) && p.is_aligned(s.bytes()) && remaining >= s.bytes()
                })
                .unwrap_or(PageSize::Size4K);
            self.map(v, p, size, flags)?;
            offset += size.bytes();
        }
        Ok(())
    }

    /// Menghapus pemetaan halaman yang dimulai di `virt`, lalu mengembalikan
    /// pemetaan lamanya.
    ///
    /// Entri TLB untuk `virt` harus dibuang oleh pemanggil, dan page table
    /// yang menjadi kosong tidak dibebaskan.
    pub fn unmap(&mut self, virt: VirtAddr) -> Result<Translation, UnmapError> {
        if !is_canonical(virt) {
            return Err(UnmapError::NonCanonical);
        }
        let (slot, level) = self.find_leaf(virt).ok_or(UnmapError::NotMapped)?;
        let size = PageSize::at_level(level);
        if !virt.is_aligned(size.bytes()) {
            return Err(UnmapError::InsideHugePage);
        }
        // SAFETY: `slot` adalah entri daun di tabel yang valid.
        let entry = unsafe { slot.read() };
        // SAFETY: sama seperti di atas.
        unsafe { slot.write(PageTableEntry(0)) };
        Ok(Translation {
            phys: leaf_address(entry, size),
            size,
            flags: entry.flags(),
        })
    }

    /// Mengganti izin halaman 4 KiB di `virt`, tanpa mengubah frame-nya.
    /// TLB tidak dibersihkan; pemanggil yang melakukannya jika hierarki ini
    /// sedang aktif.
    pub fn update_flags(&mut self, virt: VirtAddr, flags: PageFlags) -> Result<(), UnmapError> {
        if !is_canonical(virt) {
            return Err(UnmapError::NonCanonical);
        }
        let (slot, level) = self.find_leaf(virt).ok_or(UnmapError::NotMapped)?;
        if level != 1 {
            return Err(UnmapError::InsideHugePage);
        }
        // SAFETY: `slot` adalah entri daun di tabel yang valid.
        let entry = unsafe { slot.read() };
        let bits = self.leaf_bits(flags, PageSize::Size4K);
        // SAFETY: sama seperti di atas.
        unsafe { slot.write(PageTableEntry::new(entry.address(), bits)) };
        Ok(())
    }

    /// Menerjemahkan alamat virtual ke alamat fisik.
    pub fn translate(&self, virt: VirtAddr) -> Option<Translation> {
        if !is_canonical(virt) {
            return None;
        }
        let (slot, level) = self.find_leaf(virt)?;
        let size = PageSize::at_level(level);
        // SAFETY: `slot` adalah entri daun di tabel yang valid.
        let entry = unsafe { slot.read() };
        Some(Translation {
            phys: leaf_address(entry, size) + virt.offset_in(size.bytes()),
            size,
            flags: entry.flags(),
        })
    }

    /// Mencari entri daun yang memetakan `virt`, beserta level-nya.
    fn find_leaf(&self, virt: VirtAddr) -> Option<(*mut PageTableEntry, usize)> {
        let mut table = self.root;
        for level in (1..=4).rev() {
            let slot = self.entry(table, level, virt);
            // SAFETY: `slot` menunjuk entri di tabel yang valid.
            let entry = unsafe { slot.read() };
            if !entry.is_present() {
                return None;
            }
            if level == 1 || (level <= 3 && entry.is_huge()) {
                return Some((slot, level));
            }
            table = entry.address();
        }
        None
    }

    /// Pointer ke entri untuk `virt` di `table` (tabel level `level`).
    fn entry(&self, table: PhysAddr, level: usize, virt: VirtAddr) -> *mut PageTableEntry {
        let index = (virt.as_u64() >> (12 + 9 * (level - 1))) as usize % ENTRY_COUNT;
        self.slot(table, index)
    }

    /// Pointer ke entri ke-`index` di `table`.
    fn slot(&self, table: PhysAddr, index: usize) -> *mut PageTableEntry {
        assert!(index < ENTRY_COUNT);
        // `addr_of_mut!` tidak membuat referensi, jadi tidak ada aliasing
        // `&mut` yang tumpang tindih walaupun dua entri tabel sama diakses.
        let table = self.memory.table_ptr(table);
        // SAFETY: `index` < 512, jadi pointer tetap di dalam tabel.
        unsafe { (&raw mut (*table).0).cast::<PageTableEntry>().add(index) }
    }

    /// Memastikan setiap entri PML4 separuh atas (kernel) menunjuk tabel.
    /// Address space proses menyalin entri-entri ini, jadi pemetaan kernel
    /// yang dibuat kemudian otomatis terlihat di semua proses. Mengembalikan
    /// jumlah tabel yang dialokasikan.
    pub fn preallocate_kernel_half(&mut self) -> Result<usize, MapError> {
        let mut allocated = 0;
        for index in KERNEL_HALF {
            let slot = self.slot(self.root, index);
            // SAFETY: entri di PML4 yang valid, dengan akses eksklusif.
            if unsafe { slot.read() }.is_present() {
                continue;
            }
            let table = self.memory.alloc_table().ok_or(MapError::OutOfMemory)?;
            let bits = PageTableEntry::PRESENT | PageTableEntry::WRITABLE;
            // SAFETY: sama seperti di atas.
            unsafe { slot.write(PageTableEntry::new(table, bits)) };
            allocated += 1;
        }
        Ok(allocated)
    }

    /// Menyalin entri PML4 separuh atas dari hierarki `source`, sehingga
    /// hierarki ini berbagi semua tabel kernel dengannya.
    pub fn share_kernel_half(&mut self, source: PhysAddr) {
        for index in KERNEL_HALF {
            // SAFETY: kedua PML4 valid; entri dibaca dari `source` dan ditulis
            // ke PML4 milik mapper ini.
            unsafe {
                let entry = self.slot(source, index).read();
                self.slot(self.root, index).write(entry);
            }
        }
    }

    /// Membongkar semua pemetaan di separuh bawah (user). `free` dipanggil
    /// untuk setiap halaman yang dipetakan dan setiap page table yang kini
    /// kosong (setelah isinya). Tabel separuh atas tidak disentuh.
    ///
    /// Hierarki ini tidak boleh sedang aktif di CPU mana pun, karena TLB-nya
    /// tidak dibersihkan.
    pub fn clear_user_half(&mut self, mut free: impl FnMut(PhysAddr, Freed)) {
        for index in USER_HALF {
            let slot = self.slot(self.root, index);
            // SAFETY: entri di PML4 yang valid, dengan akses eksklusif.
            let entry = unsafe { slot.read() };
            if entry.is_present() {
                self.clear_table(entry.address(), 3, &mut free);
                free(entry.address(), Freed::Table);
                // SAFETY: sama seperti di atas.
                unsafe { slot.write(PageTableEntry(0)) };
            }
        }
    }

    /// Memanggil `f` untuk setiap halaman yang dipetakan di separuh bawah
    /// (user), berurutan menurut alamat.
    pub fn for_each_user_page(&self, mut f: impl FnMut(VirtAddr, Translation)) {
        for index in USER_HALF {
            // SAFETY: entri di PML4 yang valid.
            let entry = unsafe { self.slot(self.root, index).read() };
            if entry.is_present() {
                self.visit_table(entry.address(), 3, (index as u64) << 39, &mut f);
            }
        }
    }

    fn visit_table(
        &self,
        table: PhysAddr,
        level: usize,
        base: u64,
        f: &mut impl FnMut(VirtAddr, Translation),
    ) {
        let span = 1u64 << (12 + 9 * (level - 1));
        for index in 0..ENTRY_COUNT {
            // SAFETY: `table` adalah tabel valid di hierarki ini.
            let entry = unsafe { self.slot(table, index).read() };
            if !entry.is_present() {
                continue;
            }
            let virt = base + index as u64 * span;
            if level == 1 || entry.is_huge() {
                let size = PageSize::at_level(level);
                f(
                    VirtAddr::new(virt),
                    Translation {
                        phys: leaf_address(entry, size),
                        size,
                        flags: entry.flags(),
                    },
                );
            } else {
                self.visit_table(entry.address(), level - 1, virt, f);
            }
        }
    }

    fn clear_table(
        &mut self,
        table: PhysAddr,
        level: usize,
        free: &mut impl FnMut(PhysAddr, Freed),
    ) {
        for index in 0..ENTRY_COUNT {
            // SAFETY: `table` adalah tabel valid di hierarki ini.
            let entry = unsafe { self.slot(table, index).read() };
            if !entry.is_present() {
                continue;
            }
            if level == 1 || entry.is_huge() {
                let size = PageSize::at_level(level);
                free(leaf_address(entry, size), Freed::Page(size));
            } else {
                self.clear_table(entry.address(), level - 1, free);
                free(entry.address(), Freed::Table);
            }
        }
    }

    fn leaf_bits(&self, flags: PageFlags, size: PageSize) -> u64 {
        let mut bits = PageTableEntry::PRESENT;
        if size != PageSize::Size4K {
            bits |= PageTableEntry::HUGE;
        }
        if flags.contains(PageFlags::WRITE) {
            bits |= PageTableEntry::WRITABLE;
        }
        if flags.contains(PageFlags::USER) {
            bits |= PageTableEntry::USER;
        }
        if flags.contains(PageFlags::GLOBAL) {
            bits |= PageTableEntry::GLOBAL;
        }
        let uncached = PageTableEntry::NO_CACHE | PageTableEntry::WRITE_THROUGH;
        if flags.contains(PageFlags::UNCACHED) {
            bits |= uncached;
        } else if flags.contains(PageFlags::WRITE_COMBINING) {
            // Entri PAT 1 (PWT tanpa PCD dan tanpa bit PAT) adalah WC.
            bits |= if self.features.write_combining {
                PageTableEntry::WRITE_THROUGH
            } else {
                uncached
            };
        }
        if !flags.contains(PageFlags::EXECUTE) && self.features.no_execute {
            bits |= PageTableEntry::NO_EXECUTE;
        }
        bits
    }
}

/// Alamat fisik halaman dari entri daun. Untuk halaman besar, bit 12 adalah
/// bit PAT, bukan bagian alamat.
fn leaf_address(entry: PageTableEntry, size: PageSize) -> PhysAddr {
    entry.address().align_down(size.bytes())
}

/// Alamat kanonik 48 bit: bit 63..47 semuanya sama.
pub fn is_canonical(virt: VirtAddr) -> bool {
    let value = virt.as_u64();
    (((value << 16) as i64) >> 16) as u64 == value
}

#[cfg(target_os = "none")]
mod hardware {
    use core::arch::asm;

    use mm::{PhysAddr, VirtAddr};

    use super::{PageTableEntry, PagingFeatures};
    use crate::x86_64::registers;

    const CR4_GLOBAL_PAGES: u64 = 1 << 7;
    const EFER_NO_EXECUTE: u64 = 1 << 11;
    const CPUID_EXT_FEATURES: u32 = 0x8000_0001;
    const CPUID_EDX_1G_PAGES: u32 = 1 << 26;

    impl PagingFeatures {
        /// Membaca kemampuan paging CPU yang sedang berjalan.
        pub fn detect() -> Self {
            let max_extended = core::arch::x86_64::__cpuid(0x8000_0000).eax;
            let huge_1g = max_extended >= CPUID_EXT_FEATURES
                && core::arch::x86_64::__cpuid(CPUID_EXT_FEATURES).edx & CPUID_EDX_1G_PAGES != 0;
            Self {
                no_execute: registers::efer() & EFER_NO_EXECUTE != 0,
                huge_1g,
                // Baru benar setelah `init_pat` berhasil.
                write_combining: false,
            }
        }
    }

    const MSR_PAT: u32 = 0x277;
    /// Tata letak PAT Krypton, sama dengan Linux: entri 0-7 berisi WB, WC,
    /// UC-, UC, WB, WP, UC-, WT. Entri yang tidak memakai bit PAT (0-3) tetap
    /// sama dengan nilai bawaan setelah reset, kecuali entri 1 (WT menjadi WC).
    pub const PAT_LAYOUT: u64 = 0x0407_0506_0007_0106;
    const CR0_NOT_WRITE_THROUGH: u64 = 1 << 29;
    const CR0_CACHE_DISABLE: u64 = 1 << 30;

    /// Memprogram PAT dengan [`PAT_LAYOUT`]. Mengembalikan `false` jika CPU
    /// tidak punya PAT.
    ///
    /// Mengikuti urutan di Intel SDM vol. 3A §11.12.4: cache dimatikan dan
    /// dikosongkan, TLB dibuang, PAT ditulis, lalu cache dan TLB dikosongkan
    /// lagi sebelum cache dinyalakan.
    ///
    /// # Safety
    ///
    /// Dipanggil dengan interrupt mati, sebelum ada pemetaan yang memakai
    /// entri PAT 1. Setiap CPU harus memanggilnya sebelum memakai page table
    /// kernel.
    pub unsafe fn init_pat() -> bool {
        if !crate::x86_64::cpuid::has_pat() {
            return false;
        }
        let cr0: u64;
        // SAFETY: urutan SDM di atas. Mematikan cache sementara hanya
        // memperlambat CPU; isi memori tetap konsisten karena `wbinvd`.
        unsafe {
            asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
            let disabled = (cr0 | CR0_CACHE_DISABLE) & !CR0_NOT_WRITE_THROUGH;
            asm!("mov cr0, {}", "wbinvd", in(reg) disabled, options(nostack, preserves_flags));
            flush_all();
            registers::write_msr(MSR_PAT, PAT_LAYOUT);
            asm!("wbinvd", options(nostack, preserves_flags));
            flush_all();
            asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));
        }
        true
    }

    /// Membuang seluruh TLB CPU ini, termasuk entri global.
    fn flush_all() {
        let cr4 = registers::cr4();
        // SAFETY: mematikan lalu menyalakan kembali PGE (atau memuat ulang
        // CR3 yang sama) hanya membuang TLB.
        unsafe {
            if cr4 & CR4_GLOBAL_PAGES != 0 {
                asm!("mov cr4, {}", "mov cr4, {}", in(reg) cr4 & !CR4_GLOBAL_PAGES, in(reg) cr4,
                     options(nostack, preserves_flags));
            } else {
                asm!("mov cr3, {}", in(reg) registers::cr3(), options(nostack, preserves_flags));
            }
        }
    }

    /// PML4 yang sedang aktif.
    pub fn active_root() -> PhysAddr {
        PhysAddr::new(registers::cr3() & PageTableEntry::ADDRESS_MASK)
    }

    /// Mengaktifkan hierarki page table di `root`.
    ///
    /// # Safety
    ///
    /// `root` harus memetakan semua yang sedang dipakai CPU: kode yang
    /// berjalan, stack, dan data yang akan diakses sesudahnya.
    pub unsafe fn activate(root: PhysAddr) {
        // SAFETY: dijamin oleh pemanggil.
        unsafe { asm!("mov cr3, {}", in(reg) root.as_u64(), options(nostack, preserves_flags)) };
    }

    /// Mengaktifkan dukungan halaman global (CR4.PGE). Limine mematikannya.
    pub fn enable_global_pages() {
        let cr4 = registers::cr4() | CR4_GLOBAL_PAGES;
        // SAFETY: hanya bit PGE yang berubah. Menyalakannya juga membuang
        // seluruh TLB, yang aman.
        unsafe { asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags)) };
    }

    /// Membuang entri TLB untuk halaman yang berisi `virt` di CPU ini.
    pub fn flush(virt: VirtAddr) {
        // SAFETY: `invlpg` hanya membuang cache terjemahan.
        unsafe { asm!("invlpg [{}]", in(reg) virt.as_u64(), options(nostack, preserves_flags)) };
    }
}

#[cfg(target_os = "none")]
pub use hardware::{PAT_LAYOUT, activate, active_root, enable_global_pages, flush, init_pat};

#[cfg(test)]
mod tests {
    extern crate std;

    use std::boxed::Box;
    use std::vec::Vec;

    use super::*;

    const FEATURES: PagingFeatures = PagingFeatures {
        no_execute: true,
        huge_1g: true,
        write_combining: true,
    };

    /// Memori fisik tiruan: frame ke-n berada di alamat fisik (n + 1) * 4096.
    struct FakeMemory {
        tables: Vec<*mut PageTable>,
        limit: usize,
    }

    impl FakeMemory {
        fn new(limit: usize) -> Self {
            Self {
                tables: Vec::new(),
                limit,
            }
        }
    }

    impl Drop for FakeMemory {
        fn drop(&mut self) {
            for &table in &self.tables {
                // SAFETY: setiap pointer berasal dari `Box::into_raw` di
                // `alloc_table` dan hanya dibebaskan sekali di sini.
                drop(unsafe { Box::from_raw(table) });
            }
        }
    }

    impl PhysMemory for FakeMemory {
        fn table_ptr(&self, addr: PhysAddr) -> *mut PageTable {
            self.tables[(addr.as_u64() / PAGE_SIZE - 1) as usize]
        }

        fn alloc_table(&mut self) -> Option<PhysAddr> {
            if self.tables.len() == self.limit {
                return None;
            }
            self.tables.push(Box::into_raw(Box::new(PageTable::new())));
            Some(PhysAddr::new(self.tables.len() as u64 * PAGE_SIZE))
        }
    }

    fn mapper_with_limit(limit: usize) -> Mapper<FakeMemory> {
        let mut memory = FakeMemory::new(limit);
        let root = memory.alloc_table().unwrap();
        // SAFETY: `root` baru dialokasikan dari `memory` dan berisi nol.
        unsafe { Mapper::new(root, memory, FEATURES) }
    }

    fn mapper() -> Mapper<FakeMemory> {
        mapper_with_limit(usize::MAX)
    }

    const KERNEL: u64 = 0xffff_ffff_8000_0000;

    #[test]
    fn map_and_translate_4k() {
        let mut m = mapper();
        let flags = PageFlags::WRITE | PageFlags::GLOBAL;
        m.map(
            VirtAddr::new(KERNEL),
            PhysAddr::new(0x20_0000),
            PageSize::Size4K,
            flags,
        )
        .unwrap();

        let t = m.translate(VirtAddr::new(KERNEL + 0x123)).unwrap();
        assert_eq!(t.phys, PhysAddr::new(0x20_0123));
        assert_eq!(t.size, PageSize::Size4K);
        assert_eq!(t.flags, flags);
        assert_eq!(m.translate(VirtAddr::new(KERNEL + PAGE_SIZE)), None);
        // PML4, PDPT, PD, dan PT.
        assert_eq!(m.memory.tables.len(), 4);
    }

    #[test]
    fn map_and_translate_huge_pages() {
        let mut m = mapper();
        let two_mib = PageSize::Size2M.bytes();
        let one_gib = PageSize::Size1G.bytes();
        m.map(
            VirtAddr::new(KERNEL),
            PhysAddr::new(4 * two_mib),
            PageSize::Size2M,
            PageFlags::EXECUTE,
        )
        .unwrap();
        m.map(
            VirtAddr::new(0xffff_8000_0000_0000),
            PhysAddr::new(one_gib),
            PageSize::Size1G,
            PageFlags::WRITE,
        )
        .unwrap();

        let t = m.translate(VirtAddr::new(KERNEL + 0x1_2345)).unwrap();
        assert_eq!(
            (t.phys, t.size, t.flags),
            (
                PhysAddr::new(4 * two_mib + 0x1_2345),
                PageSize::Size2M,
                PageFlags::EXECUTE
            )
        );

        let t = m.translate(VirtAddr::new(0xffff_8000_3000_0000)).unwrap();
        assert_eq!(
            (t.phys, t.size),
            (PhysAddr::new(one_gib + 0x3000_0000), PageSize::Size1G)
        );
    }

    #[test]
    fn overlapping_mappings_are_rejected() {
        let mut m = mapper();
        let v = VirtAddr::new(KERNEL);
        m.map(
            v,
            PhysAddr::new(0x1000),
            PageSize::Size4K,
            PageFlags::READ_ONLY,
        )
        .unwrap();
        assert_eq!(
            m.map(
                v,
                PhysAddr::new(0x2000),
                PageSize::Size4K,
                PageFlags::READ_ONLY
            ),
            Err(MapError::AlreadyMapped)
        );
        // Halaman 2 MiB di atas tabel yang sudah berisi halaman 4 KiB.
        assert_eq!(
            m.map(v, PhysAddr::new(0), PageSize::Size2M, PageFlags::READ_ONLY),
            Err(MapError::AlreadyMapped)
        );

        let big = VirtAddr::new(KERNEL + PageSize::Size1G.bytes());
        m.map(
            big,
            PhysAddr::new(0),
            PageSize::Size2M,
            PageFlags::READ_ONLY,
        )
        .unwrap();
        // Halaman 4 KiB di dalam halaman 2 MiB yang sudah ada.
        assert_eq!(
            m.map(
                big + 0x5000,
                PhysAddr::new(0),
                PageSize::Size4K,
                PageFlags::READ_ONLY
            ),
            Err(MapError::AlreadyMapped)
        );
    }

    #[test]
    fn invalid_addresses_are_rejected() {
        let mut m = mapper();
        let flags = PageFlags::READ_ONLY;
        assert_eq!(
            m.map(
                VirtAddr::new(0x0000_8000_0000_0000),
                PhysAddr::new(0),
                PageSize::Size4K,
                flags
            ),
            Err(MapError::NonCanonical)
        );
        assert_eq!(
            m.map(
                VirtAddr::new(KERNEL + 1),
                PhysAddr::new(0),
                PageSize::Size4K,
                flags
            ),
            Err(MapError::Misaligned)
        );
        assert_eq!(
            m.map(
                VirtAddr::new(KERNEL),
                PhysAddr::new(0x1000),
                PageSize::Size2M,
                flags
            ),
            Err(MapError::Misaligned)
        );
        assert_eq!(m.translate(VirtAddr::new(0x0000_8000_0000_0000)), None);
    }

    #[test]
    fn running_out_of_table_frames_is_reported() {
        // Hanya root dan satu tabel tambahan.
        let mut m = mapper_with_limit(2);
        let result = m.map(
            VirtAddr::new(KERNEL),
            PhysAddr::new(0),
            PageSize::Size4K,
            PageFlags::READ_ONLY,
        );
        assert_eq!(result, Err(MapError::OutOfMemory));
    }

    #[test]
    fn unmap_removes_mapping() {
        let mut m = mapper();
        let v = VirtAddr::new(KERNEL + 0x7000);
        m.map(v, PhysAddr::new(0x9000), PageSize::Size4K, PageFlags::WRITE)
            .unwrap();
        let old = m.unmap(v).unwrap();
        assert_eq!(
            (old.phys, old.size, old.flags),
            (PhysAddr::new(0x9000), PageSize::Size4K, PageFlags::WRITE)
        );
        assert_eq!(m.translate(v), None);
        assert_eq!(m.unmap(v), Err(UnmapError::NotMapped));

        // Page table yang kosong tidak dibebaskan, jadi halaman besar dipetakan
        // di slot PD lain.
        let huge = VirtAddr::new(KERNEL + 2 * PageSize::Size2M.bytes());
        m.map(
            huge,
            PhysAddr::new(0),
            PageSize::Size2M,
            PageFlags::READ_ONLY,
        )
        .unwrap();
        assert_eq!(m.unmap(huge + 0x1000), Err(UnmapError::InsideHugePage));
        assert_eq!(m.unmap(huge).unwrap().size, PageSize::Size2M);
    }

    #[test]
    fn map_range_uses_largest_fitting_pages() {
        let mut m = mapper();
        let two_mib = PageSize::Size2M.bytes();
        // Mulai 4 KiB sebelum batas 2 MiB, berakhir 8 KiB setelah batas berikutnya.
        let start = 2 * two_mib - PAGE_SIZE;
        let len = PAGE_SIZE + two_mib + 2 * PAGE_SIZE;
        let base = 0xffff_8000_0000_0000;
        m.map_range(
            VirtAddr::new(base + start),
            PhysAddr::new(start),
            len,
            PageFlags::WRITE,
        )
        .unwrap();

        let size_at = |offset: u64| m.translate(VirtAddr::new(base + offset)).map(|t| t.size);
        assert_eq!(size_at(start), Some(PageSize::Size4K));
        assert_eq!(size_at(2 * two_mib), Some(PageSize::Size2M));
        assert_eq!(size_at(3 * two_mib), Some(PageSize::Size4K));
        assert_eq!(size_at(3 * two_mib + PAGE_SIZE), Some(PageSize::Size4K));
        assert_eq!(size_at(3 * two_mib + 2 * PAGE_SIZE), None);
        assert_eq!(size_at(start - PAGE_SIZE), None);
    }

    #[test]
    fn map_range_respects_missing_1g_support() {
        let mut memory = FakeMemory::new(usize::MAX);
        let root = memory.alloc_table().unwrap();
        let features = PagingFeatures {
            huge_1g: false,
            ..FEATURES
        };
        // SAFETY: `root` baru dialokasikan dari `memory` dan berisi nol.
        let mut m = unsafe { Mapper::new(root, memory, features) };
        let one_gib = PageSize::Size1G.bytes();
        m.map_range(
            VirtAddr::new(0xffff_8000_0000_0000),
            PhysAddr::new(0),
            one_gib,
            PageFlags::WRITE,
        )
        .unwrap();
        assert_eq!(
            m.translate(VirtAddr::new(0xffff_8000_0000_0000))
                .unwrap()
                .size,
            PageSize::Size2M
        );
    }

    #[test]
    fn leaf_bits_follow_flags_and_features() {
        let m = mapper();
        let bits = m.leaf_bits(PageFlags::READ_ONLY, PageSize::Size4K);
        assert_eq!(bits, PageTableEntry::PRESENT | PageTableEntry::NO_EXECUTE);
        let bits = m.leaf_bits(PageFlags::EXECUTE | PageFlags::GLOBAL, PageSize::Size2M);
        assert_eq!(
            bits,
            PageTableEntry::PRESENT | PageTableEntry::HUGE | PageTableEntry::GLOBAL
        );

        let mut no_nx = mapper();
        no_nx.features.no_execute = false;
        assert_eq!(
            no_nx.leaf_bits(PageFlags::READ_ONLY, PageSize::Size4K) & PageTableEntry::NO_EXECUTE,
            0
        );
    }

    #[test]
    fn cache_flags_select_pat_entries() {
        let cache_bits = PageTableEntry::NO_CACHE | PageTableEntry::WRITE_THROUGH;
        let mut m = mapper();
        let bits =
            |m: &Mapper<FakeMemory>, flags| m.leaf_bits(flags, PageSize::Size4K) & cache_bits;
        assert_eq!(bits(&m, PageFlags::WRITE), 0);
        assert_eq!(bits(&m, PageFlags::UNCACHED), cache_bits);
        assert_eq!(
            bits(&m, PageFlags::WRITE_COMBINING),
            PageTableEntry::WRITE_THROUGH
        );
        // UNCACHED menang jika keduanya diminta.
        assert_eq!(
            bits(&m, PageFlags::UNCACHED | PageFlags::WRITE_COMBINING),
            cache_bits
        );
        // Tanpa PAT yang diprogram, WC turun menjadi tanpa cache.
        m.features.write_combining = false;
        assert_eq!(bits(&m, PageFlags::WRITE_COMBINING), cache_bits);

        let wc = PageTableEntry::new(
            PhysAddr::new(0x1000),
            PageTableEntry::PRESENT | PageTableEntry::WRITE_THROUGH,
        );
        assert!(wc.flags().contains(PageFlags::WRITE_COMBINING));
        assert!(!wc.flags().contains(PageFlags::UNCACHED));
    }

    #[test]
    fn user_half_is_cleared_and_kernel_half_shared() {
        let mut m = mapper();
        let user = [0x40_0000u64, 0x40_1000, 0x7fff_ffff_e000];
        for &addr in &user {
            m.map(
                VirtAddr::new(addr),
                PhysAddr::new(addr & 0xff_f000),
                PageSize::Size4K,
                PageFlags::USER,
            )
            .unwrap();
        }
        let kernel = VirtAddr::new(0xffff_8000_0020_0000);
        m.map(
            kernel,
            PhysAddr::new(0x20_0000),
            PageSize::Size2M,
            PageFlags::WRITE,
        )
        .unwrap();
        assert_eq!(
            m.preallocate_kernel_half().unwrap(),
            255,
            "one slot was already used"
        );
        assert_eq!(m.preallocate_kernel_half().unwrap(), 0);

        // Hierarki baru yang berbagi separuh atas melihat pemetaan kernel,
        // tetapi tidak melihat pemetaan user.
        let old_root = m.root;
        let new_root = m.memory.alloc_table().unwrap();
        m.root = new_root;
        m.share_kernel_half(old_root);
        assert!(m.translate(kernel).is_some());
        assert_eq!(m.translate(VirtAddr::new(0x40_0000)), None);
        m.root = old_root;

        let mut seen = Vec::new();
        m.for_each_user_page(|virt, t| seen.push((virt.as_u64(), t.phys.as_u64())));
        assert_eq!(
            seen,
            [
                (0x40_0000, 0x40_0000),
                (0x40_1000, 0x40_1000),
                (0x7fff_ffff_e000, 0xff_e000)
            ]
        );

        let mut pages = Vec::new();
        let mut tables = 0;
        m.clear_user_half(|phys, freed| match freed {
            Freed::Page(size) => pages.push((phys.as_u64(), size)),
            Freed::Table => tables += 1,
        });
        pages.sort_unstable();
        assert_eq!(
            pages,
            [
                (0x40_0000, PageSize::Size4K),
                (0x40_1000, PageSize::Size4K),
                (0xff_e000, PageSize::Size4K)
            ]
        );
        // Dua rantai PDPT/PD/PT terpisah: 0x40_0000 dan 0x7fff_ffff_e000.
        assert_eq!(tables, 6);
        for &addr in &user {
            assert_eq!(m.translate(VirtAddr::new(addr)), None);
        }
        assert!(m.translate(kernel).is_some(), "kernel half untouched");
    }

    #[test]
    fn flags_can_be_changed_in_place() {
        let mut m = mapper();
        let virt = VirtAddr::new(0x40_0000);
        m.map(
            virt,
            PhysAddr::new(0x9000),
            PageSize::Size4K,
            PageFlags::USER | PageFlags::WRITE,
        )
        .unwrap();
        m.update_flags(virt, PageFlags::USER | PageFlags::EXECUTE)
            .unwrap();
        let t = m.translate(virt).unwrap();
        assert_eq!(t.phys, PhysAddr::new(0x9000), "frame unchanged");
        assert!(t.flags.contains(PageFlags::EXECUTE) && !t.flags.contains(PageFlags::WRITE));
        assert_eq!(
            m.update_flags(VirtAddr::new(0x50_0000), PageFlags::USER),
            Err(UnmapError::NotMapped)
        );
    }

    #[test]
    fn user_mappings_open_intermediate_tables() {
        let mut m = mapper();
        m.map(
            VirtAddr::new(0x40_0000),
            PhysAddr::new(0x1000),
            PageSize::Size4K,
            PageFlags::USER,
        )
        .unwrap();
        let mut table = m.root();
        for level in (2..=4).rev() {
            // SAFETY: tabel valid milik mapper tes.
            let entry = unsafe { m.entry(table, level, VirtAddr::new(0x40_0000)).read() };
            assert_ne!(entry.bits() & PageTableEntry::USER, 0, "level {level}");
            table = entry.address();
        }
        assert!(
            m.translate(VirtAddr::new(0x40_0000))
                .unwrap()
                .flags
                .contains(PageFlags::USER)
        );
    }

    #[test]
    fn canonical_addresses() {
        assert!(is_canonical(VirtAddr::new(0)));
        assert!(is_canonical(VirtAddr::new(0x0000_7fff_ffff_ffff)));
        assert!(is_canonical(VirtAddr::new(0xffff_8000_0000_0000)));
        assert!(!is_canonical(VirtAddr::new(0x0000_8000_0000_0000)));
        assert!(!is_canonical(VirtAddr::new(0xdead_beef_0000)));
    }
}

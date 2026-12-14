//! Address space proses: page table sendiri untuk separuh bawah, separuh
//! atas berbagi dengan kernel.
//!
//! Kernel tidak pernah membaca atau menulis memori user lewat alamat
//! virtual user. Setiap akses diterjemahkan lewat page table proses ini lalu
//! dilakukan di direct map. Dengan begitu:
//! - akses tetap benar walaupun CR3 sedang memuat address space proses lain
//!   (task proses lain bisa berjalan di antara dua `.await`);
//! - pointer yang tidak sah menghasilkan [`Fault`], bukan page fault di
//!   kernel;
//! - SMAP bisa dinyalakan tanpa biaya.
//!
//! Wilayah memori yang dipakai proses dicatat sebagai VMA (image, stack,
//! heap `brk`, dan `mmap` anonim). Halaman baru diberi frame saat pertama
//! disentuh (demand paging), baik oleh program (page fault) maupun oleh
//! kernel (`copy_*_user`, pola `NeedsFault` di ROADMAP §4.4).
//!
//! `fork` berbagi semua frame dengan refcount: halaman yang bisa ditulis
//! dijadikan baca-saja di kedua proses, dan tulisan pertama menyalinnya
//! (copy-on-write).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use ::mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr, align_up};
use arch::x86_64::paging::{self, Freed, Mapper, PageSize};
use arch::x86_64::user::USER_END;

use crate::mm::paging::{KernelMemory, kernel_root, new_user_mapper};
use crate::mm::{frame, phys_to_virt};

/// Akses ke memori user ditolak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub address: u64,
}

#[derive(Debug)]
pub struct OutOfMemory;

/// Jenis akses yang memicu page fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// Page fault yang tidak bisa diselesaikan: program harus dihentikan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultError {
    /// Alamat di luar wilayah mana pun, atau wilayahnya tidak mengizinkan
    /// akses itu.
    BadAccess,
    OutOfMemory,
}

/// Izin wilayah memori dari sisi program (`PROT_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

impl Protection {
    pub const NONE: Self = Self {
        read: false,
        write: false,
        execute: false,
    };
    pub const READ_WRITE: Self = Self {
        read: true,
        write: true,
        execute: false,
    };

    const PROT_READ: u64 = 1;
    const PROT_WRITE: u64 = 2;
    const PROT_EXEC: u64 = 4;

    /// Dari argumen `prot` syscall; `None` jika ada bit yang tidak dikenal.
    pub fn from_prot(prot: u64) -> Option<Self> {
        if prot & !(Self::PROT_READ | Self::PROT_WRITE | Self::PROT_EXEC) != 0 {
            return None;
        }
        Some(Self {
            read: prot & Self::PROT_READ != 0,
            write: prot & Self::PROT_WRITE != 0,
            execute: prot & Self::PROT_EXEC != 0,
        })
    }

    fn is_none(self) -> bool {
        self == Self::NONE
    }

    fn allows(self, access: Access) -> bool {
        match access {
            // Di x86 setiap halaman yang bisa diakses user juga bisa dibaca.
            Access::Read => !self.is_none(),
            Access::Write => self.write,
            Access::Execute => self.execute,
        }
    }

    /// Flag halaman. Halaman `PROT_NONE` yang sudah berisi tetap dipetakan,
    /// tetapi tanpa bit USER, sehingga isinya terjaga dan tidak bisa disentuh
    /// user maupun `copy_*_user`. `shared` (frame dipakai lebih dari satu
    /// proses) membuang izin tulis supaya tulisan berikutnya memicu
    /// copy-on-write.
    fn page_flags(self, shared: bool) -> PageFlags {
        if self.is_none() {
            return PageFlags::READ_ONLY;
        }
        let mut flags = PageFlags::USER;
        if self.write && !shared {
            flags = flags | PageFlags::WRITE;
        }
        if self.execute {
            flags = flags | PageFlags::EXECUTE;
        }
        flags
    }
}

/// Satu wilayah memori virtual: `[start, end)` dengan izin yang sama.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vma {
    pub end: u64,
    pub protection: Protection,
}

pub struct AddressSpace {
    mapper: Mapper<KernelMemory>,
    /// Wilayah yang dipakai, dikunci dengan alamat awalnya. Tidak tumpang
    /// tindih.
    vmas: BTreeMap<u64, Vma>,
    /// Awal dan ujung heap `brk`.
    brk_start: u64,
    brk: u64,
}

impl AddressSpace {
    pub fn new() -> Result<Self, OutOfMemory> {
        Ok(Self {
            mapper: new_user_mapper().ok_or(OutOfMemory)?,
            vmas: BTreeMap::new(),
            brk_start: 0,
            brk: 0,
        })
    }

    pub fn root(&self) -> PhysAddr {
        self.mapper.root()
    }

    fn is_active(&self) -> bool {
        paging::active_root() == self.root()
    }

    /// Memuat page table ini ke CR3 jika belum.
    pub fn activate(&self) {
        if !self.is_active() {
            // SAFETY: separuh atas berbagi dengan page table kernel, jadi kode,
            // data, dan stack kernel tetap terpetakan.
            unsafe { paging::activate(self.root()) };
        }
    }

    fn flush(&self, page: u64) {
        if self.is_active() {
            paging::flush(VirtAddr::new(page));
        }
    }

    // --- Wilayah --------------------------------------------------------

    /// Apakah `[start, end)` bebas dari wilayah yang sudah ada.
    pub fn is_free(&self, start: u64, end: u64) -> bool {
        // Wilayah terakhir yang mulai sebelum `end` tidak boleh melewati
        // `start`.
        self.vmas
            .range(..end)
            .next_back()
            .is_none_or(|(_, vma)| vma.end <= start)
    }

    fn vma_at(&self, addr: u64) -> Option<&Vma> {
        self.vmas
            .range(..=addr)
            .next_back()
            .map(|(_, vma)| vma)
            .filter(|vma| addr < vma.end)
    }

    /// Mencatat wilayah baru di `[start, end)` (rata halaman, harus bebas).
    /// Halamannya diberi frame berisi nol saat pertama disentuh.
    pub fn map_region(&mut self, start: u64, end: u64, protection: Protection) {
        debug_assert!(self.is_free(start, end));
        self.vmas.insert(start, Vma { end, protection });
    }

    /// Memotong wilayah supaya ada batas tepat di `at`.
    fn split_at(&mut self, at: u64) {
        let Some((&start, &vma)) = self.vmas.range(..at).next_back() else {
            return;
        };
        if vma.end > at {
            self.vmas.insert(start, Vma { end: at, ..vma });
            self.vmas.insert(at, vma);
        }
    }

    /// Halaman di `[start, end)` yang sudah diberi frame.
    fn mapped_pages(&self, start: u64, end: u64) -> Vec<(VirtAddr, PhysAddr)> {
        let mut pages = Vec::new();
        self.mapper.for_each_user_page(|virt, t| {
            if (start..end).contains(&virt.as_u64()) {
                pages.push((virt, t.phys));
            }
        });
        pages
    }

    /// Melepas halaman yang sudah diberi frame di `[start, end)`.
    fn drop_pages(&mut self, start: u64, end: u64) {
        for (virt, _) in self.mapped_pages(start, end) {
            let old = self.mapper.unmap(virt).expect("listed as mapped");
            self.flush(virt.as_u64());
            // SAFETY: pemetaan ini memegang satu referensi ke frame-nya, dan
            // pemetaannya baru saja dihapus.
            unsafe { frame::put_user_page(old.phys) };
        }
    }

    /// Menghapus semua pemetaan di `[start, end)` (rata halaman), seperti
    /// `munmap`. Bagian yang memang kosong dilewati.
    pub fn unmap_region(&mut self, start: u64, end: u64) {
        self.split_at(start);
        self.split_at(end);
        let starts: Vec<u64> = self.vmas.range(start..end).map(|(&s, _)| s).collect();
        for vma_start in starts {
            self.vmas.remove(&vma_start);
        }
        self.drop_pages(start, end);
    }

    /// Membuang isi `[start, end)` tanpa menghapus wilayahnya
    /// (`MADV_DONTNEED`): akses berikutnya mendapat halaman nol.
    pub fn discard(&mut self, start: u64, end: u64) {
        self.drop_pages(start, end);
    }

    /// Mengganti izin `[start, end)` (rata halaman), seperti `mprotect`.
    /// `false` jika ada bagian rentang yang tidak dipetakan.
    pub fn protect_region(&mut self, start: u64, end: u64, protection: Protection) -> bool {
        let mut cursor = start;
        for (&vma_start, vma) in self.vmas.range(..end) {
            if vma.end <= cursor {
                continue;
            }
            if vma_start > cursor {
                return false;
            }
            cursor = vma.end;
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            return false;
        }

        self.split_at(start);
        self.split_at(end);
        for vma in self.vmas.range_mut(start..end).map(|(_, vma)| vma) {
            vma.protection = protection;
        }
        for (virt, phys) in self.mapped_pages(start, end) {
            let shared = frame::user_page_refs(phys) > 1;
            self.mapper
                .update_flags(virt, protection.page_flags(shared))
                .expect("user pages are 4 KiB");
            self.flush(virt.as_u64());
        }
        true
    }

    /// Mencari rentang bebas sepanjang `len` di bawah `top`, dari atas ke
    /// bawah (seperti `mmap` di Linux).
    pub fn find_free(&self, len: u64, bottom: u64, top: u64) -> Option<u64> {
        let mut ceiling = top;
        for (&start, vma) in self.vmas.range(..top).rev() {
            if vma.end < ceiling && ceiling - vma.end.max(bottom) >= len {
                return Some(ceiling - len);
            }
            ceiling = ceiling.min(start);
            if ceiling < bottom.saturating_add(len) {
                return None;
            }
        }
        (ceiling >= bottom.saturating_add(len)).then(|| ceiling - len)
    }

    /// Menetapkan awal heap `brk` (tepat setelah image program).
    pub fn init_brk(&mut self, start: u64) {
        self.brk_start = start;
        self.brk = start;
    }

    /// `brk(addr)`: menggeser ujung heap ke `addr` dan mengembalikan ujung
    /// yang berlaku. Permintaan yang tidak bisa dipenuhi mengembalikan ujung
    /// lama, seperti Linux.
    pub fn set_brk(&mut self, addr: u64) -> u64 {
        if addr < self.brk_start || addr >= USER_END {
            return self.brk;
        }
        let old_end = align_up(self.brk, PAGE_SIZE);
        let new_end = align_up(addr, PAGE_SIZE);
        if new_end > old_end {
            if !self.is_free(old_end, new_end) {
                return self.brk;
            }
            self.map_region(old_end, new_end, Protection::READ_WRITE);
        } else if new_end < old_end {
            self.unmap_region(new_end, old_end);
        }
        self.brk = addr;
        self.brk
    }

    // --- Page fault -----------------------------------------------------

    /// Menyelesaikan page fault di `addr`: memberi frame pada halaman yang
    /// belum pernah disentuh, atau menyalin halaman copy-on-write yang
    /// ditulis. Gagal jika wilayahnya tidak ada atau tidak mengizinkan akses
    /// itu; program lalu dihentikan (SIGSEGV).
    pub fn resolve_fault(&mut self, addr: u64, access: Access) -> Result<(), FaultError> {
        let protection = self
            .vma_at(addr)
            .map(|vma| vma.protection)
            .filter(|p| p.allows(access))
            .ok_or(FaultError::BadAccess)?;
        let page = addr & !(PAGE_SIZE - 1);
        let virt = VirtAddr::new(page);
        match self.mapper.translate(virt) {
            None => {
                let new = frame::alloc_user_page().ok_or(FaultError::OutOfMemory)?;
                if self
                    .mapper
                    .map(virt, new, PageSize::Size4K, protection.page_flags(false))
                    .is_err()
                {
                    // SAFETY: frame baru, belum dipetakan di mana pun.
                    unsafe { frame::put_user_page(new) };
                    return Err(FaultError::OutOfMemory);
                }
            }
            Some(t) if access == Access::Write && !t.flags.contains(PageFlags::WRITE) => {
                if frame::user_page_refs(t.phys) > 1 {
                    // Masih dipakai proses lain: salin ke frame sendiri.
                    let copy = frame::alloc_user_page().ok_or(FaultError::OutOfMemory)?;
                    // SAFETY: kedua frame halaman 4 KiB di direct map; yang lama
                    // hanya dibaca, yang baru belum dipakai siapa pun.
                    unsafe {
                        phys_to_virt(copy)
                            .as_mut_ptr::<u8>()
                            .copy_from_nonoverlapping(
                                phys_to_virt(t.phys).as_ptr::<u8>(),
                                PAGE_SIZE as usize,
                            );
                    }
                    self.mapper.unmap(virt).expect("translated above");
                    self.mapper
                        .map(virt, copy, PageSize::Size4K, protection.page_flags(false))
                        .expect("slot was just cleared");
                    // SAFETY: pemetaan lama memegang satu referensi ke frame itu.
                    unsafe { frame::put_user_page(t.phys) };
                } else {
                    // Pemilik terakhir: cukup buka izin tulis lagi.
                    self.mapper
                        .update_flags(virt, protection.page_flags(false))
                        .expect("user pages are 4 KiB");
                }
                self.flush(page);
            }
            // Fault yang sudah diselesaikan, misalnya oleh `copy_*_user`.
            Some(_) => {}
        }
        Ok(())
    }

    // --- Akses dari kernel ---------------------------------------------

    /// Memanggil `f` untuk setiap potongan `[addr, addr + len)` yang berada di
    /// satu halaman, dengan alamat direct map-nya. Halaman yang belum diberi
    /// frame atau masih copy-on-write diselesaikan lebih dulu, seolah program
    /// sendiri yang menyentuhnya.
    fn for_each_chunk(
        &mut self,
        addr: u64,
        len: usize,
        access: Access,
        mut f: impl FnMut(*mut u8, usize, usize),
    ) -> Result<(), Fault> {
        let end = addr
            .checked_add(len as u64)
            .filter(|&end| end <= USER_END)
            .ok_or(Fault { address: addr })?;
        let usable = |t: &paging::Translation| {
            t.flags.contains(PageFlags::USER)
                && (access != Access::Write || t.flags.contains(PageFlags::WRITE))
        };
        let mut current = addr;
        while current < end {
            let fault = Fault { address: current };
            let translation = match self.mapper.translate(VirtAddr::new(current)) {
                Some(t) if usable(&t) => t,
                _ => {
                    self.resolve_fault(current, access).map_err(|_| fault)?;
                    self.mapper
                        .translate(VirtAddr::new(current))
                        .filter(usable)
                        .ok_or(fault)?
                }
            };
            let page_end = (current & !(PAGE_SIZE - 1)) + PAGE_SIZE;
            let chunk = (page_end.min(end) - current) as usize;
            let offset = (current - addr) as usize;
            f(phys_to_virt(translation.phys).as_mut_ptr(), offset, chunk);
            current += chunk as u64;
        }
        Ok(())
    }

    /// Menyalin dari memori user (seperti `copy_from_user` di Linux).
    pub fn copy_from_user(&mut self, addr: u64, buffer: &mut [u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, buffer.len(), Access::Read, |src, offset, len| {
            // SAFETY: `src` menunjuk `len` byte halaman user di direct map,
            // dan proses tidak sedang berjalan (kita berada di task-nya).
            unsafe { src.copy_to_nonoverlapping(buffer[offset..].as_mut_ptr(), len) };
        })
    }

    /// Menyalin ke memori user; halaman tujuan harus bisa ditulis program.
    pub fn copy_to_user(&mut self, addr: u64, data: &[u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, data.len(), Access::Write, |dst, offset, len| {
            // SAFETY: seperti `copy_from_user`.
            unsafe { dst.copy_from_nonoverlapping(data[offset..].as_ptr(), len) };
        })
    }

    /// Menulis isi image ke halaman user tanpa memeriksa izin tulis, untuk
    /// loader (misalnya segmen kode yang baca-saja bagi program).
    pub fn write_initial(&mut self, addr: u64, data: &[u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, data.len(), Access::Read, |dst, offset, len| {
            // SAFETY: seperti `copy_from_user`; halaman baru dan belum dibagi
            // dengan proses lain.
            unsafe { dst.copy_from_nonoverlapping(data[offset..].as_ptr(), len) };
        })
    }

    // --- fork -------------------------------------------------------------

    /// Salinan address space ini untuk proses anak (`fork`). Semua frame
    /// dibagi; halaman yang bisa ditulis menjadi copy-on-write di kedua
    /// proses.
    pub fn fork(&mut self) -> Result<AddressSpace, OutOfMemory> {
        let mut child = AddressSpace::new()?;
        child.vmas = self.vmas.clone();
        child.brk_start = self.brk_start;
        child.brk = self.brk;

        let mut pages = Vec::new();
        self.mapper
            .for_each_user_page(|virt, t| pages.push((virt, t)));
        for (virt, t) in pages {
            let shared_flags = t.flags.without(PageFlags::WRITE);
            // Referensi untuk anak diambil sebelum pemetaan; jika pemetaan
            // gagal, referensi itu dilepas lagi di sini.
            frame::get_user_page(t.phys);
            if child
                .mapper
                .map(virt, t.phys, PageSize::Size4K, shared_flags)
                .is_err()
            {
                // SAFETY: referensi yang baru diambil dan belum dipetakan.
                unsafe { frame::put_user_page(t.phys) };
                return Err(OutOfMemory);
            }
            if t.flags.contains(PageFlags::WRITE) {
                self.mapper
                    .update_flags(virt, shared_flags)
                    .expect("user pages are 4 KiB");
            }
        }
        if self.is_active() {
            // Memuat ulang CR3 membuang semua entri TLB non-global, termasuk
            // izin tulis lama di proses induk.
            // SAFETY: page table yang sama yang sedang aktif.
            unsafe { paging::activate(self.root()) };
        }
        Ok(child)
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        if self.is_active() {
            // SAFETY: page table kernel memetakan semua yang dipakai kernel.
            unsafe { paging::activate(kernel_root()) };
        }
        // Page table ini tidak aktif di CPU mana pun (hanya ada satu CPU, dan
        // baru saja dipindah), jadi TLB tidak perlu dibersihkan.
        self.mapper.clear_user_half(|phys, freed| match freed {
            // SAFETY: setiap pemetaan memegang satu referensi ke frame-nya.
            Freed::Page(PageSize::Size4K) => unsafe { frame::put_user_page(phys) },
            Freed::Page(size) => unreachable!("user pages are 4 KiB, found {size:?}"),
            // SAFETY: page table hanya dimiliki address space ini.
            Freed::Table => unsafe { frame::free(phys, 0) },
        });
        // SAFETY: PML4 hanya dimiliki address space ini. Separuh atasnya milik
        // kernel dan tidak dibebaskan.
        unsafe { frame::free(self.root(), 0) };
    }
}

//! Address space proses: page table sendiri untuk separuh bawah, separuh
//! atas berbagi dengan kernel.
//!
//! Kernel tidak pernah membaca atau menulis memori user lewat alamat
//! virtual user. Setiap akses diterjemahkan lewat page table proses ini lalu
//! dilakukan di direct map. Dengan begitu:
//! - akses tetap benar walaupun CR3 sedang memuat address space proses lain
//!   (task proses lain bisa berjalan di antara dua `.await`);
//! - pointer yang tidak dipetakan menghasilkan [`Fault`], bukan page fault
//!   di kernel (cikal bakal `NeedsFault` di ROADMAP §4.4);
//! - SMAP bisa dinyalakan tanpa biaya.
//!
//! Wilayah memori yang dipakai proses dicatat sebagai VMA (image, stack,
//! heap `brk`, dan `mmap` anonim). Untuk sekarang halaman diberi frame saat
//! wilayahnya dibuat, kecuali halaman `PROT_NONE`. Pengisian saat page fault
//! (demand paging) menyusul.

use alloc::collections::BTreeMap;

use ::mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr, align_up};
use arch::x86_64::paging::{self, Freed, MapError, Mapper, PageSize};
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

    /// Flag halaman. Di x86 setiap halaman yang bisa diakses user juga bisa
    /// dibaca. Halaman `PROT_NONE` yang sudah berisi tetap dipetakan, tetapi
    /// tanpa bit USER, sehingga isinya terjaga dan tidak bisa disentuh user
    /// maupun `copy_*_user`.
    fn page_flags(self) -> PageFlags {
        if self.is_none() {
            return PageFlags::READ_ONLY;
        }
        let mut flags = PageFlags::USER;
        if self.write {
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

    fn is_active(&self) -> bool {
        paging::active_root() == self.root()
    }

    fn flush(&self, page: u64) {
        if self.is_active() {
            paging::flush(VirtAddr::new(page));
        }
    }

    /// Apakah `[start, end)` bebas dari wilayah yang sudah ada.
    pub fn is_free(&self, start: u64, end: u64) -> bool {
        // Wilayah terakhir yang mulai sebelum `end` tidak boleh melewati
        // `start`.
        self.vmas
            .range(..end)
            .next_back()
            .is_none_or(|(_, vma)| vma.end <= start)
    }

    /// Membuat wilayah baru di `[start, end)` (rata halaman, harus bebas)
    /// berisi nol.
    pub fn map_region(
        &mut self,
        start: u64,
        end: u64,
        protection: Protection,
    ) -> Result<(), MapError> {
        debug_assert!(self.is_free(start, end));
        self.vmas.insert(start, Vma { end, protection });
        if protection.is_none() {
            return Ok(());
        }
        for page in (start..end).step_by(PAGE_SIZE as usize) {
            self.map_new_page(page, protection)?;
        }
        Ok(())
    }

    fn map_new_page(&mut self, page: u64, protection: Protection) -> Result<(), MapError> {
        let frame = frame::alloc_zeroed(0).ok_or(MapError::OutOfMemory)?;
        if let Err(error) = self.mapper.map(
            VirtAddr::new(page),
            frame,
            PageSize::Size4K,
            protection.page_flags(),
        ) {
            // SAFETY: frame baru, belum dipetakan di mana pun.
            unsafe { frame::free(frame, 0) };
            return Err(error);
        }
        Ok(())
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

    /// Menghapus semua pemetaan di `[start, end)` (rata halaman), seperti
    /// `munmap`. Bagian yang memang kosong dilewati.
    pub fn unmap_region(&mut self, start: u64, end: u64) {
        self.split_at(start);
        self.split_at(end);
        let starts: alloc::vec::Vec<u64> = self.vmas.range(start..end).map(|(&s, _)| s).collect();
        for vma_start in starts {
            let vma = self.vmas.remove(&vma_start).expect("listed above");
            for page in (vma_start..vma.end).step_by(PAGE_SIZE as usize) {
                if let Ok(old) = self.mapper.unmap(VirtAddr::new(page)) {
                    self.flush(page);
                    // SAFETY: halaman user anonim hanya dimiliki address space
                    // ini, dan pemetaannya baru saja dihapus.
                    unsafe { frame::free(old.phys, 0) };
                }
            }
        }
    }

    /// Mengganti izin `[start, end)` (rata halaman), seperti `mprotect`.
    /// `false` jika ada bagian rentang yang tidak dipetakan.
    pub fn protect_region(
        &mut self,
        start: u64,
        end: u64,
        protection: Protection,
    ) -> Result<bool, MapError> {
        let mut cursor = start;
        for (&vma_start, vma) in self.vmas.range(..end) {
            if vma.end <= cursor {
                continue;
            }
            if vma_start > cursor {
                return Ok(false);
            }
            cursor = vma.end;
            if cursor >= end {
                break;
            }
        }
        if cursor < end {
            return Ok(false);
        }

        self.split_at(start);
        self.split_at(end);
        for vma in self.vmas.range_mut(start..end).map(|(_, vma)| vma) {
            vma.protection = protection;
        }
        for page in (start..end).step_by(PAGE_SIZE as usize) {
            let virt = VirtAddr::new(page);
            if self.mapper.translate(virt).is_some() {
                self.mapper
                    .update_flags(virt, protection.page_flags())
                    .expect("user pages are 4 KiB");
                self.flush(page);
            } else if !protection.is_none() {
                // Halaman `PROT_NONE` yang belum pernah diberi frame.
                self.map_new_page(page, protection)?;
            }
        }
        Ok(true)
    }

    /// Mengisi nol semua halaman yang sudah diberi frame di `[start, end)`
    /// (rata halaman), apa pun izinnya.
    pub fn zero_mapped(&mut self, start: u64, end: u64) {
        for page in (start..end).step_by(PAGE_SIZE as usize) {
            if let Some(translation) = self.mapper.translate(VirtAddr::new(page)) {
                let frame = phys_to_virt(translation.phys).as_mut_ptr::<u8>();
                // SAFETY: frame halaman user ini hanya dimiliki address space
                // ini, dan proses tidak sedang berjalan.
                unsafe { frame.write_bytes(0, PAGE_SIZE as usize) };
            }
        }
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
            if !self.is_free(old_end, new_end)
                || self
                    .map_region(old_end, new_end, Protection::READ_WRITE)
                    .is_err()
            {
                // Halaman yang sempat dipetakan dilepas lagi.
                self.unmap_region(old_end, new_end);
                return self.brk;
            }
        } else if new_end < old_end {
            self.unmap_region(new_end, old_end);
        }
        self.brk = addr;
        self.brk
    }

    pub fn root(&self) -> PhysAddr {
        self.mapper.root()
    }

    /// Memuat page table ini ke CR3 jika belum.
    pub fn activate(&self) {
        if paging::active_root() != self.root() {
            // SAFETY: separuh atas berbagi dengan page table kernel, jadi kode,
            // data, dan stack kernel tetap terpetakan.
            unsafe { paging::activate(self.root()) };
        }
    }

    /// Memanggil `f` untuk setiap potongan `[addr, addr + len)` yang berada di
    /// satu halaman, dengan alamat direct map-nya. Ditolak jika ada bagian
    /// yang di luar ruang user, tidak dipetakan untuk user, atau (jika
    /// `write`) tidak bisa ditulis.
    fn for_each_chunk(
        &self,
        addr: u64,
        len: usize,
        write: bool,
        mut f: impl FnMut(*mut u8, usize, usize),
    ) -> Result<(), Fault> {
        let end = addr
            .checked_add(len as u64)
            .filter(|&end| end <= USER_END)
            .ok_or(Fault { address: addr })?;
        let mut current = addr;
        while current < end {
            let fault = Fault { address: current };
            let translation = self.mapper.translate(VirtAddr::new(current)).ok_or(fault)?;
            if !translation.flags.contains(PageFlags::USER)
                || (write && !translation.flags.contains(PageFlags::WRITE))
            {
                return Err(fault);
            }
            let page_end = (current & !(PAGE_SIZE - 1)) + PAGE_SIZE;
            let chunk = (page_end.min(end) - current) as usize;
            let offset = (current - addr) as usize;
            f(phys_to_virt(translation.phys).as_mut_ptr(), offset, chunk);
            current += chunk as u64;
        }
        Ok(())
    }

    /// Menyalin dari memori user (seperti `copy_from_user` di Linux).
    pub fn copy_from_user(&self, addr: u64, buffer: &mut [u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, buffer.len(), false, |src, offset, len| {
            // SAFETY: `src` menunjuk `len` byte halaman user di direct map,
            // dan proses tidak sedang berjalan (kita berada di task-nya).
            unsafe { src.copy_to_nonoverlapping(buffer[offset..].as_mut_ptr(), len) };
        })
    }

    /// Menyalin ke memori user; halaman tujuan harus bisa ditulis user.
    pub fn copy_to_user(&self, addr: u64, data: &[u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, data.len(), true, |dst, offset, len| {
            // SAFETY: seperti `copy_from_user`.
            unsafe { dst.copy_from_nonoverlapping(data[offset..].as_ptr(), len) };
        })
    }

    /// Menulis ke halaman user tanpa memeriksa izin tulis, untuk loader
    /// (misalnya mengisi segmen kode yang baca-saja bagi program).
    pub fn write_initial(&self, addr: u64, data: &[u8]) -> Result<(), Fault> {
        self.for_each_chunk(addr, data.len(), false, |dst, offset, len| {
            // SAFETY: seperti `copy_from_user`.
            unsafe { dst.copy_from_nonoverlapping(data[offset..].as_ptr(), len) };
        })
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        if paging::active_root() == self.root() {
            // SAFETY: page table kernel memetakan semua yang dipakai kernel.
            unsafe { paging::activate(kernel_root()) };
        }
        // Page table ini tidak aktif di CPU mana pun (hanya ada satu CPU, dan
        // baru saja dipindah), jadi TLB tidak perlu dibersihkan.
        self.mapper.clear_user_half(|phys, freed| {
            let order = match freed {
                Freed::Page(PageSize::Size4K) | Freed::Table => 0,
                Freed::Page(size) => unreachable!("user pages are 4 KiB, found {size:?}"),
            };
            // SAFETY: halaman user dan page table-nya hanya dimiliki address
            // space ini, yang tidak dipakai lagi.
            unsafe { frame::free(phys, order) };
        });
        // SAFETY: PML4 hanya dimiliki address space ini. Separuh atasnya milik
        // kernel dan tidak dibebaskan.
        unsafe { frame::free(self.root(), 0) };
    }
}

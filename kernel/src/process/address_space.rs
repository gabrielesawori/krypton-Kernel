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

use alloc::collections::BTreeMap;

use ::mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr};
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

pub struct AddressSpace {
    mapper: Mapper<KernelMemory>,
}

impl AddressSpace {
    pub fn new() -> Result<Self, OutOfMemory> {
        Ok(Self {
            mapper: new_user_mapper().ok_or(OutOfMemory)?,
        })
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

    /// Memetakan halaman-halaman baru berisi nol. `pages` memetakan alamat
    /// halaman ke izinnya; flag `USER` ditambahkan otomatis.
    pub fn map_zeroed(&mut self, pages: &BTreeMap<u64, PageFlags>) -> Result<(), MapError> {
        for (&page, &flags) in pages {
            let frame = frame::alloc_zeroed(0).ok_or(MapError::OutOfMemory)?;
            if let Err(error) = self.mapper.map(
                VirtAddr::new(page),
                frame,
                PageSize::Size4K,
                flags | PageFlags::USER,
            ) {
                // SAFETY: frame baru, belum dipetakan di mana pun.
                unsafe { frame::free(frame, 0) };
                return Err(error);
            }
        }
        Ok(())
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

//! `brk` ada di [`AddressSpace::set_brk`]; di sini `mmap`, `munmap`,
//! `mprotect`, dan `madvise`. Hanya pemetaan anonim yang didukung sampai
//! ada VFS (v0.4).

use ::mm::PAGE_SIZE;
use arch::x86_64::user::USER_END;

use super::{Errno, SysResult};
use crate::process::address_space::{AddressSpace, Protection};
use crate::process::loader::{MIN_ADDRESS, STACK_BOTTOM};

const MAP_SHARED: u64 = 0x01;
const MAP_PRIVATE: u64 = 0x02;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;

/// Batas atas wilayah `mmap`: di bawah stack, dengan jarak 1 MiB.
const MMAP_TOP: u64 = STACK_BOTTOM - (1 << 20);

/// Memvalidasi rentang `[addr, addr + len)`: rata halaman di awal, panjang
/// bukan nol, dan seluruhnya di ruang user. Mengembalikan ujungnya (rata
/// halaman).
fn range(addr: u64, len: u64) -> Result<u64, Errno> {
    if !addr.is_multiple_of(PAGE_SIZE) || len == 0 {
        return Err(Errno::Inval);
    }
    let len = len
        .checked_add(PAGE_SIZE - 1)
        .map(|l| l & !(PAGE_SIZE - 1))
        .ok_or(Errno::Nomem)?;
    addr.checked_add(len)
        .filter(|&end| end <= USER_END)
        .ok_or(Errno::Inval)
}

pub fn mmap(space: &mut AddressSpace, addr: u64, len: u64, prot: u64, flags: u64) -> SysResult {
    let protection = Protection::from_prot(prot).ok_or(Errno::Inval)?;
    if len == 0 {
        return Err(Errno::Inval);
    }
    let len = len
        .checked_add(PAGE_SIZE - 1)
        .map(|l| l & !(PAGE_SIZE - 1))
        .ok_or(Errno::Nomem)?;
    if (flags & MAP_SHARED != 0) == (flags & MAP_PRIVATE != 0) {
        return Err(Errno::Inval);
    }
    if flags & MAP_ANONYMOUS == 0 {
        // Belum ada file yang bisa dipetakan, jadi fd apa pun tidak sah.
        return Err(Errno::Badf);
    }
    // Tanpa fork, `MAP_SHARED` anonim berperilaku sama dengan `MAP_PRIVATE`.

    let start = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
        let end = range(addr, len)?;
        if addr < MIN_ADDRESS {
            return Err(Errno::Perm);
        }
        if !space.is_free(addr, end) {
            if flags & MAP_FIXED_NOREPLACE != 0 {
                return Err(Errno::Exist);
            }
            space.unmap_region(addr, end);
        }
        addr
    } else {
        // Alamat yang diminta hanya petunjuk; dipakai jika bebas.
        let hint_ok = addr >= MIN_ADDRESS
            && range(addr, len).is_ok_and(|end| end <= MMAP_TOP && space.is_free(addr, end));
        if hint_ok {
            addr
        } else {
            space
                .find_free(len, MIN_ADDRESS, MMAP_TOP)
                .ok_or(Errno::Nomem)?
        }
    };
    if space.map_region(start, start + len, protection).is_err() {
        space.unmap_region(start, start + len);
        return Err(Errno::Nomem);
    }
    Ok(start)
}

pub fn munmap(space: &mut AddressSpace, addr: u64, len: u64) -> SysResult {
    let end = range(addr, len)?;
    space.unmap_region(addr, end);
    Ok(0)
}

pub fn mprotect(space: &mut AddressSpace, addr: u64, len: u64, prot: u64) -> SysResult {
    let protection = Protection::from_prot(prot).ok_or(Errno::Inval)?;
    if len == 0 {
        return if addr.is_multiple_of(PAGE_SIZE) {
            Ok(0)
        } else {
            Err(Errno::Inval)
        };
    }
    let end = range(addr, len)?;
    match space.protect_region(addr, end, protection) {
        Ok(true) => Ok(0),
        // Ada bagian rentang yang tidak dipetakan.
        Ok(false) => Err(Errno::Nomem),
        Err(_) => Err(Errno::Nomem),
    }
}

const MADV_DONTNEED: u64 = 4;

/// Saran pemakaian memori. Hanya `MADV_DONTNEED` yang berpengaruh: Linux
/// menjamin halaman anonim terbaca nol setelahnya, dan sebagian allocator
/// bergantung pada itu. Saran lain aman diabaikan.
pub fn madvise(space: &mut AddressSpace, addr: u64, len: u64, advice: u64) -> SysResult {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(Errno::Inval);
    }
    if len == 0 {
        return Ok(0);
    }
    let end = range(addr, len)?;
    if advice == MADV_DONTNEED {
        space.zero_mapped(addr, end);
    }
    Ok(0)
}

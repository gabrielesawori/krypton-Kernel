//! Memuat executable ELF statis ke address space baru.

use alloc::collections::BTreeMap;
use core::fmt;

use ::elf::{Elf, Kind};
use ::mm::{PAGE_SIZE, PageFlags, align_down, align_up};
use arch::x86_64::paging::MapError;
use arch::x86_64::user::UserContext;

use super::address_space::{AddressSpace, Fault};

/// Alamat terendah yang boleh dipakai program. Halaman-halaman pertama
/// dibiarkan kosong supaya dereferensi pointer null selalu fault.
const MIN_ADDRESS: u64 = 0x1_0000;
/// Ujung atas stack awal. Halaman di atasnya dibiarkan kosong.
pub const STACK_TOP: u64 = 0x7fff_ffff_f000;
/// Ukuran stack awal, dipetakan seluruhnya sekarang. Stack yang tumbuh
/// sesuai kebutuhan menyusul bersama page fault yang ditangani.
pub const STACK_SIZE: u64 = 128 * 1024;
const STACK_BOTTOM: u64 = STACK_TOP - STACK_SIZE;

#[derive(Debug)]
pub enum LoadError {
    Elf(::elf::Error),
    /// Butuh dynamic linker; belum didukung.
    Dynamic,
    /// Executable position-independent; belum didukung.
    PositionIndependent,
    /// Segmen di luar rentang yang boleh dipakai program.
    BadAddress {
        vaddr: u64,
    },
    Map(MapError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elf(error) => write!(f, "invalid ELF: {error}"),
            Self::Dynamic => f.write_str("dynamically linked executables are not supported yet"),
            Self::PositionIndependent => f.write_str("PIE executables are not supported yet"),
            Self::BadAddress { vaddr } => write!(f, "segment at {vaddr:#x} is outside user space"),
            Self::Map(error) => write!(f, "cannot map memory: {error:?}"),
        }
    }
}

impl From<MapError> for LoadError {
    fn from(error: MapError) -> Self {
        Self::Map(error)
    }
}

impl From<Fault> for LoadError {
    fn from(fault: Fault) -> Self {
        Self::BadAddress {
            vaddr: fault.address,
        }
    }
}

/// Memetakan segmen `image` dan stack awal ke `space`, lalu mengembalikan
/// context thread pertamanya.
pub fn load(space: &mut AddressSpace, image: &[u8]) -> Result<UserContext, LoadError> {
    let elf = Elf::parse(image).map_err(LoadError::Elf)?;
    if elf.interpreter().is_some() {
        return Err(LoadError::Dynamic);
    }
    if elf.kind != Kind::Executable {
        return Err(LoadError::PositionIndependent);
    }

    // Izin setiap halaman adalah gabungan izin semua segmen yang
    // menyentuhnya, supaya segmen yang berbagi halaman tidak saling menolak.
    let mut pages = BTreeMap::new();
    for segment in elf.load_segments() {
        if segment.mem_size == 0 {
            continue;
        }
        if segment.vaddr < MIN_ADDRESS || segment.end() > STACK_BOTTOM {
            return Err(LoadError::BadAddress {
                vaddr: segment.vaddr,
            });
        }
        let mut flags = PageFlags::READ_ONLY;
        if segment.writable() {
            flags = flags | PageFlags::WRITE;
        }
        if segment.executable() {
            flags = flags | PageFlags::EXECUTE;
        }
        let start = align_down(segment.vaddr, PAGE_SIZE);
        let end = align_up(segment.end(), PAGE_SIZE);
        for page in (start..end).step_by(PAGE_SIZE as usize) {
            let entry = pages.entry(page).or_insert(PageFlags::READ_ONLY);
            *entry = *entry | flags;
        }
    }
    for page in (STACK_BOTTOM..STACK_TOP).step_by(PAGE_SIZE as usize) {
        pages.insert(page, PageFlags::WRITE);
    }
    space.map_zeroed(&pages)?;

    // Isi file disalin; sisa segmen (`.bss`) sudah nol.
    for segment in elf.load_segments() {
        space.write_initial(segment.vaddr, elf.data(&segment))?;
    }

    let stack_pointer = build_initial_stack(space)?;
    Ok(UserContext::new(elf.entry, stack_pointer))
}

/// Stack awal menurut ABI System V x86_64: `argc`, lalu `argv`, `envp`, dan
/// auxv, masing-masing diakhiri nol. Untuk sekarang semuanya kosong.
fn build_initial_stack(space: &AddressSpace) -> Result<u64, Fault> {
    const AT_NULL: u64 = 0;
    let words: [u64; 5] = [
        0,       // argc
        0,       // argv[0] = NULL
        0,       // envp[0] = NULL
        AT_NULL, // auxv: AT_NULL
        0,
    ];
    let mut bytes = [0u8; 40];
    for (chunk, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        *chunk = word.to_le_bytes();
    }
    // RSP rata 16 byte dan menunjuk ke `argc`.
    let stack_pointer = align_down(STACK_TOP - bytes.len() as u64, 16);
    space.copy_to_user(stack_pointer, &bytes)?;
    Ok(stack_pointer)
}

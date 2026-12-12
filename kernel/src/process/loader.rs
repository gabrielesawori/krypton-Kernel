//! Memuat executable ELF statis (biasa atau static-pie) ke address space
//! baru, lengkap dengan stack awal menurut ABI System V.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt;

use ::elf::{Elf, Kind};
use ::mm::{PAGE_SIZE, align_down, align_up};
use arch::x86_64::cpuid;
use arch::x86_64::paging::MapError;
use arch::x86_64::user::UserContext;

use super::address_space::{AddressSpace, Fault, Protection};
use crate::random;

/// Alamat terendah yang boleh dipakai program. Halaman-halaman pertama
/// dibiarkan kosong supaya dereferensi pointer null selalu fault.
pub const MIN_ADDRESS: u64 = 0x1_0000;
/// Alamat muat executable position-independent (static-pie), seperti
/// `ELF_ET_DYN_BASE` di Linux; rata 4 MiB.
const PIE_BASE: u64 = 0x5555_5540_0000;
/// Ujung atas stack awal. Halaman di atasnya dibiarkan kosong.
pub const STACK_TOP: u64 = 0x7fff_ffff_f000;
/// Ukuran stack awal, dipetakan seluruhnya sekarang. Stack yang tumbuh
/// sesuai kebutuhan menyusul bersama page fault yang ditangani.
pub const STACK_SIZE: u64 = 256 * 1024;
pub const STACK_BOTTOM: u64 = STACK_TOP - STACK_SIZE;

// Tipe entri auxv.
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_FLAGS: u64 = 8;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_PLATFORM: u64 = 15;
const AT_HWCAP: u64 = 16;
const AT_CLKTCK: u64 = 17;
const AT_SECURE: u64 = 23;
const AT_RANDOM: u64 = 25;
const AT_EXECFN: u64 = 31;
const PROGRAM_HEADER_SIZE: u64 = 56;

#[derive(Debug)]
pub enum LoadError {
    Elf(::elf::Error),
    /// Butuh dynamic linker; belum didukung.
    Dynamic,
    /// Segmen di luar rentang yang boleh dipakai program.
    BadAddress {
        vaddr: u64,
    },
    /// argv dan envp tidak muat di stack awal.
    ArgumentsTooLong,
    Map(MapError),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Elf(error) => write!(f, "invalid ELF: {error}"),
            Self::Dynamic => f.write_str("dynamically linked executables are not supported yet"),
            Self::BadAddress { vaddr } => write!(f, "segment at {vaddr:#x} is outside user space"),
            Self::ArgumentsTooLong => f.write_str("argument list too long"),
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

/// Memetakan `image` dan stack awal ke `space`, lalu mengembalikan context
/// thread pertamanya. `argv[0]` biasanya path program.
pub fn load(
    space: &mut AddressSpace,
    image: &[u8],
    argv: &[&str],
    envp: &[&str],
) -> Result<UserContext, LoadError> {
    let elf = Elf::parse(image).map_err(LoadError::Elf)?;
    if elf.interpreter().is_some() {
        return Err(LoadError::Dynamic);
    }
    // Static-pie memperbaiki relokasinya sendiri saat mulai; kernel cukup
    // memuatnya di alamat lain.
    let bias = match elf.kind {
        Kind::Executable => 0,
        Kind::Dynamic => PIE_BASE,
    };

    // Izin setiap halaman adalah gabungan izin semua segmen yang
    // menyentuhnya, supaya segmen yang berbagi halaman tidak saling menolak.
    let mut pages: BTreeMap<u64, Protection> = BTreeMap::new();
    let mut image_end = 0;
    for segment in elf.load_segments() {
        if segment.mem_size == 0 {
            continue;
        }
        let start = segment.vaddr.checked_add(bias);
        let end = start.and_then(|s| s.checked_add(segment.mem_size));
        let (Some(start), Some(end)) = (start, end) else {
            return Err(LoadError::BadAddress {
                vaddr: segment.vaddr,
            });
        };
        if start < MIN_ADDRESS || end > STACK_BOTTOM {
            return Err(LoadError::BadAddress { vaddr: start });
        }
        image_end = image_end.max(end);
        for page in
            (align_down(start, PAGE_SIZE)..align_up(end, PAGE_SIZE)).step_by(PAGE_SIZE as usize)
        {
            let protection = pages.entry(page).or_insert(Protection::NONE);
            protection.read |= segment.readable();
            protection.write |= segment.writable();
            protection.execute |= segment.executable();
        }
    }
    // Halaman berurutan dengan izin sama menjadi satu wilayah.
    let mut runs: Vec<(u64, u64, Protection)> = Vec::new();
    for (&page, &protection) in &pages {
        match runs.last_mut() {
            Some((_, end, last)) if *end == page && *last == protection => *end += PAGE_SIZE,
            _ => runs.push((page, page + PAGE_SIZE, protection)),
        }
    }
    for (start, end, protection) in runs {
        space.map_region(start, end, protection)?;
    }
    space.map_region(STACK_BOTTOM, STACK_TOP, Protection::READ_WRITE)?;
    space.init_brk(align_up(image_end, PAGE_SIZE));

    // Isi file disalin; sisa segmen (`.bss`) sudah nol.
    for segment in elf.load_segments() {
        space.write_initial(segment.vaddr + bias, elf.data(&segment))?;
    }

    let mut auxv = Vec::new();
    if let Some(phdr) = elf.phdr_address() {
        auxv.extend([
            (AT_PHDR, phdr + bias),
            (AT_PHENT, PROGRAM_HEADER_SIZE),
            (AT_PHNUM, u64::from(elf.phnum)),
        ]);
    }
    auxv.extend([
        (AT_PAGESZ, PAGE_SIZE),
        (AT_BASE, 0),
        (AT_FLAGS, 0),
        (AT_ENTRY, elf.entry + bias),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_SECURE, 0),
        (AT_HWCAP, u64::from(cpuid::hwcap())),
        (AT_CLKTCK, 100),
    ]);
    let stack_pointer = build_initial_stack(space, argv, envp, &auxv)?;
    Ok(UserContext::new(elf.entry + bias, stack_pointer))
}

/// Penulis stack awal, dari atas ke bawah.
struct StackWriter<'a> {
    space: &'a AddressSpace,
    top: u64,
}

impl StackWriter<'_> {
    fn push_bytes(&mut self, bytes: &[u8]) -> Result<u64, LoadError> {
        let next = self
            .top
            .checked_sub(bytes.len() as u64)
            .filter(|&next| next >= STACK_BOTTOM + PAGE_SIZE)
            .ok_or(LoadError::ArgumentsTooLong)?;
        self.space.copy_to_user(next, bytes)?;
        self.top = next;
        Ok(next)
    }

    fn push_str(&mut self, text: &str) -> Result<u64, LoadError> {
        self.push_bytes(&[0])?;
        self.push_bytes(text.as_bytes())
    }
}

/// Stack awal menurut ABI System V x86_64, dari alamat rendah ke tinggi:
/// `argc`, `argv[]` + NULL, `envp[]` + NULL, auxv + `AT_NULL`, lalu string
/// dan data yang ditunjuknya. RSP awal rata 16 byte dan menunjuk `argc`.
fn build_initial_stack(
    space: &AddressSpace,
    argv: &[&str],
    envp: &[&str],
    auxv: &[(u64, u64)],
) -> Result<u64, LoadError> {
    let mut writer = StackWriter {
        space,
        top: STACK_TOP,
    };
    let execfn = writer.push_str(argv.first().copied().unwrap_or(""))?;
    let platform = writer.push_str("x86_64")?;
    let mut random_bytes = [0u8; 16];
    random::fill(&mut random_bytes);
    let random = writer.push_bytes(&random_bytes)?;
    let env_pointers = envp
        .iter()
        .map(|s| writer.push_str(s))
        .collect::<Result<Vec<_>, _>>()?;
    let arg_pointers = argv
        .iter()
        .map(|s| writer.push_str(s))
        .collect::<Result<Vec<_>, _>>()?;

    let mut words: Vec<u64> = Vec::new();
    words.push(arg_pointers.len() as u64);
    words.extend(&arg_pointers);
    words.push(0);
    words.extend(&env_pointers);
    words.push(0);
    for &(key, value) in auxv {
        words.extend([key, value]);
    }
    words.extend([
        AT_RANDOM,
        random,
        AT_EXECFN,
        execfn,
        AT_PLATFORM,
        platform,
        AT_NULL,
        0,
    ]);

    let table_bytes = words.len() as u64 * 8;
    let stack_pointer = align_down(writer.top - table_bytes, 16);
    if stack_pointer < STACK_BOTTOM + PAGE_SIZE {
        return Err(LoadError::ArgumentsTooLong);
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    space.copy_to_user(stack_pointer, &bytes)?;
    Ok(stack_pointer)
}

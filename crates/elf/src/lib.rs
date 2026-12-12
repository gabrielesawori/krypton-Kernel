//! Parser ELF64 untuk executable x86_64.
//!
//! Hanya membaca dan memvalidasi; memetakan segmen adalah tugas kernel.
//! Semua offset dan ukuran diperiksa terhadap panjang file dengan aritmetika
//! yang tidak bisa overflow, karena file ELF datang dari user dan bisa
//! sengaja dirusak.

#![cfg_attr(not(test), no_std)]

use core::fmt;

pub const PT_LOAD: u32 = 1;
pub const PT_INTERP: u32 = 3;
pub const PT_PHDR: u32 = 6;
pub const PT_TLS: u32 = 7;
pub const PT_GNU_STACK: u32 = 0x6474_e551;

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

const HEADER_LEN: usize = 64;
const PROGRAM_HEADER_LEN: usize = 56;
const MACHINE_X86_64: u16 = 62;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    TooShort,
    BadMagic,
    NotElf64,
    NotLittleEndian,
    BadVersion,
    /// Bukan executable atau shared object (misalnya file objek `.o`).
    NotExecutable,
    WrongMachine,
    BadProgramHeaders,
    /// Segmen ke-`index` tidak masuk akal: di luar file, `filesz > memsz`,
    /// alamatnya overflow, atau perataannya tidak cocok.
    BadSegment {
        index: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => f.write_str("file too short"),
            Self::BadMagic => f.write_str("not an ELF file"),
            Self::NotElf64 => f.write_str("not a 64-bit ELF file"),
            Self::NotLittleEndian => f.write_str("not little-endian"),
            Self::BadVersion => f.write_str("unknown ELF version"),
            Self::NotExecutable => f.write_str("not an executable"),
            Self::WrongMachine => f.write_str("not an x86_64 executable"),
            Self::BadProgramHeaders => f.write_str("bad program header table"),
            Self::BadSegment { index } => write!(f, "bad segment {index}"),
        }
    }
}

/// Jenis file ELF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `ET_EXEC`: alamat tetap.
    Executable,
    /// `ET_DYN`: position-independent (PIE atau shared object).
    Dynamic,
}

/// Satu entri tabel program header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramHeader {
    pub kind: u32,
    pub flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub file_size: u64,
    pub mem_size: u64,
    pub align: u64,
}

impl ProgramHeader {
    pub fn readable(&self) -> bool {
        self.flags & PF_R != 0
    }

    pub fn writable(&self) -> bool {
        self.flags & PF_W != 0
    }

    pub fn executable(&self) -> bool {
        self.flags & PF_X != 0
    }

    /// Alamat sesudah akhir segmen di memori.
    pub fn end(&self) -> u64 {
        self.vaddr + self.mem_size
    }
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// File ELF64 x86_64 yang sudah divalidasi.
#[derive(Clone, Copy, Debug)]
pub struct Elf<'a> {
    bytes: &'a [u8],
    pub kind: Kind,
    pub entry: u64,
    /// Offset tabel program header di file.
    pub phoff: u64,
    pub phnum: u16,
}

impl<'a> Elf<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, Error> {
        if bytes.len() < HEADER_LEN {
            return Err(Error::TooShort);
        }
        if bytes[..4] != *b"\x7fELF" {
            return Err(Error::BadMagic);
        }
        if bytes[4] != 2 {
            return Err(Error::NotElf64);
        }
        if bytes[5] != 1 {
            return Err(Error::NotLittleEndian);
        }
        if bytes[6] != 1 || u32_at(bytes, 20) != 1 {
            return Err(Error::BadVersion);
        }
        let kind = match u16_at(bytes, 16) {
            2 => Kind::Executable,
            3 => Kind::Dynamic,
            _ => return Err(Error::NotExecutable),
        };
        if u16_at(bytes, 18) != MACHINE_X86_64 {
            return Err(Error::WrongMachine);
        }
        let phoff = u64_at(bytes, 32);
        let phnum = u16_at(bytes, 56);
        if usize::from(u16_at(bytes, 54)) != PROGRAM_HEADER_LEN {
            return Err(Error::BadProgramHeaders);
        }
        let table_end = usize::try_from(phoff)
            .ok()
            .and_then(|start| start.checked_add(usize::from(phnum) * PROGRAM_HEADER_LEN));
        if table_end.is_none_or(|end| end > bytes.len()) {
            return Err(Error::BadProgramHeaders);
        }

        let elf = Self {
            bytes,
            kind,
            entry: u64_at(bytes, 24),
            phoff,
            phnum,
        };
        for (index, header) in elf.program_headers().enumerate() {
            if !elf.segment_is_valid(&header) {
                return Err(Error::BadSegment { index });
            }
        }
        Ok(elf)
    }

    fn segment_is_valid(&self, header: &ProgramHeader) -> bool {
        let in_file = header
            .offset
            .checked_add(header.file_size)
            .is_some_and(|end| end <= self.bytes.len() as u64);
        if header.kind != PT_LOAD {
            // Segmen lain hanya perlu isinya ada di file.
            return in_file || header.file_size == 0;
        }
        let aligned = header.align <= 1
            || (header.align.is_power_of_two()
                && header.vaddr % header.align == header.offset % header.align);
        in_file
            && header.file_size <= header.mem_size
            && header.vaddr.checked_add(header.mem_size).is_some()
            && aligned
    }

    /// Semua program header, sesuai urutan di file.
    pub fn program_headers(&self) -> impl Iterator<Item = ProgramHeader> + 'a {
        let bytes = self.bytes;
        let start = self.phoff as usize;
        (0..usize::from(self.phnum)).map(move |i| {
            let h = &bytes[start + i * PROGRAM_HEADER_LEN..][..PROGRAM_HEADER_LEN];
            ProgramHeader {
                kind: u32_at(h, 0),
                flags: u32_at(h, 4),
                offset: u64_at(h, 8),
                vaddr: u64_at(h, 16),
                file_size: u64_at(h, 32),
                mem_size: u64_at(h, 40),
                align: u64_at(h, 48),
            }
        })
    }

    /// Segmen `PT_LOAD` yang harus dipetakan.
    pub fn load_segments(&self) -> impl Iterator<Item = ProgramHeader> + 'a {
        self.program_headers().filter(|h| h.kind == PT_LOAD)
    }

    /// Isi segmen di file (`file_size` byte).
    pub fn data(&self, header: &ProgramHeader) -> &'a [u8] {
        &self.bytes[header.offset as usize..][..header.file_size as usize]
    }

    /// Path dynamic linker (`PT_INTERP`), tanpa NUL di akhir.
    pub fn interpreter(&self) -> Option<&'a [u8]> {
        let header = self.program_headers().find(|h| h.kind == PT_INTERP)?;
        let data = self.data(&header);
        Some(data.strip_suffix(&[0]).unwrap_or(data))
    }

    /// Alamat tabel program header di memori, untuk `AT_PHDR`: dari
    /// `PT_PHDR` jika ada, atau dari segmen `PT_LOAD` yang memuatnya.
    pub fn phdr_address(&self) -> Option<u64> {
        if let Some(header) = self.program_headers().find(|h| h.kind == PT_PHDR) {
            return Some(header.vaddr);
        }
        self.load_segments()
            .find(|h| h.offset <= self.phoff && self.phoff < h.offset + h.file_size)
            .map(|h| h.vaddr + (self.phoff - h.offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Membuat file ELF kecil: header, program header, lalu isi segmen.
    fn build(kind: u16, machine: u16, segments: &[(u32, u32, u64, &[u8], u64)]) -> Vec<u8> {
        let phoff = HEADER_LEN as u64;
        let data_start = phoff + (segments.len() * PROGRAM_HEADER_LEN) as u64;
        let mut out = vec![0u8; HEADER_LEN];
        out[..4].copy_from_slice(b"\x7fELF");
        out[4] = 2;
        out[5] = 1;
        out[6] = 1;
        out[16..18].copy_from_slice(&kind.to_le_bytes());
        out[18..20].copy_from_slice(&machine.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[24..32].copy_from_slice(&0x40_1000u64.to_le_bytes());
        out[32..40].copy_from_slice(&phoff.to_le_bytes());
        out[52..54].copy_from_slice(&(HEADER_LEN as u16).to_le_bytes());
        out[54..56].copy_from_slice(&(PROGRAM_HEADER_LEN as u16).to_le_bytes());
        out[56..58].copy_from_slice(&(segments.len() as u16).to_le_bytes());

        let mut offset = data_start;
        let mut payload = Vec::new();
        for &(kind, flags, vaddr, data, mem_size) in segments {
            let mut h = vec![0u8; PROGRAM_HEADER_LEN];
            h[0..4].copy_from_slice(&kind.to_le_bytes());
            h[4..8].copy_from_slice(&flags.to_le_bytes());
            h[8..16].copy_from_slice(&offset.to_le_bytes());
            h[16..24].copy_from_slice(&vaddr.to_le_bytes());
            h[24..32].copy_from_slice(&vaddr.to_le_bytes());
            h[32..40].copy_from_slice(&(data.len() as u64).to_le_bytes());
            h[40..48].copy_from_slice(&mem_size.to_le_bytes());
            h[48..56].copy_from_slice(&1u64.to_le_bytes());
            out.extend_from_slice(&h);
            payload.extend_from_slice(data);
            offset += data.len() as u64;
        }
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn static_executable_is_parsed() {
        let bytes = build(
            2,
            MACHINE_X86_64,
            &[
                (PT_LOAD, PF_R | PF_X, 0x40_1000, b"\x0f\x05", 2),
                (PT_LOAD, PF_R | PF_W, 0x40_2000, b"data", 0x100),
                (PT_GNU_STACK, PF_R | PF_W, 0, b"", 0),
            ],
        );
        let elf = Elf::parse(&bytes).unwrap();
        assert_eq!(elf.kind, Kind::Executable);
        assert_eq!(elf.entry, 0x40_1000);
        let loads: Vec<_> = elf.load_segments().collect();
        assert_eq!(loads.len(), 2);
        assert!(loads[0].executable() && !loads[0].writable());
        assert!(loads[1].writable() && loads[1].readable());
        assert_eq!(elf.data(&loads[0]), b"\x0f\x05");
        assert_eq!(elf.data(&loads[1]), b"data");
        assert_eq!(loads[1].end(), 0x40_2100);
        assert_eq!(elf.interpreter(), None);
        assert_eq!(elf.phdr_address(), None, "headers are not inside a segment");
    }

    #[test]
    fn interpreter_and_phdr_are_found() {
        let bytes = build(
            3,
            MACHINE_X86_64,
            &[
                (PT_PHDR, PF_R, 0x40, b"", 0),
                (PT_INTERP, PF_R, 0, b"/lib/ld-musl-x86_64.so.1\0", 25),
            ],
        );
        let elf = Elf::parse(&bytes).unwrap();
        assert_eq!(elf.kind, Kind::Dynamic);
        assert_eq!(elf.interpreter(), Some(&b"/lib/ld-musl-x86_64.so.1"[..]));
        assert_eq!(elf.phdr_address(), Some(0x40));
    }

    #[test]
    fn malformed_files_are_rejected() {
        let good = build(2, MACHINE_X86_64, &[(PT_LOAD, PF_R, 0x40_0000, b"abc", 3)]);
        assert!(Elf::parse(&good).is_ok());

        assert_eq!(Elf::parse(&good[..20]).err(), Some(Error::TooShort));
        let mut bad = good.clone();
        bad[0] = 0;
        assert_eq!(Elf::parse(&bad).err(), Some(Error::BadMagic));
        let mut bad = good.clone();
        bad[4] = 1;
        assert_eq!(Elf::parse(&bad).err(), Some(Error::NotElf64));
        assert_eq!(
            Elf::parse(&build(1, MACHINE_X86_64, &[])).err(),
            Some(Error::NotExecutable)
        );
        assert_eq!(
            Elf::parse(&build(2, 3, &[])).err(),
            Some(Error::WrongMachine)
        );

        // Tabel program header melewati akhir file.
        let mut bad = good.clone();
        bad[56..58].copy_from_slice(&1000u16.to_le_bytes());
        assert_eq!(Elf::parse(&bad).err(), Some(Error::BadProgramHeaders));

        // Segmen lebih besar di file daripada di memori.
        let bad = build(2, MACHINE_X86_64, &[(PT_LOAD, PF_R, 0x40_0000, b"abc", 2)]);
        assert_eq!(Elf::parse(&bad).err(), Some(Error::BadSegment { index: 0 }));

        // Isi segmen di luar file.
        let mut bad = good.clone();
        let file_size_at = HEADER_LEN + 32;
        bad[file_size_at..file_size_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert_eq!(Elf::parse(&bad).err(), Some(Error::BadSegment { index: 0 }));

        // Alamat akhir overflow.
        let bad = build(2, MACHINE_X86_64, &[(PT_LOAD, PF_R, u64::MAX - 1, b"", 16)]);
        assert_eq!(Elf::parse(&bad).err(), Some(Error::BadSegment { index: 0 }));
    }
}

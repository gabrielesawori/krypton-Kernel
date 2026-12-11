//! Parser tabel ACPI.
//!
//! Firmware menjelaskan hardware platform lewat tabel ACPI di memori fisik.
//! Crate ini menelusuri tabel-tabel itu, mulai dari RSDP, lalu RSDT atau
//! XSDT, sampai tabel yang dibutuhkan kernel:
//! - **MADT** (`APIC`): daftar CPU, I/O APIC, dan pemetaan IRQ ISA ke GSI;
//! - **HPET** (`HPET`): alamat High Precision Event Timer.
//!
//! Crate ini tidak memetakan memori sendiri. Kernel menyediakan akses lewat
//! [`PhysicalMemory`], sehingga semua parser bisa diuji di host dengan tabel
//! buatan. Tabel dibaca per byte (little-endian), tidak pernah lewat cast ke
//! struct, karena firmware tidak menjamin perataan.
//!
//! Bytecode AML (DSDT/SSDT) belum ditangani; itu menyusul bersama manajemen
//! daya.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod hpet;
mod madt;

use alloc::vec::Vec;
use core::fmt;

pub use hpet::Hpet;
pub use madt::{
    InterruptOverride, IoApic, LocalApicNmi, Madt, NmiSource, Polarity, Processor, Trigger,
};

/// Akses baca ke memori fisik tempat tabel ACPI berada.
pub trait PhysicalMemory {
    /// `len` byte mulai dari alamat fisik `phys`, atau `None` jika rentang
    /// itu tidak bisa dibaca.
    fn read(&self, phys: u64, len: usize) -> Option<&[u8]>;
}

/// Tanda tangan empat huruf sebuah tabel, misalnya `APIC` untuk MADT.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Signature(pub [u8; 4]);

impl Signature {
    pub const MADT: Self = Self(*b"APIC");
    pub const HPET: Self = Self(*b"HPET");
    pub const RSDT: Self = Self(*b"RSDT");
    pub const XSDT: Self = Self(*b"XSDT");
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &byte in &self.0 {
            let c = if byte.is_ascii_graphic() {
                byte as char
            } else {
                '?'
            };
            write!(f, "{c}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\"{self}\"")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Rentang memori fisik tidak bisa dibaca.
    Unreadable { address: u64 },
    /// RSDP tidak diawali `"RSD PTR "`.
    BadRsdp { address: u64 },
    /// Jumlah byte tabel (modulo 256) bukan nol.
    BadChecksum { signature: Signature, address: u64 },
    /// Tanda tangan tabel tidak sesuai harapan.
    UnexpectedSignature {
        expected: Signature,
        found: Signature,
        address: u64,
    },
    /// Panjang tabel atau entrinya tidak masuk akal.
    Malformed { signature: Signature, address: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { address } => write!(f, "cannot read memory at {address:#x}"),
            Self::BadRsdp { address } => write!(f, "no RSDP signature at {address:#x}"),
            Self::BadChecksum { signature, address } => {
                write!(f, "{signature} table at {address:#x} has a bad checksum")
            }
            Self::UnexpectedSignature {
                expected,
                found,
                address,
            } => write!(
                f,
                "expected {expected} table at {address:#x}, found {found}"
            ),
            Self::Malformed { signature, address } => {
                write!(f, "{signature} table at {address:#x} is malformed")
            }
        }
    }
}

const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";
const RSDP_V1_LEN: usize = 20;
const RSDP_V2_LEN: usize = 36;
/// Panjang header setiap tabel sistem (SDT).
pub const HEADER_LEN: usize = 36;

/// Membaca integer little-endian di `offset`. Pemanggil sudah memastikan
/// panjang `bytes` cukup.
fn le<const N: usize>(bytes: &[u8], offset: usize) -> [u8; N] {
    bytes[offset..offset + N].try_into().unwrap()
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(le(bytes, offset))
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(le(bytes, offset))
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(le(bytes, offset))
}

fn checksum_ok(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, &b| sum.wrapping_add(b)) == 0
}

/// Satu tabel sistem yang sudah divalidasi (panjang dan checksum).
#[derive(Clone, Copy, Debug)]
pub struct Table<'a> {
    pub address: u64,
    pub signature: Signature,
    pub revision: u8,
    /// Seluruh isi tabel, termasuk header.
    pub bytes: &'a [u8],
}

/// Daftar tabel ACPI yang ditemukan lewat RSDP.
pub struct Tables<'m, M: PhysicalMemory> {
    memory: &'m M,
    /// Revisi RSDP: 0 untuk ACPI 1.0, 2 atau lebih untuk ACPI 2.0+.
    pub revision: u8,
    pub oem_id: [u8; 6],
    /// Alamat fisik semua tabel yang terdaftar di RSDT/XSDT.
    addresses: Vec<u64>,
}

impl<'m, M: PhysicalMemory> Tables<'m, M> {
    /// Membaca RSDP di alamat fisik `rsdp`, lalu daftar tabel di XSDT (ACPI
    /// 2.0+) atau RSDT (ACPI 1.0).
    pub fn new(memory: &'m M, rsdp: u64) -> Result<Self, Error> {
        let v1 = memory
            .read(rsdp, RSDP_V1_LEN)
            .ok_or(Error::Unreadable { address: rsdp })?;
        if &v1[..8] != RSDP_SIGNATURE {
            return Err(Error::BadRsdp { address: rsdp });
        }
        let rsdp_signature = Signature(*b"RSDP");
        if !checksum_ok(v1) {
            return Err(Error::BadChecksum {
                signature: rsdp_signature,
                address: rsdp,
            });
        }
        let revision = v1[15];
        let oem_id = le(v1, 9);
        let rsdt = u64::from(u32_at(v1, 16));

        let xsdt = if revision >= 2 {
            let v2 = memory
                .read(rsdp, RSDP_V2_LEN)
                .ok_or(Error::Unreadable { address: rsdp })?;
            if !checksum_ok(v2) {
                return Err(Error::BadChecksum {
                    signature: rsdp_signature,
                    address: rsdp,
                });
            }
            Some(u64_at(v2, 24)).filter(|&address| address != 0)
        } else {
            None
        };

        let mut tables = Self {
            memory,
            revision,
            oem_id,
            addresses: Vec::new(),
        };
        let (root, entry_len) = match xsdt {
            Some(xsdt) => (tables.table_at(xsdt, Some(Signature::XSDT))?, 8),
            None => (tables.table_at(rsdt, Some(Signature::RSDT))?, 4),
        };
        let entries = &root.bytes[HEADER_LEN..];
        if !entries.len().is_multiple_of(entry_len) {
            return Err(Error::Malformed {
                signature: root.signature,
                address: root.address,
            });
        }
        tables.addresses = entries
            .chunks_exact(entry_len)
            .map(|entry| match entry_len {
                8 => u64_at(entry, 0),
                _ => u64::from(u32_at(entry, 0)),
            })
            .filter(|&address| address != 0)
            .collect();
        Ok(tables)
    }

    /// Membaca dan memvalidasi tabel di `address`.
    pub fn table_at(&self, address: u64, expected: Option<Signature>) -> Result<Table<'m>, Error> {
        let header = self
            .memory
            .read(address, HEADER_LEN)
            .ok_or(Error::Unreadable { address })?;
        let signature = Signature(le(header, 0));
        if let Some(expected) = expected
            && expected != signature
        {
            return Err(Error::UnexpectedSignature {
                expected,
                found: signature,
                address,
            });
        }
        let length = u32_at(header, 4) as usize;
        if length < HEADER_LEN {
            return Err(Error::Malformed { signature, address });
        }
        let bytes = self
            .memory
            .read(address, length)
            .ok_or(Error::Unreadable { address })?;
        if !checksum_ok(bytes) {
            return Err(Error::BadChecksum { signature, address });
        }
        Ok(Table {
            address,
            signature,
            revision: header[8],
            bytes,
        })
    }

    /// Tanda tangan semua tabel yang terdaftar, untuk log.
    pub fn signatures(&self) -> impl Iterator<Item = Result<Signature, Error>> + '_ {
        self.addresses.iter().map(|&address| {
            let header = self
                .memory
                .read(address, 4)
                .ok_or(Error::Unreadable { address })?;
            Ok(Signature(le(header, 0)))
        })
    }

    /// Tabel pertama dengan tanda tangan `signature`, jika ada.
    pub fn find(&self, signature: Signature) -> Result<Option<Table<'m>>, Error> {
        for &address in &self.addresses {
            let header = self
                .memory
                .read(address, 4)
                .ok_or(Error::Unreadable { address })?;
            if header == signature.0 {
                return self.table_at(address, Some(signature)).map(Some);
            }
        }
        Ok(None)
    }

    pub fn madt(&self) -> Result<Option<Madt>, Error> {
        self.find(Signature::MADT)?.map(Madt::parse).transpose()
    }

    pub fn hpet(&self) -> Result<Option<Hpet>, Error> {
        self.find(Signature::HPET)?.map(Hpet::parse).transpose()
    }
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::collections::BTreeMap;

    use super::*;

    /// Memori fisik palsu: beberapa region di alamat tertentu.
    #[derive(Default)]
    pub struct FakeMemory {
        regions: BTreeMap<u64, Vec<u8>>,
    }

    impl FakeMemory {
        pub fn insert(&mut self, address: u64, bytes: Vec<u8>) {
            self.regions.insert(address, bytes);
        }
    }

    impl PhysicalMemory for FakeMemory {
        fn read(&self, phys: u64, len: usize) -> Option<&[u8]> {
            let (&start, bytes) = self.regions.range(..=phys).next_back()?;
            let offset = usize::try_from(phys - start).ok()?;
            bytes.get(offset..offset.checked_add(len)?)
        }
    }

    /// Memperbaiki byte checksum di `offset` supaya jumlah `bytes` nol.
    pub fn fix_checksum(bytes: &mut [u8], offset: usize) {
        bytes[offset] = 0;
        let sum = bytes.iter().fold(0u8, |sum, &b| sum.wrapping_add(b));
        bytes[offset] = sum.wrapping_neg();
    }

    /// Tabel lengkap: header standar diikuti `body`.
    pub fn table(signature: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(signature);
        bytes.extend_from_slice(&((HEADER_LEN + body.len()) as u32).to_le_bytes());
        bytes.push(1); // revision
        bytes.push(0); // checksum
        bytes.extend_from_slice(b"KRYPTN");
        bytes.extend_from_slice(b"TESTTABL");
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(b"KRYP");
        bytes.extend_from_slice(&1u32.to_le_bytes());
        assert_eq!(bytes.len(), HEADER_LEN);
        bytes.extend_from_slice(body);
        fix_checksum(&mut bytes, 9);
        bytes
    }

    pub fn rsdp_v2(xsdt: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RSDP_SIGNATURE);
        bytes.push(0); // checksum v1
        bytes.extend_from_slice(b"KRYPTN");
        bytes.push(2); // revision
        bytes.extend_from_slice(&0u32.to_le_bytes()); // RSDT
        bytes.extend_from_slice(&(RSDP_V2_LEN as u32).to_le_bytes());
        bytes.extend_from_slice(&xsdt.to_le_bytes());
        bytes.push(0); // checksum v2
        bytes.extend_from_slice(&[0; 3]);
        fix_checksum(&mut bytes[..RSDP_V1_LEN], 8);
        fix_checksum(&mut bytes, 32);
        bytes
    }

    pub fn rsdp_v1(rsdt: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(RSDP_SIGNATURE);
        bytes.push(0);
        bytes.extend_from_slice(b"KRYPTN");
        bytes.push(0);
        bytes.extend_from_slice(&rsdt.to_le_bytes());
        fix_checksum(&mut bytes, 8);
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::*;
    use super::*;

    const RSDP: u64 = 0xe_0000;
    const ROOT: u64 = 0x1000_0000;
    const FACP: u64 = 0x1000_1000;
    const HPET: u64 = 0x1000_2000;

    fn hpet_body() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0x8086_a201u32.to_le_bytes()); // block id
        body.extend_from_slice(&[0, 64, 0, 0]); // GAS: memory, 64 bit
        body.extend_from_slice(&0xfed0_0000u64.to_le_bytes());
        body.push(0); // HPET number
        body.extend_from_slice(&0x80u16.to_le_bytes()); // minimum tick
        body.push(0); // page protection
        body
    }

    fn memory_with_xsdt() -> FakeMemory {
        let mut memory = FakeMemory::default();
        memory.insert(RSDP, rsdp_v2(ROOT));
        let mut entries = Vec::new();
        for address in [FACP, HPET] {
            entries.extend_from_slice(&address.to_le_bytes());
        }
        memory.insert(ROOT, table(b"XSDT", &entries));
        memory.insert(FACP, table(b"FACP", &[0; 8]));
        memory.insert(HPET, table(b"HPET", &hpet_body()));
        memory
    }

    #[test]
    fn xsdt_lists_tables_and_find_validates_them() {
        let memory = memory_with_xsdt();
        let tables = Tables::new(&memory, RSDP).unwrap();
        assert_eq!(tables.revision, 2);
        assert_eq!(&tables.oem_id, b"KRYPTN");
        let signatures: Vec<_> = tables.signatures().map(Result::unwrap).collect();
        assert_eq!(signatures, [Signature(*b"FACP"), Signature::HPET]);

        let hpet = tables.find(Signature::HPET).unwrap().unwrap();
        assert_eq!(hpet.address, HPET);
        assert_eq!(hpet.bytes.len(), HEADER_LEN + 20);
        assert!(tables.find(Signature::MADT).unwrap().is_none());
        assert!(tables.madt().unwrap().is_none());
    }

    #[test]
    fn acpi_1_uses_rsdt_with_32_bit_entries() {
        let mut memory = FakeMemory::default();
        memory.insert(RSDP, rsdp_v1(ROOT as u32));
        memory.insert(ROOT, table(b"RSDT", &(HPET as u32).to_le_bytes()));
        memory.insert(HPET, table(b"HPET", &hpet_body()));
        let tables = Tables::new(&memory, RSDP).unwrap();
        assert_eq!(tables.revision, 0);
        assert_eq!(tables.hpet().unwrap().unwrap().address, 0xfed0_0000);
    }

    #[test]
    fn bad_checksums_are_rejected() {
        let mut memory = memory_with_xsdt();
        let mut rsdp = rsdp_v2(ROOT);
        rsdp[30] ^= 1;
        memory.insert(RSDP, rsdp);
        assert!(matches!(
            Tables::new(&memory, RSDP),
            Err(Error::BadChecksum { .. })
        ));

        let mut memory = memory_with_xsdt();
        let mut hpet = table(b"HPET", &hpet_body());
        hpet[40] ^= 1;
        memory.insert(HPET, hpet);
        let tables = Tables::new(&memory, RSDP).unwrap();
        assert_eq!(
            tables.hpet().unwrap_err(),
            Error::BadChecksum {
                signature: Signature::HPET,
                address: HPET
            }
        );
    }

    #[test]
    fn wrong_signatures_and_unreadable_memory_are_errors() {
        let mut memory = memory_with_xsdt();
        memory.insert(RSDP, b"NOT RSDP and more padding....".to_vec());
        assert_eq!(
            Tables::new(&memory, RSDP).err(),
            Some(Error::BadRsdp { address: RSDP })
        );

        let mut memory = memory_with_xsdt();
        memory.insert(ROOT, table(b"RSDT", &[]));
        assert!(matches!(
            Tables::new(&memory, RSDP),
            Err(Error::UnexpectedSignature { .. })
        ));

        let memory = FakeMemory::default();
        assert_eq!(
            Tables::new(&memory, RSDP).err(),
            Some(Error::Unreadable { address: RSDP })
        );
    }

    #[test]
    fn truncated_root_table_is_malformed() {
        let mut memory = memory_with_xsdt();
        memory.insert(ROOT, table(b"XSDT", &[0; 12]));
        assert!(matches!(
            Tables::new(&memory, RSDP),
            Err(Error::Malformed { .. })
        ));
    }
}

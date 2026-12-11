//! Tabel HPET (High Precision Event Timer, tanda tangan `HPET`).

use crate::{Error, HEADER_LEN, Table, u16_at, u32_at, u64_at};

/// Ruang alamat Generic Address Structure: memori sistem.
const ADDRESS_SPACE_MEMORY: u8 = 0;
const TABLE_LEN: usize = HEADER_LEN + 20;

/// Lokasi dan kemampuan satu blok HPET.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hpet {
    /// Alamat fisik register MMIO.
    pub address: u64,
    pub number: u8,
    /// Jumlah comparator (timer) di blok ini.
    pub comparators: u8,
    /// Main counter selebar 64 bit (bukan 32 bit).
    pub counter_64bit: bool,
    pub legacy_replacement: bool,
    pub pci_vendor_id: u16,
    /// Periode minimum mode periodik, dalam detak counter.
    pub minimum_tick: u16,
}

impl Hpet {
    pub fn parse(table: Table<'_>) -> Result<Self, Error> {
        let bytes = table.bytes;
        let malformed = Error::Malformed {
            signature: table.signature,
            address: table.address,
        };
        // Register HPET selalu MMIO; ruang alamat lain (I/O port) tidak sah.
        if bytes.len() < TABLE_LEN || bytes[HEADER_LEN + 4] != ADDRESS_SPACE_MEMORY {
            return Err(malformed);
        }
        let block_id = u32_at(bytes, HEADER_LEN);
        Ok(Self {
            address: u64_at(bytes, HEADER_LEN + 8),
            number: bytes[HEADER_LEN + 16],
            comparators: ((block_id >> 8) & 0x1f) as u8 + 1,
            counter_64bit: block_id & (1 << 13) != 0,
            legacy_replacement: block_id & (1 << 15) != 0,
            pci_vendor_id: (block_id >> 16) as u16,
            minimum_tick: u16_at(bytes, HEADER_LEN + 17),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{FakeMemory, rsdp_v2, table};
    use crate::{Signature, Tables};

    fn parse(body: &[u8]) -> Result<Option<Hpet>, Error> {
        let mut memory = FakeMemory::default();
        memory.insert(0x1000, rsdp_v2(0x2000));
        memory.insert(0x2000, table(b"XSDT", &0x3000u64.to_le_bytes()));
        memory.insert(0x3000, table(b"HPET", body));
        Tables::new(&memory, 0x1000)?.hpet()
    }

    fn body(address_space: u8) -> Vec<u8> {
        let mut body = Vec::new();
        // Intel (0x8086), legacy replacement, 64 bit, 3 comparator.
        body.extend_from_slice(&0x8086_a201u32.to_le_bytes());
        body.extend_from_slice(&[address_space, 64, 0, 0]);
        body.extend_from_slice(&0xfed0_0000u64.to_le_bytes());
        body.push(0);
        body.extend_from_slice(&0x80u16.to_le_bytes());
        body.push(0);
        body
    }

    #[test]
    fn hpet_table_is_decoded() {
        assert_eq!(
            parse(&body(0)).unwrap(),
            Some(Hpet {
                address: 0xfed0_0000,
                number: 0,
                comparators: 3,
                counter_64bit: true,
                legacy_replacement: true,
                pci_vendor_id: 0x8086,
                minimum_tick: 0x80,
            })
        );
    }

    #[test]
    fn hpet_outside_memory_space_or_truncated_is_malformed() {
        let malformed = Err(Error::Malformed {
            signature: Signature::HPET,
            address: 0x3000,
        });
        assert_eq!(parse(&body(1)), malformed);
        assert_eq!(parse(&body(0)[..12]), malformed);
    }
}

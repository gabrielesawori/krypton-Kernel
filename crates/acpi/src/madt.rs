//! MADT (Multiple APIC Description Table, tanda tangan `APIC`).

use alloc::vec::Vec;

use crate::{Error, HEADER_LEN, Table, u16_at, u32_at, u64_at};

/// Flag MADT: sistem juga punya PIC 8259 yang harus dimatikan.
const PCAT_COMPAT: u32 = 1 << 0;
/// Flag CPU: aktif dan bisa dipakai.
const PROCESSOR_ENABLED: u32 = 1 << 0;
/// Flag CPU: mati, tetapi bisa dinyalakan (hotplug).
const PROCESSOR_ONLINE_CAPABLE: u32 = 1 << 1;
/// UID prosesor yang berarti "semua prosesor" di entri NMI.
const ALL_PROCESSORS_8: u8 = 0xff;
const ALL_PROCESSORS_32: u32 = 0xffff_ffff;

/// Polaritas sinyal interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polarity {
    /// Mengikuti standar bus (ISA: aktif tinggi).
    Conforming,
    ActiveHigh,
    ActiveLow,
}

/// Jenis pemicu interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// Mengikuti standar bus (ISA: edge).
    Conforming,
    Edge,
    Level,
}

/// Mendekode flag MPS INTI (polaritas di bit 0–1, pemicu di bit 2–3).
fn inti_flags(flags: u16) -> (Polarity, Trigger) {
    let polarity = match flags & 0b11 {
        0b01 => Polarity::ActiveHigh,
        0b11 => Polarity::ActiveLow,
        _ => Polarity::Conforming,
    };
    let trigger = match (flags >> 2) & 0b11 {
        0b01 => Trigger::Edge,
        0b11 => Trigger::Level,
        _ => Trigger::Conforming,
    };
    (polarity, trigger)
}

/// Satu CPU (local APIC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Processor {
    /// UID prosesor ACPI, dipakai entri NMI untuk merujuk CPU ini.
    pub uid: u32,
    pub apic_id: u32,
    pub enabled: bool,
    pub online_capable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoApic {
    pub id: u8,
    pub address: u32,
    /// GSI pertama yang dilayani I/O APIC ini.
    pub gsi_base: u32,
}

/// IRQ ISA yang tersambung ke GSI lain atau dengan sinyal yang berbeda dari
/// standar ISA. Contoh umum: IRQ 0 (PIT) tersambung ke GSI 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InterruptOverride {
    pub source: u8,
    pub gsi: u32,
    pub polarity: Polarity,
    pub trigger: Trigger,
}

/// GSI yang harus diperlakukan sebagai NMI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NmiSource {
    pub gsi: u32,
    pub polarity: Polarity,
    pub trigger: Trigger,
}

/// Kaki LINT local APIC yang tersambung ke NMI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalApicNmi {
    /// UID prosesor, atau `None` untuk semua prosesor.
    pub processor_uid: Option<u32>,
    pub lint: u8,
    pub polarity: Polarity,
    pub trigger: Trigger,
}

impl LocalApicNmi {
    pub fn applies_to(&self, uid: u32) -> bool {
        self.processor_uid.is_none_or(|target| target == uid)
    }
}

/// Isi MADT yang dipakai kernel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Madt {
    /// Alamat fisik MMIO local APIC (xAPIC), sudah memperhitungkan entri
    /// override 64 bit.
    pub local_apic_address: u64,
    pub has_legacy_pics: bool,
    pub processors: Vec<Processor>,
    pub io_apics: Vec<IoApic>,
    pub overrides: Vec<InterruptOverride>,
    pub nmi_sources: Vec<NmiSource>,
    pub local_apic_nmis: Vec<LocalApicNmi>,
}

impl Madt {
    /// Mengurai MADT dari tabel yang sudah divalidasi.
    pub fn parse(table: Table<'_>) -> Result<Self, Error> {
        let malformed = Error::Malformed {
            signature: table.signature,
            address: table.address,
        };
        let bytes = table.bytes;
        if bytes.len() < HEADER_LEN + 8 {
            return Err(malformed);
        }
        let mut madt = Self {
            local_apic_address: u64::from(u32_at(bytes, HEADER_LEN)),
            has_legacy_pics: u32_at(bytes, HEADER_LEN + 4) & PCAT_COMPAT != 0,
            ..Self::default()
        };

        let mut offset = HEADER_LEN + 8;
        while offset < bytes.len() {
            let header = bytes.get(offset..offset + 2).ok_or(malformed)?;
            let (kind, len) = (header[0], usize::from(header[1]));
            let entry = bytes
                .get(offset..offset + len)
                .filter(|_| len >= 2)
                .ok_or(malformed)?;
            madt.parse_entry(kind, entry).ok_or(malformed)?;
            offset += len;
        }
        Ok(madt)
    }

    /// Mengurai satu entri. `None` jika entri terlalu pendek untuk jenisnya.
    /// Jenis yang tidak dikenal dilewati.
    fn parse_entry(&mut self, kind: u8, entry: &[u8]) -> Option<()> {
        let need = |len: usize| (entry.len() >= len).then_some(());
        match kind {
            0 => {
                need(8)?;
                let flags = u32_at(entry, 4);
                self.processors.push(Processor {
                    uid: u32::from(entry[2]),
                    apic_id: u32::from(entry[3]),
                    enabled: flags & PROCESSOR_ENABLED != 0,
                    online_capable: flags & PROCESSOR_ONLINE_CAPABLE != 0,
                });
            }
            1 => {
                need(12)?;
                self.io_apics.push(IoApic {
                    id: entry[2],
                    address: u32_at(entry, 4),
                    gsi_base: u32_at(entry, 8),
                });
            }
            2 => {
                need(10)?;
                let (polarity, trigger) = inti_flags(u16_at(entry, 8));
                self.overrides.push(InterruptOverride {
                    source: entry[3],
                    gsi: u32_at(entry, 4),
                    polarity,
                    trigger,
                });
            }
            3 => {
                need(8)?;
                let (polarity, trigger) = inti_flags(u16_at(entry, 2));
                self.nmi_sources.push(NmiSource {
                    gsi: u32_at(entry, 4),
                    polarity,
                    trigger,
                });
            }
            4 => {
                need(6)?;
                let (polarity, trigger) = inti_flags(u16_at(entry, 3));
                self.local_apic_nmis.push(LocalApicNmi {
                    processor_uid: (entry[2] != ALL_PROCESSORS_8).then_some(u32::from(entry[2])),
                    lint: entry[5],
                    polarity,
                    trigger,
                });
            }
            5 => {
                need(12)?;
                self.local_apic_address = u64_at(entry, 4);
            }
            9 => {
                need(16)?;
                let flags = u32_at(entry, 8);
                self.processors.push(Processor {
                    uid: u32_at(entry, 12),
                    apic_id: u32_at(entry, 4),
                    enabled: flags & PROCESSOR_ENABLED != 0,
                    online_capable: flags & PROCESSOR_ONLINE_CAPABLE != 0,
                });
            }
            0xa => {
                need(12)?;
                let (polarity, trigger) = inti_flags(u16_at(entry, 2));
                let uid = u32_at(entry, 4);
                self.local_apic_nmis.push(LocalApicNmi {
                    processor_uid: (uid != ALL_PROCESSORS_32).then_some(uid),
                    lint: entry[8],
                    polarity,
                    trigger,
                });
            }
            _ => {}
        }
        Some(())
    }

    /// Override untuk IRQ ISA `irq`, jika ada.
    pub fn isa_override(&self, irq: u8) -> Option<&InterruptOverride> {
        self.overrides.iter().find(|o| o.source == irq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{FakeMemory, rsdp_v2, table};
    use crate::{Signature, Tables};

    fn madt_bytes() -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&0xfee0_0000u32.to_le_bytes());
        body.extend_from_slice(&PCAT_COMPAT.to_le_bytes());
        // CPU 0 dan 1 aktif, CPU 2 bisa di-hotplug.
        for (uid, apic, flags) in [(0u8, 0u8, 1u32), (1, 2, 1), (2, 4, 2)] {
            body.extend_from_slice(&[0, 8, uid, apic]);
            body.extend_from_slice(&flags.to_le_bytes());
        }
        // I/O APIC id 0 di 0xfec00000, GSI 0.
        body.extend_from_slice(&[1, 12, 0, 0]);
        body.extend_from_slice(&0xfec0_0000u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        // IRQ 0 -> GSI 2; IRQ 9 -> GSI 9 level, aktif rendah.
        body.extend_from_slice(&[2, 10, 0, 0]);
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&0u16.to_le_bytes());
        body.extend_from_slice(&[2, 10, 0, 9]);
        body.extend_from_slice(&9u32.to_le_bytes());
        body.extend_from_slice(&0b1111u16.to_le_bytes());
        // NMI di LINT1 untuk semua CPU, edge, aktif tinggi.
        body.extend_from_slice(&[4, 6, 0xff]);
        body.extend_from_slice(&0b0101u16.to_le_bytes());
        body.push(1);
        // CPU x2APIC dengan ID besar.
        body.extend_from_slice(&[9, 16, 0, 0]);
        body.extend_from_slice(&300u32.to_le_bytes());
        body.extend_from_slice(&1u32.to_le_bytes());
        body.extend_from_slice(&7u32.to_le_bytes());
        // Jenis yang tidak dikenal dilewati.
        body.extend_from_slice(&[0x7f, 4, 0, 0]);
        table(b"APIC", &body)
    }

    fn parse(bytes: Vec<u8>) -> Result<Option<Madt>, Error> {
        let mut memory = FakeMemory::default();
        memory.insert(0x1000, rsdp_v2(0x2000));
        memory.insert(0x2000, table(b"XSDT", &0x3000u64.to_le_bytes()));
        memory.insert(0x3000, bytes);
        Tables::new(&memory, 0x1000)?.madt()
    }

    #[test]
    fn madt_entries_are_decoded() {
        let madt = parse(madt_bytes()).unwrap().unwrap();
        assert_eq!(madt.local_apic_address, 0xfee0_0000);
        assert!(madt.has_legacy_pics);

        let ids: Vec<_> = madt
            .processors
            .iter()
            .map(|p| (p.uid, p.apic_id, p.enabled))
            .collect();
        assert_eq!(
            ids,
            [(0, 0, true), (1, 2, true), (2, 4, false), (7, 300, true)]
        );
        assert!(madt.processors[2].online_capable);

        assert_eq!(
            madt.io_apics,
            [IoApic {
                id: 0,
                address: 0xfec0_0000,
                gsi_base: 0
            }]
        );
        assert_eq!(
            madt.isa_override(0),
            Some(&InterruptOverride {
                source: 0,
                gsi: 2,
                polarity: Polarity::Conforming,
                trigger: Trigger::Conforming,
            })
        );
        let sci = madt.isa_override(9).unwrap();
        assert_eq!(
            (sci.polarity, sci.trigger),
            (Polarity::ActiveLow, Trigger::Level)
        );
        assert_eq!(madt.isa_override(4), None);

        assert_eq!(madt.local_apic_nmis.len(), 1);
        let nmi = madt.local_apic_nmis[0];
        assert_eq!(
            (nmi.lint, nmi.polarity, nmi.trigger),
            (1, Polarity::ActiveHigh, Trigger::Edge)
        );
        assert!(nmi.applies_to(0) && nmi.applies_to(7));
    }

    #[test]
    fn local_apic_address_override_wins() {
        let mut bytes = madt_bytes();
        bytes.extend_from_slice(&[5, 12, 0, 0]);
        bytes.extend_from_slice(&0x1_0000_0000u64.to_le_bytes());
        let len = bytes.len() as u32;
        bytes[4..8].copy_from_slice(&len.to_le_bytes());
        crate::test_util::fix_checksum(&mut bytes, 9);
        assert_eq!(
            parse(bytes).unwrap().unwrap().local_apic_address,
            0x1_0000_0000
        );
    }

    #[test]
    fn entries_running_past_the_table_are_malformed() {
        for bad_entry in [[1u8, 40, 0, 0], [0, 0, 0, 0], [0, 4, 0, 0]] {
            let mut bytes = madt_bytes();
            bytes.extend_from_slice(&bad_entry);
            let len = bytes.len() as u32;
            bytes[4..8].copy_from_slice(&len.to_le_bytes());
            crate::test_util::fix_checksum(&mut bytes, 9);
            assert_eq!(
                parse(bytes),
                Err(Error::Malformed {
                    signature: Signature::MADT,
                    address: 0x3000
                }),
                "entry {bad_entry:?}"
            );
        }
    }
}

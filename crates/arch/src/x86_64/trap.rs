//! Trap frame dan klasifikasi exception x86_64.
//!
//! Setiap exception dan interrupt masuk lewat stub assembly (modul `entry`),
//! yang menyimpan semua register umum ke stack dalam bentuk [`TrapFrame`],
//! lalu memanggil handler kernel yang dipasang dengan
//! [`trap_handler!`](crate::trap_handler).

use core::fmt;
use core::mem::{offset_of, size_of};

/// Register CPU saat trap terjadi, persis seperti yang tersimpan di stack.
///
/// Urutannya dari alamat terendah. Mengubah urutan field berarti mengubah
/// assembly di `entry` juga; asersi di bawah memastikan keduanya cocok.
#[repr(C)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrapFrame {
    // Disimpan oleh `arch_trap_common`.
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    // Disimpan oleh stub per vektor.
    pub vector: u64,
    /// Kode error dari CPU, atau 0 untuk vektor tanpa kode error.
    pub error_code: u64,
    // Disimpan oleh CPU.
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const _: () = {
    assert!(size_of::<TrapFrame>() == 22 * 8);
    assert!(offset_of!(TrapFrame, rax) == 14 * 8);
    assert!(offset_of!(TrapFrame, vector) == 15 * 8);
    assert!(offset_of!(TrapFrame, error_code) == 16 * 8);
    assert!(offset_of!(TrapFrame, rip) == 17 * 8);
    assert!(offset_of!(TrapFrame, ss) == 21 * 8);
};

impl TrapFrame {
    /// Exception yang memicu trap ini, atau `None` untuk interrupt (vektor >= 32).
    pub fn exception(&self) -> Option<Exception> {
        u8::try_from(self.vector)
            .ok()
            .and_then(Exception::from_vector)
    }

    /// Apakah trap terjadi saat CPU menjalankan kode user (ring 3).
    pub fn from_user(&self) -> bool {
        self.cs & 3 == 3
    }
}

impl fmt::Display for TrapFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.exception() {
            Some(exception) => {
                write!(f, "{exception} (vector {})", self.vector)?;
                if exception.has_error_code() {
                    write!(f, ", error code {:#x}", self.error_code)?;
                }
            }
            None => write!(f, "interrupt (vector {})", self.vector)?,
        }
        let mode = if self.from_user() { "user" } else { "kernel" };
        writeln!(f, ", in {mode} mode")?;

        writeln!(
            f,
            "  rip {:#018x}  cs  {:#06x}  rflags {:#010x}",
            self.rip, self.cs, self.rflags
        )?;
        writeln!(f, "  rsp {:#018x}  ss  {:#06x}", self.rsp, self.ss)?;
        let registers = [
            ("rax", self.rax),
            ("rbx", self.rbx),
            ("rcx", self.rcx),
            ("rdx", self.rdx),
            ("rsi", self.rsi),
            ("rdi", self.rdi),
            ("rbp", self.rbp),
            ("r8 ", self.r8),
            ("r9 ", self.r9),
            ("r10", self.r10),
            ("r11", self.r11),
            ("r12", self.r12),
            ("r13", self.r13),
            ("r14", self.r14),
            ("r15", self.r15),
        ];
        for row in registers.chunks(3) {
            for (name, value) in row {
                write!(f, "  {name} {value:#018x}")?;
            }
            writeln!(f)?;
        }
        Ok(())
    }
}

/// Exception arsitektural x86_64 (vektor 0-31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    DivideError,
    Debug,
    NonMaskableInterrupt,
    Breakpoint,
    Overflow,
    BoundRangeExceeded,
    InvalidOpcode,
    DeviceNotAvailable,
    DoubleFault,
    CoprocessorSegmentOverrun,
    InvalidTss,
    SegmentNotPresent,
    StackSegmentFault,
    GeneralProtection,
    PageFault,
    X87FloatingPoint,
    AlignmentCheck,
    MachineCheck,
    SimdFloatingPoint,
    Virtualization,
    ControlProtection,
    HypervisorInjection,
    VmmCommunication,
    Security,
    /// Vektor yang dicadangkan Intel (15, 22-27, 31).
    Reserved(u8),
}

impl Exception {
    /// Exception untuk vektor 0-31, atau `None` untuk vektor interrupt.
    pub const fn from_vector(vector: u8) -> Option<Self> {
        Some(match vector {
            0 => Self::DivideError,
            1 => Self::Debug,
            2 => Self::NonMaskableInterrupt,
            3 => Self::Breakpoint,
            4 => Self::Overflow,
            5 => Self::BoundRangeExceeded,
            6 => Self::InvalidOpcode,
            7 => Self::DeviceNotAvailable,
            8 => Self::DoubleFault,
            9 => Self::CoprocessorSegmentOverrun,
            10 => Self::InvalidTss,
            11 => Self::SegmentNotPresent,
            12 => Self::StackSegmentFault,
            13 => Self::GeneralProtection,
            14 => Self::PageFault,
            16 => Self::X87FloatingPoint,
            17 => Self::AlignmentCheck,
            18 => Self::MachineCheck,
            19 => Self::SimdFloatingPoint,
            20 => Self::Virtualization,
            21 => Self::ControlProtection,
            28 => Self::HypervisorInjection,
            29 => Self::VmmCommunication,
            30 => Self::Security,
            15 | 22..=27 | 31 => Self::Reserved(vector),
            _ => return None,
        })
    }

    /// Apakah CPU mendorong kode error untuk exception ini.
    ///
    /// Harus cocok dengan daftar `TRAP_STUB_ERROR` di modul `entry`.
    pub const fn has_error_code(self) -> bool {
        matches!(
            self,
            Self::DoubleFault
                | Self::InvalidTss
                | Self::SegmentNotPresent
                | Self::StackSegmentFault
                | Self::GeneralProtection
                | Self::PageFault
                | Self::AlignmentCheck
                | Self::ControlProtection
                | Self::VmmCommunication
                | Self::Security
        )
    }

    /// Singkatan dan nama lengkap, seperti di manual Intel.
    const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::DivideError => ("#DE", "divide error"),
            Self::Debug => ("#DB", "debug"),
            Self::NonMaskableInterrupt => ("NMI", "non-maskable interrupt"),
            Self::Breakpoint => ("#BP", "breakpoint"),
            Self::Overflow => ("#OF", "overflow"),
            Self::BoundRangeExceeded => ("#BR", "bound range exceeded"),
            Self::InvalidOpcode => ("#UD", "invalid opcode"),
            Self::DeviceNotAvailable => ("#NM", "device not available"),
            Self::DoubleFault => ("#DF", "double fault"),
            Self::CoprocessorSegmentOverrun => ("#MF", "coprocessor segment overrun"),
            Self::InvalidTss => ("#TS", "invalid TSS"),
            Self::SegmentNotPresent => ("#NP", "segment not present"),
            Self::StackSegmentFault => ("#SS", "stack-segment fault"),
            Self::GeneralProtection => ("#GP", "general protection fault"),
            Self::PageFault => ("#PF", "page fault"),
            Self::X87FloatingPoint => ("#MF", "x87 floating-point error"),
            Self::AlignmentCheck => ("#AC", "alignment check"),
            Self::MachineCheck => ("#MC", "machine check"),
            Self::SimdFloatingPoint => ("#XM", "SIMD floating-point exception"),
            Self::Virtualization => ("#VE", "virtualization exception"),
            Self::ControlProtection => ("#CP", "control protection exception"),
            Self::HypervisorInjection => ("#HV", "hypervisor injection exception"),
            Self::VmmCommunication => ("#VC", "VMM communication exception"),
            Self::Security => ("#SX", "security exception"),
            Self::Reserved(_) => ("-", "reserved exception"),
        }
    }
}

impl fmt::Display for Exception {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (mnemonic, name) = self.names();
        write!(f, "{name} ({mnemonic})")
    }
}

/// Kode error page fault, didekode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageFaultError(u64);

impl PageFaultError {
    pub const fn new(code: u64) -> Self {
        Self(code)
    }

    const fn bit(self, n: u32) -> bool {
        self.0 & (1 << n) != 0
    }

    /// `true`: pelanggaran proteksi di halaman yang ada; `false`: halaman tidak ada.
    pub const fn protection_violation(self) -> bool {
        self.bit(0)
    }

    pub const fn write(self) -> bool {
        self.bit(1)
    }

    pub const fn user(self) -> bool {
        self.bit(2)
    }

    pub const fn reserved_bit(self) -> bool {
        self.bit(3)
    }

    pub const fn instruction_fetch(self) -> bool {
        self.bit(4)
    }

    pub const fn protection_key(self) -> bool {
        self.bit(5)
    }

    pub const fn shadow_stack(self) -> bool {
        self.bit(6)
    }
}

impl fmt::Display for PageFaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let access = if self.instruction_fetch() {
            "instruction fetch"
        } else if self.write() {
            "write"
        } else {
            "read"
        };
        let cause = if self.protection_violation() {
            "protection violation"
        } else {
            "page not present"
        };
        let mode = if self.user() { "user" } else { "kernel" };
        write!(f, "{access}, {cause}, {mode} mode")?;
        if self.reserved_bit() {
            f.write_str(", reserved bit set")?;
        }
        if self.protection_key() {
            f.write_str(", protection key")?;
        }
        if self.shadow_stack() {
            f.write_str(", shadow stack")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use std::format;
    use std::string::ToString;
    use std::vec::Vec;

    #[test]
    fn vectors_map_to_exceptions() {
        assert_eq!(Exception::from_vector(0), Some(Exception::DivideError));
        assert_eq!(Exception::from_vector(14), Some(Exception::PageFault));
        assert_eq!(Exception::from_vector(15), Some(Exception::Reserved(15)));
        assert_eq!(Exception::from_vector(31), Some(Exception::Reserved(31)));
        assert_eq!(Exception::from_vector(32), None);
        assert_eq!(Exception::from_vector(255), None);
    }

    #[test]
    fn error_code_vectors_match_intel_manual() {
        let with_error: Vec<u8> = (0..32)
            .filter(|&v| Exception::from_vector(v).is_some_and(Exception::has_error_code))
            .collect();
        assert_eq!(with_error, [8, 10, 11, 12, 13, 14, 17, 21, 29, 30]);
    }

    #[test]
    fn page_fault_error_is_decoded() {
        assert_eq!(
            PageFaultError::new(0).to_string(),
            "read, page not present, kernel mode"
        );
        assert_eq!(
            PageFaultError::new(0b111).to_string(),
            "write, protection violation, user mode"
        );
        assert_eq!(
            PageFaultError::new(0b1_0001).to_string(),
            "instruction fetch, protection violation, kernel mode"
        );
        assert_eq!(
            PageFaultError::new(0b1000).to_string(),
            "read, page not present, kernel mode, reserved bit set"
        );
    }

    #[test]
    fn trap_frame_display_names_exception_and_registers() {
        let frame = TrapFrame {
            vector: 13,
            error_code: 0x10,
            rip: 0x1234,
            cs: 0x08,
            rax: 0xabc,
            ..Default::default()
        };
        let text = frame.to_string();
        assert!(text.starts_with(
            "general protection fault (#GP) (vector 13), error code 0x10, in kernel mode\n"
        ));
        assert!(text.contains("rip 0x0000000000001234"));
        assert!(text.contains("rax 0x0000000000000abc"));
        assert!(text.contains("r15 0x0000000000000000"));

        let user = TrapFrame {
            vector: 40,
            cs: 0x23,
            ..Default::default()
        };
        assert!(format!("{user}").starts_with("interrupt (vector 40), in user mode\n"));
    }
}

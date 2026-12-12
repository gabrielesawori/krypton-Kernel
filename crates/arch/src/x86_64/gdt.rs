//! GDT (Global Descriptor Table) dan TSS (Task State Segment).
//!
//! Di mode 64-bit segmentasi hampir tidak dipakai, tetapi CPU tetap butuh:
//! - deskriptor kode dan data untuk ring 0 dan ring 3, yang menentukan level
//!   privilese kode yang sedang berjalan;
//! - TSS, yang menyimpan stack yang dimuat CPU saat masuk ke kernel: RSP0
//!   (saat trap datang dari ring 3) dan IST (untuk exception kritis).
//!
//! Urutan deskriptor mengikuti syarat `syscall`/`sysret` (dipakai mulai v0.3).
//! `sysret` memuat SS = STAR[63:48] + 8 dan CS = STAR[63:48] + 16, jadi
//! deskriptor data user harus tepat sebelum deskriptor kode user.
//!
//! Setiap CPU butuh TSS sendiri (stack-nya berbeda), dan karena `ltr`
//! menandai deskriptor TSS sebagai "busy", setiap CPU juga butuh GDT sendiri.
//! Keduanya dikumpulkan di [`CpuTables`].

use core::cell::UnsafeCell;
use core::mem::size_of;

use mm::{GuardedStack, VirtAddr};

#[cfg(target_os = "none")]
use core::arch::asm;

pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
pub const USER_DATA_SELECTOR: u16 = 0x18 | 3;
pub const USER_CODE_SELECTOR: u16 = 0x20 | 3;
pub const TSS_SELECTOR: u16 = 0x28;

// Byte akses deskriptor segmen.
/// Diset sejak awal supaya CPU tidak perlu menulis ke GDT saat segmen dimuat.
const ACCESSED: u8 = 1 << 0;
const READ_WRITE: u8 = 1 << 1;
const EXECUTABLE: u8 = 1 << 3;
const CODE_OR_DATA: u8 = 1 << 4;
const DPL_USER: u8 = 3 << 5;
const PRESENT: u8 = 1 << 7;

// Flag deskriptor segmen.
const FLAG_LONG_MODE: u8 = 1 << 1;
const FLAG_SIZE_32: u8 = 1 << 2;
const FLAG_GRANULARITY_4K: u8 = 1 << 3;

/// Tipe deskriptor sistem untuk TSS 64-bit yang tersedia (tidak busy).
const TYPE_TSS_AVAILABLE: u64 = 0x9;

/// Membuat deskriptor segmen kode/data dengan base 0 dan limit maksimum.
/// Di mode 64-bit CPU mengabaikan base dan limit, tetapi nilai ini mengikuti
/// konvensi yang juga dipakai Linux.
const fn segment(access: u8, flags: u8) -> u64 {
    0xffff | ((access as u64) << 40) | (0xf << 48) | ((flags as u64) << 52)
}

pub const KERNEL_CODE: u64 = segment(
    PRESENT | CODE_OR_DATA | EXECUTABLE | READ_WRITE | ACCESSED,
    FLAG_GRANULARITY_4K | FLAG_LONG_MODE,
);
pub const KERNEL_DATA: u64 = segment(
    PRESENT | CODE_OR_DATA | READ_WRITE | ACCESSED,
    FLAG_GRANULARITY_4K | FLAG_SIZE_32,
);
pub const USER_CODE: u64 = segment(
    PRESENT | DPL_USER | CODE_OR_DATA | EXECUTABLE | READ_WRITE | ACCESSED,
    FLAG_GRANULARITY_4K | FLAG_LONG_MODE,
);
pub const USER_DATA: u64 = segment(
    PRESENT | DPL_USER | CODE_OR_DATA | READ_WRITE | ACCESSED,
    FLAG_GRANULARITY_4K | FLAG_SIZE_32,
);

/// Membuat deskriptor TSS 64-bit. Ukurannya 16 byte, jadi menempati dua slot GDT.
const fn tss_descriptor(base: u64) -> [u64; 2] {
    let limit = (size_of::<Tss>() - 1) as u64;
    let low = (limit & 0xffff)
        | ((base & 0xff_ffff) << 16)
        | (TYPE_TSS_AVAILABLE << 40)
        | ((PRESENT as u64) << 40)
        | (((limit >> 16) & 0xf) << 48)
        | (((base >> 24) & 0xff) << 56);
    [low, base >> 32]
}

/// Task State Segment 64-bit.
#[repr(C, packed(4))]
pub struct Tss {
    _reserved0: u32,
    /// Stack yang dimuat CPU saat berpindah ke ring 0, 1, atau 2. Hanya RSP0 yang dipakai.
    pub privilege_stacks: [u64; 3],
    _reserved1: u64,
    /// Interrupt Stack Table: IST1 sampai IST7.
    pub interrupt_stacks: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    /// Offset bitmap izin port I/O. Diisi ukuran TSS, artinya tidak ada
    /// bitmap: semua akses port dari ring 3 ditolak.
    pub io_map_base: u16,
}

const _: () = assert!(size_of::<Tss>() == 104);

impl Tss {
    pub const fn new() -> Self {
        Self {
            _reserved0: 0,
            privilege_stacks: [0; 3],
            _reserved1: 0,
            interrupt_stacks: [0; 7],
            _reserved2: 0,
            _reserved3: 0,
            io_map_base: size_of::<Tss>() as u16,
        }
    }
}

impl Default for Tss {
    fn default() -> Self {
        Self::new()
    }
}

/// Global Descriptor Table milik satu CPU.
#[repr(C, align(16))]
pub struct Gdt([u64; 7]);

impl Gdt {
    pub fn new(tss: *const Tss) -> Self {
        let [tss_low, tss_high] = tss_descriptor(tss as u64);
        Self([
            0,
            KERNEL_CODE,
            KERNEL_DATA,
            USER_DATA,
            USER_CODE,
            tss_low,
            tss_high,
        ])
    }

    const fn empty() -> Self {
        Self([0; 7])
    }

    /// Memuat GDT ini, memuat ulang semua register segmen, lalu memuat TSS.
    ///
    /// # Safety
    ///
    /// GDT dan TSS yang ditunjuknya harus tetap ada di alamat yang sama
    /// selamanya, dan tidak boleh dimuat oleh CPU lain.
    #[cfg(target_os = "none")]
    unsafe fn load(&'static self) {
        let pointer = super::DescriptorTablePointer::new(self);
        // SAFETY: dijamin oleh pemanggil. Deskriptor di GDT ini valid, jadi
        // memuat ulang register segmen dan TR tidak memicu fault.
        unsafe {
            asm!("lgdt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags));
            // CS hanya bisa diganti lewat far jump/return. Label `2` dipakai
            // karena label 0/1 bisa dibaca LLVM sebagai bilangan biner.
            asm!(
                "push {selector}",
                "lea {target}, [rip + 2f]",
                "push {target}",
                "retfq",
                "2:",
                selector = in(reg) u64::from(KERNEL_CODE_SELECTOR),
                target = lateout(reg) _,
                options(preserves_flags),
            );
            asm!(
                "mov ds, {data:x}",
                "mov es, {data:x}",
                "mov ss, {data:x}",
                // Selektor FS/GS dari Limine menunjuk ke slot yang di GDT ini
                // berisi TSS, jadi diganti dengan selektor null.
                "mov fs, {null:x}",
                "mov gs, {null:x}",
                data = in(reg) KERNEL_DATA_SELECTOR,
                null = in(reg) 0u16,
                options(nostack, preserves_flags),
            );
            asm!("ltr {:x}", in(reg) TSS_SELECTOR, options(nostack, preserves_flags));
        }
    }
}

/// Ukuran setiap stack IST, tidak termasuk guard page.
const IST_STACK_SIZE: usize = 32 * 1024;

/// Slot IST (1-7) untuk exception kritis. Exception ini bisa datang saat
/// stack kernel penuh atau rusak, jadi masing-masing punya stack sendiri.
pub const IST_DOUBLE_FAULT: u8 = 1;
pub const IST_NMI: u8 = 2;
pub const IST_MACHINE_CHECK: u8 = 3;
const IST_COUNT: usize = 3;
const IST_NAMES: [&str; IST_COUNT] = ["double-fault stack", "NMI stack", "machine-check stack"];

/// GDT, TSS, dan stack IST milik satu CPU.
pub struct CpuTables {
    gdt: UnsafeCell<Gdt>,
    tss: UnsafeCell<Tss>,
    ist_stacks: [GuardedStack<IST_STACK_SIZE>; IST_COUNT],
}

// SAFETY: isi tabel hanya diubah oleh `load`, yang menurut kontraknya
// dipanggil sekali oleh CPU pemiliknya sebelum tabel dipakai. Setelah itu
// hanya hardware CPU tersebut yang membaca dan menulisnya.
unsafe impl Sync for CpuTables {}

impl CpuTables {
    pub const fn new() -> Self {
        Self {
            gdt: UnsafeCell::new(Gdt::empty()),
            tss: UnsafeCell::new(Tss::new()),
            ist_stacks: [
                GuardedStack::new(),
                GuardedStack::new(),
                GuardedStack::new(),
            ],
        }
    }

    /// Mengisi TSS dan GDT, lalu memuat keduanya ke CPU yang sedang berjalan.
    ///
    /// # Safety
    ///
    /// Dipanggil tepat sekali untuk setiap `CpuTables`, oleh CPU yang akan
    /// memakainya, dengan interrupt mati.
    #[cfg(target_os = "none")]
    pub unsafe fn load(&'static self) {
        let mut ist = [0; 7];
        for (slot, stack) in ist.iter_mut().zip(&self.ist_stacks) {
            *slot = stack.top().as_u64();
        }
        // SAFETY: dijamin oleh pemanggil: belum ada yang memakai tabel ini.
        // RSP0 diisi `enter_user` setiap kali CPU masuk user mode.
        unsafe { (*self.tss.get()).interrupt_stacks = ist };

        // SAFETY: sama seperti di atas.
        let gdt = unsafe { &mut *self.gdt.get() };
        *gdt = Gdt::new(self.tss.get());
        // SAFETY: GDT dan TSS ada di dalam `self`, yang `'static`, dan
        // pemanggil menjamin hanya CPU ini yang memuatnya.
        unsafe { gdt.load() };
    }

    /// TSS milik tabel ini; RSP0-nya diisi setiap kali masuk user mode.
    #[cfg(target_os = "none")]
    pub(crate) fn tss_ptr(&self) -> *mut Tss {
        self.tss.get()
    }

    /// Guard page di bawah setiap stack IST, beserta nama stack-nya.
    pub fn guard_pages(&self) -> [(&'static str, VirtAddr); IST_COUNT] {
        core::array::from_fn(|i| (IST_NAMES[i], self.ist_stacks[i].guard_page()))
    }
}

impl Default for CpuTables {
    fn default() -> Self {
        Self::new()
    }
}

/// Tabel milik bootstrap processor. CPU lain mendapat tabel yang dialokasikan
/// saat mereka dinyalakan (v0.5).
#[cfg(target_os = "none")]
pub(crate) static BSP_TABLES: CpuTables = CpuTables::new();

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_descriptors_match_known_values() {
        // Nilai yang sama dengan GDT Linux x86_64.
        assert_eq!(KERNEL_CODE, 0x00af_9b00_0000_ffff);
        assert_eq!(KERNEL_DATA, 0x00cf_9300_0000_ffff);
        assert_eq!(USER_CODE, 0x00af_fb00_0000_ffff);
        assert_eq!(USER_DATA, 0x00cf_f300_0000_ffff);
    }

    #[test]
    fn selectors_match_gdt_layout() {
        let gdt = Gdt::new(core::ptr::null());
        assert_eq!(gdt.0[usize::from(KERNEL_CODE_SELECTOR >> 3)], KERNEL_CODE);
        assert_eq!(gdt.0[usize::from(KERNEL_DATA_SELECTOR >> 3)], KERNEL_DATA);
        assert_eq!(gdt.0[usize::from(USER_DATA_SELECTOR >> 3)], USER_DATA);
        assert_eq!(gdt.0[usize::from(USER_CODE_SELECTOR >> 3)], USER_CODE);
        assert_eq!(USER_DATA_SELECTOR & 3, 3);
        assert_eq!(USER_CODE_SELECTOR & 3, 3);
        // Syarat `sysret`: data user tepat sebelum kode user.
        assert_eq!(USER_CODE_SELECTOR - USER_DATA_SELECTOR, 8);
    }

    #[test]
    fn tss_descriptor_splits_base_and_limit() {
        let [low, high] = tss_descriptor(0xffff_8000_1234_5678);
        assert_eq!(low & 0xffff, 103, "limit[15:0]");
        assert_eq!((low >> 16) & 0xff_ffff, 0x34_5678, "base[23:0]");
        assert_eq!((low >> 40) & 0xff, 0x89, "present, available 64-bit TSS");
        assert_eq!((low >> 48) & 0xf, 0, "limit[19:16]");
        assert_eq!(low >> 56, 0x12, "base[31:24]");
        assert_eq!(high, 0xffff_8000, "base[63:32]");
    }

    #[test]
    fn tss_has_no_io_bitmap() {
        assert_eq!(Tss::new().io_map_base, 104);
    }
}

#[cfg(all(feature = "ktest", target_os = "none"))]
mod ktests {
    use super::*;
    use crate::x86_64::registers;

    ktest::ktest! {
        fn segment_registers_are_loaded() {
            assert_eq!(registers::code_segment(), KERNEL_CODE_SELECTOR);
            assert_eq!(registers::data_segment(), KERNEL_DATA_SELECTOR);
            assert_eq!(registers::stack_segment(), KERNEL_DATA_SELECTOR);
            assert_eq!(registers::task_register(), TSS_SELECTOR);
        }
    }

    ktest::ktest! {
        fn tss_points_at_ist_stacks() {
            // SAFETY: TSS BSP sudah dimuat dan tidak diubah lagi; ini hanya membaca.
            let ist = unsafe { (*BSP_TABLES.tss.get()).interrupt_stacks };
            for (index, stack) in BSP_TABLES.ist_stacks.iter().enumerate() {
                assert_eq!(ist[index], stack.top().as_u64());
                assert_eq!(ist[index] % 16, 0, "IST stack must be 16-byte aligned");
            }
            assert!(ist[IST_COUNT..].iter().all(|&slot| slot == 0));
        }
    }
}

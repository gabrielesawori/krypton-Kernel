//! Membaca register khusus x86_64.
//!
//! Semua fungsi di sini hanya boleh dipanggil di ring 0.

use core::arch::asm;

/// CR2: alamat yang memicu page fault terakhir.
pub fn cr2() -> u64 {
    let value;
    // SAFETY: membaca CR2 tidak punya efek samping.
    unsafe { asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Selektor segmen kode (CS) yang sedang aktif.
pub fn code_segment() -> u16 {
    let value;
    // SAFETY: membaca register segmen tidak punya efek samping.
    unsafe { asm!("mov {:x}, cs", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Selektor segmen data (DS) yang sedang aktif.
pub fn data_segment() -> u16 {
    let value;
    // SAFETY: membaca register segmen tidak punya efek samping.
    unsafe { asm!("mov {:x}, ds", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Selektor segmen stack (SS) yang sedang aktif.
pub fn stack_segment() -> u16 {
    let value;
    // SAFETY: membaca register segmen tidak punya efek samping.
    unsafe { asm!("mov {:x}, ss", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Selektor TSS yang dimuat di task register (TR).
pub fn task_register() -> u16 {
    let value;
    // SAFETY: `str` hanya membaca TR.
    unsafe { asm!("str {:x}", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// CR3: alamat fisik PML4 aktif beserta flag-nya.
pub fn cr3() -> u64 {
    let value;
    // SAFETY: membaca CR3 tidak punya efek samping.
    unsafe { asm!("mov {}, cr3", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// CR4: register kontrol fitur CPU.
pub fn cr4() -> u64 {
    let value;
    // SAFETY: membaca CR4 tidak punya efek samping.
    unsafe { asm!("mov {}, cr4", out(reg) value, options(nomem, nostack, preserves_flags)) };
    value
}

/// Membaca model-specific register.
///
/// # Safety
///
/// `msr` harus MSR yang ada di CPU ini; membaca MSR yang tidak ada memicu #GP.
pub unsafe fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: dijamin oleh pemanggil.
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
    }
    u64::from(high) << 32 | u64::from(low)
}

/// Menulis model-specific register.
///
/// # Safety
///
/// `msr` harus MSR yang ada di CPU ini, dan `value` harus nilai yang sah
/// untuknya. Banyak MSR mengubah perilaku CPU secara langsung.
pub unsafe fn write_msr(msr: u32, value: u64) {
    // SAFETY: dijamin oleh pemanggil. Tanpa `nomem`, penulisan ini juga
    // menjadi compiler barrier, karena MSR seperti EOI x2APIC punya efek
    // samping yang harus berurutan dengan akses memori di sekitarnya.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags),
        );
    }
}

/// Time Stamp Counter.
pub fn rdtsc() -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: `rdtsc` hanya membaca counter; kernel tidak menyalakan CR4.TSD.
    unsafe {
        asm!("rdtsc", out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags))
    };
    u64::from(high) << 32 | u64::from(low)
}

const MSR_EFER: u32 = 0xc000_0080;

/// EFER: register fitur mode 64-bit (NX, syscall).
pub fn efer() -> u64 {
    // SAFETY: EFER selalu ada di CPU x86_64.
    unsafe { read_msr(MSR_EFER) }
}

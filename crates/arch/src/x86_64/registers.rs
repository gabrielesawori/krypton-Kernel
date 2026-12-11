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

//! Kontrol CPU dasar.
//!
//! Fungsi-fungsi di sini sengaja tidak memakai `options(nomem)`, supaya setiap
//! pemanggilan juga menjadi compiler barrier untuk akses memori.

use core::arch::asm;

use mm::VirtAddr;

/// Menghentikan CPU sampai interrupt berikutnya datang.
#[inline]
pub fn halt() {
    // SAFETY: `hlt` hanya menunggu interrupt dan tidak menyentuh memori.
    // Crate ini hanya dipakai di ring 0, tempat `hlt` diizinkan.
    unsafe { asm!("hlt", options(nostack, preserves_flags)) }
}

/// Mematikan interrupt maskable di CPU ini.
#[inline]
pub fn disable_interrupts() {
    // SAFETY: `cli` hanya mengubah flag IF. Mematikan interrupt tidak bisa
    // melanggar keamanan memori.
    unsafe { asm!("cli", options(nostack)) }
}

/// Menghentikan CPU ini selamanya.
pub fn halt_forever() -> ! {
    loop {
        disable_interrupts();
        // NMI masih bisa membangunkan CPU, jadi `hlt` diulang dalam loop.
        halt();
    }
}

/// Memicu exception breakpoint (`int3`).
#[inline]
pub fn breakpoint() {
    // SAFETY: `int3` hanya memicu trap breakpoint, yang ditangani kernel lalu
    // kembali ke instruksi berikutnya.
    unsafe { asm!("int3", options(nostack)) }
}

/// Pindah ke stack yang ujung atasnya `top`, lalu memanggil `entry`. Tidak
/// pernah kembali; stack lama ditinggalkan.
///
/// # Safety
///
/// `top` harus ujung atas stack yang valid dan terpetakan, rata 16 byte, dan
/// tidak dipakai kode lain.
pub unsafe fn run_on_stack(top: VirtAddr, entry: extern "C" fn() -> !) -> ! {
    // SAFETY: dijamin oleh pemanggil. `call` mendorong alamat kembali,
    // sehingga `entry` melihat stack yang rata sesuai System V ABI. RBP
    // dinolkan supaya backtrace berhenti di sini.
    unsafe {
        asm!(
            "mov rsp, {top}",
            "xor ebp, ebp",
            "call {entry}",
            "ud2",
            top = in(reg) top.as_u64(),
            entry = in(reg) entry as usize,
            options(noreturn),
        )
    }
}

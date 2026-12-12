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

/// Flag IF di RFLAGS: interrupt maskable aktif.
const RFLAGS_INTERRUPT: u64 = 1 << 9;

/// Mematikan interrupt maskable di CPU ini.
#[inline]
pub fn disable_interrupts() {
    // SAFETY: `cli` hanya mengubah flag IF. Mematikan interrupt tidak bisa
    // melanggar keamanan memori.
    unsafe { asm!("cli", options(nostack)) }
}

/// Menyalakan interrupt maskable di CPU ini.
///
/// IDT harus sudah dimuat ([`crate::init_bsp`]); interrupt sebelum itu
/// membuat CPU reset.
#[inline]
pub fn enable_interrupts() {
    // SAFETY: `sti` hanya mengubah flag IF.
    unsafe { asm!("sti", options(nostack)) }
}

/// Apakah interrupt maskable sedang aktif di CPU ini.
#[inline]
pub fn interrupts_enabled() -> bool {
    let rflags: u64;
    // SAFETY: `pushfq` lalu `pop` hanya membaca RFLAGS lewat stack sendiri.
    unsafe { asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags)) };
    rflags & RFLAGS_INTERRUPT != 0
}

/// Status interrupt yang disimpan oleh [`save_and_disable_interrupts`].
#[must_use = "interrupts stay disabled until the saved state is restored"]
#[derive(Debug)]
pub struct SavedInterrupts(bool);

/// Mematikan interrupt dan mengembalikan status sebelumnya, untuk dipulihkan
/// dengan [`restore_interrupts`].
#[inline]
pub fn save_and_disable_interrupts() -> SavedInterrupts {
    let enabled = interrupts_enabled();
    disable_interrupts();
    SavedInterrupts(enabled)
}

/// Memulihkan status interrupt yang disimpan.
#[inline]
pub fn restore_interrupts(saved: SavedInterrupts) {
    if saved.0 {
        enable_interrupts();
    }
}

/// Menyalakan interrupt lalu menunggu interrupt berikutnya.
///
/// `sti` baru berlaku setelah instruksi sesudahnya, jadi tidak ada celah
/// antara keduanya. Pola yang benar: periksa kondisi dengan interrupt mati,
/// lalu panggil fungsi ini. Interrupt yang datang sesudah pemeriksaan tetap
/// membangunkan `hlt`, bukan hilang di antara pemeriksaan dan `hlt`.
#[inline]
pub fn enable_interrupts_and_halt() {
    // SAFETY: `sti; hlt` hanya mengubah IF dan menunggu interrupt.
    unsafe { asm!("sti", "hlt", options(nostack)) }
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

/// 64 bit acak dari generator hardware (`rdrand`), atau `None` jika
/// generator sedang kehabisan entropi. Hanya boleh dipanggil jika CPU punya
/// `rdrand` (lihat `cpuid::has_rdrand`).
pub fn rdrand() -> Option<u64> {
    for _ in 0..10 {
        let value: u64;
        let ok: u8;
        // SAFETY: `rdrand` hanya menulis register tujuan dan flag carry.
        unsafe {
            asm!("rdrand {}", "setc {}", out(reg) value, out(reg_byte) ok, options(nomem, nostack))
        };
        if ok != 0 {
            return Some(value);
        }
    }
    None
}

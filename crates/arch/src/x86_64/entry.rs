//! Kode masuk trap: stub per vektor dan penyimpanan register.
//!
//! Alur setiap trap:
//! 1. CPU mendorong SS, RSP, RFLAGS, CS, RIP (dan kode error untuk sebagian
//!    exception), lalu melompat ke stub vektor itu.
//! 2. Stub mendorong 0 sebagai kode error jika CPU tidak mendorongnya, supaya
//!    bentuk frame selalu sama, lalu mendorong nomor vektor.
//! 3. `arch_trap_common` menyimpan semua register umum sehingga stack berisi
//!    [`TrapFrame`] lengkap, lalu memanggil handler kernel.
//! 4. Setelah handler kembali, register dipulihkan (termasuk perubahan yang
//!    dibuat handler pada frame) dan `iretq` melanjutkan kode yang terhenti.
//!
//! Stack sudah rata 16 byte saat `call`: CPU meratakan RSP sebelum mendorong
//! frame, dan frame berukuran 22 x 8 = 176 byte (kelipatan 16).
//!
//! Trap dari user mode (ring 3) diawali `swapgs` supaya GS menunjuk data per
//! CPU milik kernel. Trap seperti itu tidak kembali lewat `iretq` di sini:
//! register user disalin ke `UserContext`, lalu kernel melanjutkan
//! `enter_user` yang sedang menunggu (lihat [`super::user`]).

use core::arch::global_asm;

use super::trap::TrapFrame;

unsafe extern "Rust" {
    /// Handler trap milik kernel, dipasang dengan [`trap_handler!`](crate::trap_handler).
    fn krypton_trap_handler(frame: &mut TrapFrame);
}

unsafe extern "C" {
    /// Alamat stub untuk setiap vektor. Dibuat oleh assembly di bawah.
    static arch_trap_stub_table: [u64; 256];
}

/// Alamat stub untuk `vector`.
pub(crate) fn stub_address(vector: u8) -> u64 {
    // SAFETY: tabel dibuat oleh assembler, berisi tepat 256 entri, dan tidak
    // pernah diubah.
    unsafe { arch_trap_stub_table[usize::from(vector)] }
}

/// Vektor pertama yang berupa interrupt, bukan exception.
const FIRST_INTERRUPT: u64 = 32;

extern "C" fn trap_dispatch(frame: &mut TrapFrame) {
    if frame.from_user() {
        // SAFETY: trap dari ring 3 hanya terjadi selama `enter_user`.
        unsafe { super::user::save_trap(frame) };
        // Interrupt tetap dilayani kernel (EOI, handler perangkat).
        // Exception milik program user diputuskan oleh pemanggil
        // `enter_user`, bukan oleh handler trap kernel.
        if frame.vector >= FIRST_INTERRUPT {
            // SAFETY: lihat di bawah.
            unsafe { krypton_trap_handler(frame) };
        }
        // SAFETY: `enter_user` sedang menunggu di CPU ini, dan frame trap di
        // stack tidak dibutuhkan lagi.
        unsafe { super::user::arch_return_to_kernel() };
    }
    // SAFETY: `trap_handler!` mendefinisikan simbol ini dengan signature yang
    // sama persis. `frame` menunjuk ke frame valid di stack yang hanya dipakai
    // oleh trap ini.
    unsafe { krypton_trap_handler(frame) }
}

// Vektor yang kode error-nya didorong CPU memakai TRAP_STUB_ERROR. Daftarnya
// harus cocok dengan `Exception::has_error_code`.
global_asm!(
    r#"
    .altmacro

    .macro TRAP_STUB n
        .p2align 4
    arch_trap_stub_\n:
        push 0
        push \n
        jmp arch_trap_common
    .endm

    .macro TRAP_STUB_ERROR n
        .p2align 4
    arch_trap_stub_\n:
        push \n
        jmp arch_trap_common
    .endm

    .macro TRAP_STUB_ADDRESS n
        .quad arch_trap_stub_\n
    .endm

    .pushsection .text.arch_trap, "ax"

    TRAP_STUB 0
    TRAP_STUB 1
    TRAP_STUB 2
    TRAP_STUB 3
    TRAP_STUB 4
    TRAP_STUB 5
    TRAP_STUB 6
    TRAP_STUB 7
    TRAP_STUB_ERROR 8
    TRAP_STUB 9
    TRAP_STUB_ERROR 10
    TRAP_STUB_ERROR 11
    TRAP_STUB_ERROR 12
    TRAP_STUB_ERROR 13
    TRAP_STUB_ERROR 14
    TRAP_STUB 15
    TRAP_STUB 16
    TRAP_STUB_ERROR 17
    TRAP_STUB 18
    TRAP_STUB 19
    TRAP_STUB 20
    TRAP_STUB_ERROR 21
    TRAP_STUB 22
    TRAP_STUB 23
    TRAP_STUB 24
    TRAP_STUB 25
    TRAP_STUB 26
    TRAP_STUB 27
    TRAP_STUB 28
    TRAP_STUB_ERROR 29
    TRAP_STUB_ERROR 30
    TRAP_STUB 31

    .set arch_trap_i, 32
    .rept 224
        TRAP_STUB %arch_trap_i
        .set arch_trap_i, arch_trap_i + 1
    .endr

    .p2align 4
    arch_trap_common:
        cld
        // CS yang didorong CPU ada di [rsp + 24] (setelah vektor, kode error,
        // dan RIP). RPL 3 berarti trap datang dari user mode.
        test qword ptr [rsp + 24], 3
        jz 1f
        swapgs
    1:
        push rax
        push rbx
        push rcx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15

        mov rdi, rsp
        call {dispatch}

        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rcx
        pop rbx
        pop rax
        add rsp, 16
        // Hanya trap dari kernel yang sampai di sini, jadi tidak perlu
        // `swapgs` sebelum kembali.
        iretq

    .popsection

    .pushsection .rodata.arch_trap_stub_table, "a"
    .p2align 3
    .global arch_trap_stub_table
    arch_trap_stub_table:
    .set arch_trap_i, 0
    .rept 256
        TRAP_STUB_ADDRESS %arch_trap_i
        .set arch_trap_i, arch_trap_i + 1
    .endr
    .popsection

    .noaltmacro
    "#,
    dispatch = sym trap_dispatch,
);

#[cfg(feature = "ktest")]
mod ktests {
    use core::arch::asm;

    ktest::ktest! {
        fn breakpoint_preserves_registers() {
            let expected: [u64; 13] =
                core::array::from_fn(|i| 0x0101_0101_0101_0101u64.wrapping_mul(i as u64 + 1));
            let mut regs = expected;
            // SAFETY: `int3` memicu trap breakpoint; handler kernel mencatatnya
            // lalu kembali. Semua register yang dipakai dideklarasikan.
            unsafe {
                asm!(
                    "int3",
                    inout("rax") regs[0],
                    inout("rcx") regs[1],
                    inout("rdx") regs[2],
                    inout("rsi") regs[3],
                    inout("rdi") regs[4],
                    inout("r8") regs[5],
                    inout("r9") regs[6],
                    inout("r10") regs[7],
                    inout("r11") regs[8],
                    inout("r12") regs[9],
                    inout("r13") regs[10],
                    inout("r14") regs[11],
                    inout("r15") regs[12],
                );
            }
            assert_eq!(regs, expected);
        }
    }

    ktest::ktest! {
        fn every_vector_has_a_distinct_stub() {
            let mut previous = 0;
            for vector in 0..=u8::MAX {
                let address = super::stub_address(vector);
                assert!(address > previous, "stub for vector {vector} out of order");
                assert_eq!(address % 16, 0, "stub for vector {vector} not aligned");
                previous = address;
            }
        }
    }
}

//! Keluar dari QEMU lewat perangkat `isa-debug-exit` (hanya untuk build tes).
//!
//! `cargo xtask test` menjalankan QEMU dengan
//! `-device isa-debug-exit,iobase=0xf4,iosize=0x04`. Nilai `n` yang ditulis ke
//! port itu membuat QEMU keluar dengan status `(n << 1) | 1`.

use arch::x86_64::port::Port;

const ISA_DEBUG_EXIT_PORT: u16 = 0xf4;

/// Kode keluar yang dikenali `cargo xtask test`.
#[derive(Clone, Copy, Debug)]
#[repr(u32)]
pub enum ExitCode {
    /// QEMU keluar dengan status 33.
    Success = 0x10,
    /// QEMU keluar dengan status 35.
    Failure = 0x11,
}

/// Mematikan QEMU dengan kode `code`.
pub fn exit(code: ExitCode) -> ! {
    // SAFETY: build ktest hanya dijalankan di QEMU dengan isa-debug-exit di
    // port 0xf4. Di PC standar port ini tidak dipakai perangkat lain.
    unsafe { Port::new(ISA_DEBUG_EXIT_PORT).write_u32(code as u32) };
    // Jika perangkat tidak ada, berhenti saja.
    arch::cpu::halt_forever()
}

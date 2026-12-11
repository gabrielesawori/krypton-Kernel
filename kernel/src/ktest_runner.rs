//! Menjalankan tes in-kernel (fitur `ktest`), lalu mematikan QEMU.
//!
//! Tes yang gagal akan panic, dan panic handler mematikan QEMU dengan kode
//! gagal.

use crate::qemu::{self, ExitCode};

pub fn run() -> ! {
    let tests = ktest::registered();
    // Nol tes hampir pasti berarti registri rusak (misalnya linker script),
    // bukan berarti semua baik-baik saja.
    assert!(!tests.is_empty(), "no in-kernel tests registered");

    log::info!("running {} in-kernel tests", tests.len());
    for test in tests {
        log::info!("test {}::{} ...", test.module, test.name);
        (test.func)();
    }
    log::info!("all {} in-kernel tests passed", tests.len());

    qemu::exit(ExitCode::Success)
}

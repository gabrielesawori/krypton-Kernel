//! Penanganan trap (exception dan interrupt) di sisi kernel.
//!
//! Kode masuk assembly dan penyimpanan register ada di crate `arch`. Modul
//! ini memutuskan apa yang terjadi. Untuk sekarang breakpoint dicatat lalu
//! dilanjutkan, dan semua trap lain dianggap bug kernel karena belum ada user
//! mode maupun interrupt eksternal.

use core::sync::atomic::{AtomicU64, Ordering};

use ::mm::VirtAddr;
use arch::TrapFrame;
use arch::x86_64::registers;
use arch::x86_64::trap::{Exception, PageFaultError};

use crate::mm;

arch::trap_handler!(handle);

/// Jumlah breakpoint yang sudah ditangani.
static BREAKPOINTS: AtomicU64 = AtomicU64::new(0);

fn handle(frame: &mut TrapFrame) {
    match frame.exception() {
        Some(Exception::Breakpoint) => {
            BREAKPOINTS.fetch_add(1, Ordering::Relaxed);
            log::debug!("breakpoint at {:#x}", frame.rip);
        }
        Some(Exception::PageFault) => {
            // Dibaca paling awal, sebelum ada kesempatan page fault lain
            // menimpa CR2.
            let address = registers::cr2();
            let error = PageFaultError::new(frame.error_code);
            if let Some(stack) = mm::stack_overflowed_into(VirtAddr::new(address)) {
                panic!("kernel stack overflow: {stack} hit its guard page\n{frame}");
            }
            panic!("page fault at {address:#x} ({error})\n{frame}");
        }
        Some(Exception::DoubleFault) => {
            // Stack overflow biasanya berakhir di sini: CPU tidak bisa
            // mendorong frame page fault ke stack yang sudah penuh. CR2 berisi
            // alamat yang gagal ditulis itu.
            let address = VirtAddr::new(registers::cr2());
            if let Some(stack) = mm::stack_overflowed_into(address)
                .or_else(|| mm::stack_overflowed_into(VirtAddr::new(frame.rsp)))
            {
                panic!("kernel stack overflow: {stack} hit its guard page\n{frame}");
            }
            panic!("unhandled exception: {frame}");
        }
        Some(_) => panic!("unhandled exception: {frame}"),
        None => panic!("unexpected interrupt: {frame}"),
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::*;

    ktest::ktest! {
        fn breakpoint_is_handled_and_resumes() {
            let before = BREAKPOINTS.load(Ordering::Relaxed);
            arch::cpu::breakpoint();
            arch::cpu::breakpoint();
            assert_eq!(BREAKPOINTS.load(Ordering::Relaxed), before + 2);
        }
    }
}

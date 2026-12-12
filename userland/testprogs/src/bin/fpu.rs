//! Mengisi register SSE dengan pola milik proses ini, lalu mengalah berkali-
//! kali. Jika kernel tidak menyimpan dan memulihkan state SSE setiap proses,
//! proses lain yang berjalan bersamaan akan menimpa polanya.

#![no_std]
#![no_main]

use core::arch::asm;

use testprogs::{getpid, sched_yield};

testprogs::entry!(main);

fn main() -> i32 {
    let pattern = [getpid() as u64 * 0x0101_0101_0101_0101; 2];
    for _ in 0..200 {
        let mut back = [0u64; 2];
        // SAFETY: hanya memindahkan 16 byte antara buffer lokal dan xmm0;
        // target ini soft-float, jadi kompilator tidak memakai xmm0.
        unsafe { asm!("movdqu xmm0, [{}]", in(reg) pattern.as_ptr(), options(nostack, readonly)) };
        sched_yield();
        // SAFETY: seperti di atas.
        unsafe { asm!("movdqu [{}], xmm0", in(reg) back.as_mut_ptr(), options(nostack)) };
        if back != pattern {
            return 2;
        }
    }
    0
}

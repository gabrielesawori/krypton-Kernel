//! Menulis ke halaman yang sudah dijadikan baca-saja dengan `mprotect`:
//! kernel harus membunuh proses ini.

#![no_std]
#![no_main]

use testprogs::*;

testprogs::entry!(main);

fn main() -> i32 {
    let page = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
    if page < 0 || mprotect(page as u64, 4096, PROT_READ) != 0 {
        return 1;
    }
    // SAFETY: sengaja memicu page fault (pelanggaran proteksi).
    unsafe { poke(page as u64 + 8, 1) };
    2
}

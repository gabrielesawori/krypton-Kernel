//! Menulis ke halaman yang sudah dijadikan baca-saja dengan `mprotect`:
//! kernel harus membunuh proses ini. Halaman itu sudah terisi sebelum
//! `mprotect` (bukan dipetakan nanti saat diakses), jadi fault-nya adalah
//! pelanggaran proteksi pada halaman yang ada.

#![no_std]
#![no_main]

use testprogs::*;

testprogs::entry!(main);

fn main() -> i32 {
    let page = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS);
    if page < 0 {
        return 1;
    }
    let page = page as u64;
    // SAFETY: `page` baru dipetakan baca-tulis.
    unsafe { poke(page, 7) };
    if mprotect(page, 4096, PROT_READ) != 0 {
        return 2;
    }
    // SAFETY: halaman masih bisa dibaca.
    if unsafe { peek(page) } != 7 {
        return 3;
    }
    // SAFETY: sengaja memicu page fault (pelanggaran proteksi).
    unsafe { poke(page + 8, 1) };
    4
}

//! Membaca memori kernel dari user mode: halaman kernel tidak punya bit
//! USER, jadi CPU memicu page fault (pelanggaran proteksi).

#![no_std]
#![no_main]

testprogs::entry!(main);

fn main() -> i32 {
    // SAFETY: sengaja memicu page fault.
    let value = unsafe { core::ptr::read_volatile(0xffff_ffff_8000_0000 as *const u64) };
    value as i32
}

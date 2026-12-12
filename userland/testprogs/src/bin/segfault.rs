//! Menulis ke alamat yang tidak dipetakan: kernel harus membunuh proses ini
//! dan tetap berjalan.

#![no_std]
#![no_main]

testprogs::entry!(main);

fn main() -> i32 {
    // SAFETY: sengaja memicu page fault.
    unsafe { core::ptr::write_volatile(0x10 as *mut u64, 1) };
    0
}

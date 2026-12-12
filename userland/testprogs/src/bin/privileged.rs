//! Menjalankan instruksi istimewa (`hlt`) di ring 3: CPU memicu #GP.

#![no_std]
#![no_main]

testprogs::entry!(main);

fn main() -> i32 {
    // SAFETY: sengaja memicu #GP.
    unsafe { core::arch::asm!("hlt") };
    0
}

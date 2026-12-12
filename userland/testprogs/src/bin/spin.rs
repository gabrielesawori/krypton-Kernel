//! Berputar selamanya tanpa syscall. Kernel tetap bisa menjalankan task lain
//! (preemption lewat interrupt timer) dan menghentikan proses ini.

#![no_std]
#![no_main]

testprogs::entry!(main);

fn main() -> i32 {
    loop {
        core::hint::spin_loop();
    }
}

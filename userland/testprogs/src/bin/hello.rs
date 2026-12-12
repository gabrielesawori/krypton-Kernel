//! Program user pertama: menulis salam lalu keluar dengan kode 0.

#![no_std]
#![no_main]

testprogs::entry!(main);

fn main() -> i32 {
    testprogs::println!("Hello from user space!");
    0
}

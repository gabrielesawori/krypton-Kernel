//! Stack tumbuh sesuai kebutuhan: rekursi memakai lebih dari 4 MiB stack,
//! lalu, setelah melapor, rekursi tanpa akhir melewati batas stack 8 MiB dan
//! harus dihentikan dengan segfault (bukan menggantung atau merusak kernel).

#![no_std]
#![no_main]

use core::hint::black_box;

use testprogs::*;

testprogs::entry!(main);

/// Satu frame berisi 4 KiB; hasilnya dipakai sesudah panggilan rekursif
/// supaya tidak bisa diubah menjadi loop.
fn depth(n: u32, limit: u32) -> u64 {
    let mut frame = [0u8; 4096];
    frame[0] = n as u8;
    let frame = black_box(&mut frame);
    if n == limit {
        return 0;
    }
    let below = depth(n + 1, limit);
    below + u64::from(black_box(&frame)[0])
}

fn main() -> i32 {
    const LIMIT: u32 = 1024;
    let expected: u64 = (0..LIMIT).map(|n| u64::from(n as u8)).sum();
    if depth(0, LIMIT) != expected {
        return 1;
    }
    println!("stack ok");
    depth(0, black_box(u32::MAX));
    // Tidak pernah sampai di sini.
    2
}

//! Hello world Rust biasa, tanpa modifikasi apa pun untuk Krypton. Selain
//! mencetak salam, program ini menyentuh bagian runtime yang dibutuhkan
//! program Linux pada umumnya: argv dan envp, heap kecil (`brk`) dan besar
//! (`mmap`), floating point (SSE), thread-local storage, dan kode exit.

use std::cell::Cell;
use std::collections::BTreeMap;

thread_local! {
    static CALLS: Cell<u32> = const { Cell::new(0) };
}

fn main() {
    println!("Hello from musl and Rust std!");

    let args: Vec<String> = std::env::args().collect();
    println!("args: {args:?}");
    println!("HOME={}", std::env::var("HOME").unwrap_or_default());

    let squares: BTreeMap<u64, u64> = (0..1000).map(|i| (i, i * i)).collect();
    let big = vec![3u8; 8 << 20];
    println!(
        "sum of squares: {}, big buffer: {} bytes",
        squares.values().sum::<u64>(),
        big.iter().map(|&b| u64::from(b)).sum::<u64>() / 3
    );

    let pi: f64 = (0..100_000)
        .map(|k| 4.0 * if k % 2 == 0 { 1.0 } else { -1.0 } / (2 * k + 1) as f64)
        .sum();
    println!("pi is about {pi:.4}");

    for _ in 0..3 {
        CALLS.with(|calls| calls.set(calls.get() + 1));
    }
    println!("thread-local counter: {}", CALLS.with(Cell::get));

    std::process::exit(7);
}

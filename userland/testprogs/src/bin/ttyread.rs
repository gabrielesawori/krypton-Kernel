//! Membaca dari terminal: satu baris kanonik (dengan penyuntingan), akhir
//! file (`^D`), lalu input mentah setelah mode raw dinyalakan lewat
//! `TCSETS`. Pengaturan terminal dipulihkan sebelum keluar.

#![no_std]
#![no_main]

use testprogs::*;

testprogs::entry!(main);

const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const ICANON: u32 = 0o2;
const ECHO: u32 = 0o10;
const VTIME: usize = 5;
const VMIN: usize = 6;

/// `struct termios` milik ABI kernel Linux (36 byte).
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Termios {
    iflag: u32,
    oflag: u32,
    cflag: u32,
    lflag: u32,
    line: u8,
    cc: [u8; 19],
}

fn main() -> i32 {
    let mut buffer = [0u8; 64];
    let n = read(0, &mut buffer);
    if n <= 0 {
        return 1;
    }
    write(1, b"line: ");
    write(1, &buffer[..n as usize]);
    if read(0, &mut buffer) != 0 {
        return 2;
    }
    println!("eof");

    let mut saved = Termios::default();
    // SAFETY: `TCGETS` menulis `struct termios` ke `saved`.
    if unsafe { ioctl(0, TCGETS, &raw mut saved as u64) } != 0 {
        return 3;
    }
    let mut raw = saved;
    raw.lflag &= !(ICANON | ECHO);
    raw.cc[VMIN] = 1;
    raw.cc[VTIME] = 0;
    // SAFETY: `TCSETS` membaca `struct termios` dari `raw`.
    if unsafe { ioctl(0, TCSETS, &raw const raw as u64) } != 0 {
        return 4;
    }
    let n = read(0, &mut buffer);
    if n <= 0 {
        return 5;
    }
    println!("raw: {:?}", &buffer[..n as usize]);
    // SAFETY: seperti di atas.
    if unsafe { ioctl(0, TCSETS, &raw const saved as u64) } != 0 {
        return 6;
    }
    0
}

//! Lapisan abstraksi hardware (HAL) Krypton.
//!
//! Semua instruksi khusus arsitektur ada di crate ini. Subsistem lain memakai
//! API generik seperti [`cpu`], sehingga port ke aarch64 dan riscv64 nanti
//! cukup menambah modul baru di sini.

#![no_std]

#[cfg(target_arch = "x86_64")]
pub mod x86_64;

#[cfg(target_arch = "x86_64")]
pub use self::x86_64::cpu;

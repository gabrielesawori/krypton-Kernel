//! Bilangan acak untuk kernel, misalnya `AT_RANDOM` dan syscall `getrandom`.
//!
//! Memakai `rdrand` jika CPU punya. Jika tidak, xorshift yang diberi benih
//! dari TSC. Ini belum layak untuk kriptografi; kumpulan entropi seperti
//! `/dev/random` di Linux menyusul.

use arch::cpu;
use arch::x86_64::{cpuid, registers};

use crate::sync::SpinLock;

static FALLBACK: SpinLock<u64> = SpinLock::new(0);

fn next_u64() -> u64 {
    if cpuid::has_rdrand()
        && let Some(value) = cpu::rdrand()
    {
        return value;
    }
    let mut state = FALLBACK.lock();
    if *state == 0 {
        *state = registers::rdtsc() | 1;
    }
    // xorshift64*.
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

/// Mengisi `buffer` dengan byte acak.
pub fn fill(buffer: &mut [u8]) {
    for chunk in buffer.chunks_mut(8) {
        let bytes = next_u64().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

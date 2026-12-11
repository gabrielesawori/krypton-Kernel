//! Primitif manajemen memori Krypton: tipe alamat, flag halaman, allocator
//! frame fisik (buddy), heap (slab), dan stack dengan guard page.
//!
//! Crate ini tidak menyentuh hardware, jadi seluruhnya bisa diuji di host.

#![cfg_attr(not(test), no_std)]

mod addr;
pub mod buddy;
mod flags;
pub mod heap;
mod stack;
#[cfg(test)]
mod test_rng;

pub use addr::{PAGE_SHIFT, PAGE_SIZE, Pfn, PhysAddr, VirtAddr, align_down, align_up};
pub use flags::PageFlags;
pub use stack::GuardedStack;

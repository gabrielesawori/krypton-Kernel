//! Stack kernel dengan guard page.

use core::cell::UnsafeCell;

use crate::{PAGE_SIZE, VirtAddr};

/// Stack berukuran `SIZE` byte yang diawali satu guard page.
///
/// Guard page ada di alamat yang lebih rendah, tepat di bawah stack (stack
/// x86 tumbuh ke bawah). Page table kernel tidak memetakan halaman itu,
/// sehingga stack overflow memicu page fault, bukan merusak memori di
/// bawahnya secara diam-diam.
#[repr(C, align(4096))]
pub struct GuardedStack<const SIZE: usize> {
    guard: UnsafeCell<[u8; PAGE_SIZE as usize]>,
    stack: UnsafeCell<[u8; SIZE]>,
}

// SAFETY: Rust tidak pernah membaca atau menulis isi stack lewat tipe ini.
// Hanya CPU yang memakainya sebagai stack, dan pemiliknya menjamin satu
// stack hanya dipakai satu CPU pada satu waktu.
unsafe impl<const SIZE: usize> Sync for GuardedStack<SIZE> {}

impl<const SIZE: usize> GuardedStack<SIZE> {
    const VALID_SIZE: () = assert!(
        SIZE > 0 && SIZE.is_multiple_of(PAGE_SIZE as usize),
        "stack size must be a non-zero multiple of the page size"
    );

    pub const fn new() -> Self {
        let () = Self::VALID_SIZE;
        Self {
            guard: UnsafeCell::new([0; PAGE_SIZE as usize]),
            stack: UnsafeCell::new([0; SIZE]),
        }
    }

    /// Ujung atas stack (nilai awal RSP), rata 16 byte.
    pub fn top(&self) -> VirtAddr {
        self.bottom() + SIZE as u64
    }

    /// Alamat terendah yang masih boleh dipakai stack.
    pub fn bottom(&self) -> VirtAddr {
        VirtAddr::from_ptr(self.stack.get())
    }

    /// Alamat guard page yang tidak boleh dipetakan.
    pub fn guard_page(&self) -> VirtAddr {
        VirtAddr::from_ptr(self.guard.get())
    }
}

impl<const SIZE: usize> Default for GuardedStack<SIZE> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_page_sits_directly_below_stack() {
        let stack = Box::new(GuardedStack::<{ 2 * PAGE_SIZE as usize }>::new());
        assert!(stack.guard_page().is_aligned(PAGE_SIZE));
        assert_eq!(stack.bottom(), stack.guard_page() + PAGE_SIZE);
        assert_eq!(stack.top() - stack.bottom(), 2 * PAGE_SIZE);
        assert!(stack.top().is_aligned(16));
    }
}

//! Tipe alamat fisik, alamat virtual, dan nomor frame.

use core::fmt;
use core::ops::{Add, Sub};

pub const PAGE_SHIFT: u32 = 12;
/// Ukuran halaman dan frame dasar: 4 KiB.
pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;

/// Membulatkan `value` ke bawah ke kelipatan `align` (harus pangkat dua).
pub const fn align_down(value: u64, align: u64) -> u64 {
    assert!(align.is_power_of_two(), "alignment must be a power of two");
    value & !(align - 1)
}

/// Membulatkan `value` ke atas ke kelipatan `align` (harus pangkat dua).
///
/// Panic jika hasilnya melewati `u64::MAX`.
pub const fn align_up(value: u64, align: u64) -> u64 {
    assert!(align.is_power_of_two(), "alignment must be a power of two");
    match value.checked_add(align - 1) {
        Some(v) => v & !(align - 1),
        None => panic!("align_up overflow"),
    }
}

macro_rules! address_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[repr(transparent)]
        pub struct $name(u64);

        impl $name {
            pub const fn new(addr: u64) -> Self {
                Self(addr)
            }

            pub const fn as_u64(self) -> u64 {
                self.0
            }

            pub const fn align_down(self, align: u64) -> Self {
                Self(align_down(self.0, align))
            }

            pub const fn align_up(self, align: u64) -> Self {
                Self(align_up(self.0, align))
            }

            pub const fn is_aligned(self, align: u64) -> bool {
                align_down(self.0, align) == self.0
            }

            /// Offset di dalam blok berukuran `align`.
            pub const fn offset_in(self, align: u64) -> u64 {
                self.0 - align_down(self.0, align)
            }
        }

        impl Add<u64> for $name {
            type Output = Self;

            fn add(self, offset: u64) -> Self {
                Self(self.0.checked_add(offset).expect(concat!(stringify!($name), " overflow")))
            }
        }

        impl Sub<u64> for $name {
            type Output = Self;

            fn sub(self, offset: u64) -> Self {
                Self(self.0.checked_sub(offset).expect(concat!(stringify!($name), " underflow")))
            }
        }

        /// Jarak dalam byte antara dua alamat.
        impl Sub<$name> for $name {
            type Output = u64;

            fn sub(self, other: Self) -> u64 {
                self.0.checked_sub(other.0).expect(concat!(stringify!($name), " underflow"))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({:#x})"), self.0)
            }
        }

        impl fmt::LowerHex for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt::LowerHex::fmt(&self.0, f)
            }
        }
    };
}

address_type! {
    /// Alamat fisik.
    PhysAddr
}

address_type! {
    /// Alamat virtual.
    VirtAddr
}

impl PhysAddr {
    /// Frame yang berisi alamat ini.
    pub const fn pfn(self) -> Pfn {
        Pfn(self.0 >> PAGE_SHIFT)
    }
}

impl VirtAddr {
    pub fn from_ptr<T: ?Sized>(ptr: *const T) -> Self {
        Self(ptr.cast::<u8>() as u64)
    }

    pub const fn as_ptr<T>(self) -> *const T {
        self.0 as *const T
    }

    pub const fn as_mut_ptr<T>(self) -> *mut T {
        self.0 as *mut T
    }
}

/// Nomor frame fisik (alamat fisik dibagi [`PAGE_SIZE`]).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[repr(transparent)]
pub struct Pfn(u64);

impl Pfn {
    pub const fn new(pfn: u64) -> Self {
        Self(pfn)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Alamat fisik awal frame ini.
    pub const fn addr(self) -> PhysAddr {
        PhysAddr(self.0 << PAGE_SHIFT)
    }
}

impl fmt::Debug for Pfn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pfn({:#x})", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_helpers() {
        assert_eq!(align_down(0x1fff, 0x1000), 0x1000);
        assert_eq!(align_up(0x1001, 0x1000), 0x2000);
        assert_eq!(align_up(0x1000, 0x1000), 0x1000);
        assert_eq!(align_up(0, 0x1000), 0);
    }

    #[test]
    #[should_panic(expected = "align_up overflow")]
    fn align_up_overflow_panics() {
        align_up(u64::MAX, 0x1000);
    }

    #[test]
    fn address_arithmetic() {
        let a = PhysAddr::new(0x1234_5678);
        assert_eq!(a.align_down(PAGE_SIZE), PhysAddr::new(0x1234_5000));
        assert_eq!(a.offset_in(PAGE_SIZE), 0x678);
        assert_eq!(a.pfn(), Pfn::new(0x12345));
        assert_eq!(a.pfn().addr(), PhysAddr::new(0x1234_5000));
        assert_eq!((a + 0x10) - a, 0x10);
        assert!(VirtAddr::new(0x20_0000).is_aligned(0x20_0000));
        assert_eq!(format!("{:?}", VirtAddr::new(0xff)), "VirtAddr(0xff)");
    }
}

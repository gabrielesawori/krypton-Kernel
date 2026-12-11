//! Izin dan atribut pemetaan halaman, bebas arsitektur.

use core::fmt;
use core::ops::BitOr;

/// Izin dan atribut satu pemetaan. Halaman yang dipetakan selalu bisa dibaca.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct PageFlags(u8);

impl PageFlags {
    /// Hanya baca, tidak bisa dieksekusi, hanya untuk kernel.
    pub const READ_ONLY: Self = Self(0);
    pub const WRITE: Self = Self(1 << 0);
    pub const EXECUTE: Self = Self(1 << 1);
    /// Bisa diakses dari user mode.
    pub const USER: Self = Self(1 << 2);
    /// Tidak dibuang dari TLB saat berganti address space (untuk pemetaan kernel).
    pub const GLOBAL: Self = Self(1 << 3);
    /// Tanpa cache, untuk MMIO.
    pub const UNCACHED: Self = Self(1 << 4);
    /// Write-combining: penulisan dikumpulkan lalu dikirim sekaligus, tanpa
    /// cache untuk pembacaan. Untuk framebuffer.
    pub const WRITE_COMBINING: Self = Self(1 << 5);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl BitOr for PageFlags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

/// Ditampilkan seperti `/proc/self/maps`: `rw-`, ditambah atribut lain.
impl fmt::Debug for PageFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("r")?;
        f.write_str(if self.contains(Self::WRITE) { "w" } else { "-" })?;
        f.write_str(if self.contains(Self::EXECUTE) {
            "x"
        } else {
            "-"
        })?;
        for (flag, name) in [
            (Self::USER, " user"),
            (Self::GLOBAL, " global"),
            (Self::UNCACHED, " uncached"),
            (Self::WRITE_COMBINING, " write-combining"),
        ] {
            if self.contains(flag) {
                f.write_str(name)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_combine_and_display() {
        let flags = PageFlags::WRITE | PageFlags::GLOBAL;
        assert!(flags.contains(PageFlags::WRITE));
        assert!(!flags.contains(PageFlags::EXECUTE));
        assert!(flags.contains(PageFlags::READ_ONLY));
        assert_eq!(format!("{flags:?}"), "rw- global");
        assert_eq!(format!("{:?}", PageFlags::EXECUTE), "r-x");
        assert_eq!(flags.without(PageFlags::WRITE), PageFlags::GLOBAL);
        assert_eq!(
            format!("{:?}", PageFlags::WRITE | PageFlags::WRITE_COMBINING),
            "rw- write-combining"
        );
    }
}

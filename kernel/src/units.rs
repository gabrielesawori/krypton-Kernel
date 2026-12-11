//! Format satuan untuk log.

use core::fmt;

/// Menampilkan jumlah byte dalam satuan biner (B, KiB, MiB, GiB), dengan satu
/// angka desimal yang dibulatkan ke bawah.
pub struct Bytes(pub u64);

impl fmt::Display for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
        let mut unit = 0;
        while unit + 1 < UNITS.len() && self.0 >= 1 << (10 * (unit + 1)) {
            unit += 1;
        }
        let divisor = 1u64 << (10 * unit);
        let whole = self.0 / divisor;
        let tenths = (self.0 % divisor) * 10 / divisor;
        if tenths == 0 {
            write!(f, "{whole} {}", UNITS[unit])
        } else {
            write!(f, "{whole}.{tenths} {}", UNITS[unit])
        }
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::Bytes;
    use core::fmt::Write;

    /// Buffer kecil untuk menguji `Display` tanpa alokasi.
    struct Buf {
        data: [u8; 32],
        len: usize,
    }

    impl Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.len + s.len();
            self.data
                .get_mut(self.len..end)
                .ok_or(core::fmt::Error)?
                .copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    fn assert_renders(bytes: u64, expected: &str) {
        let mut buf = Buf {
            data: [0; 32],
            len: 0,
        };
        write!(buf, "{}", Bytes(bytes)).unwrap();
        assert_eq!(
            core::str::from_utf8(&buf.data[..buf.len]).unwrap(),
            expected
        );
    }

    ktest::ktest! {
        fn bytes_format_exact_units() {
            assert_renders(0, "0 B");
            assert_renders(512, "512 B");
            assert_renders(4096, "4 KiB");
            assert_renders(512 * 1024 * 1024, "512 MiB");
            assert_renders(2 * 1024 * 1024 * 1024, "2 GiB");
        }
    }

    ktest::ktest! {
        fn bytes_format_fractional_units() {
            assert_renders(1536, "1.5 KiB");
            assert_renders(1024 * 1024 + 512 * 1024, "1.5 MiB");
        }
    }
}

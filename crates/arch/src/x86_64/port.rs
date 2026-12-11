//! Port I/O x86 (instruksi `in` dan `out`).

use core::arch::asm;

/// Satu alamat port I/O.
///
/// Akses port sengaja tidak ditandai `nomem`: penulisan ke port sering memberi
/// tahu perangkat untuk membaca memori (misalnya deskriptor DMA), jadi compiler
/// tidak boleh memindahkan akses memori melewati instruksi ini.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Port(u16);

impl Port {
    /// Membuat handle untuk port I/O `port`.
    pub const fn new(port: u16) -> Self {
        Self(port)
    }

    /// Membaca satu byte dari port.
    ///
    /// # Safety
    ///
    /// Membaca port bisa mengubah state perangkat. Pemanggil harus memastikan
    /// port ini memang milik perangkat yang dimaksud dan lebar aksesnya benar.
    #[inline]
    pub unsafe fn read_u8(self) -> u8 {
        let value: u8;
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("in al, dx", out("al") value, in("dx") self.0, options(nostack, preserves_flags))
        };
        value
    }

    /// Menulis satu byte ke port.
    ///
    /// # Safety
    ///
    /// Sama seperti [`Port::read_u8`].
    #[inline]
    pub unsafe fn write_u8(self, value: u8) {
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("out dx, al", in("dx") self.0, in("al") value, options(nostack, preserves_flags))
        };
    }

    /// Membaca 16 bit dari port.
    ///
    /// # Safety
    ///
    /// Sama seperti [`Port::read_u8`].
    #[inline]
    pub unsafe fn read_u16(self) -> u16 {
        let value: u16;
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("in ax, dx", out("ax") value, in("dx") self.0, options(nostack, preserves_flags))
        };
        value
    }

    /// Menulis 16 bit ke port.
    ///
    /// # Safety
    ///
    /// Sama seperti [`Port::read_u8`].
    #[inline]
    pub unsafe fn write_u16(self, value: u16) {
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("out dx, ax", in("dx") self.0, in("ax") value, options(nostack, preserves_flags))
        };
    }

    /// Membaca 32 bit dari port.
    ///
    /// # Safety
    ///
    /// Sama seperti [`Port::read_u8`].
    #[inline]
    pub unsafe fn read_u32(self) -> u32 {
        let value: u32;
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("in eax, dx", out("eax") value, in("dx") self.0, options(nostack, preserves_flags))
        };
        value
    }

    /// Menulis 32 bit ke port.
    ///
    /// # Safety
    ///
    /// Sama seperti [`Port::read_u8`].
    #[inline]
    pub unsafe fn write_u32(self, value: u32) {
        // SAFETY: dijamin oleh pemanggil.
        unsafe {
            asm!("out dx, eax", in("dx") self.0, in("eax") value, options(nostack, preserves_flags))
        };
    }
}

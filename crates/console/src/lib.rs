//! Konsol teks di atas framebuffer linear.
//!
//! Teks disimpan sebagai grid sel (karakter dan warna). Menulis hanya
//! mengubah grid; [`Console::flush`] lalu menggambar sel yang berbeda dari
//! yang sudah tampil. Scroll menggeser grid, jadi sel yang isinya kebetulan
//! tetap sama (misalnya kosong) tidak digambar ulang. Konsol tidak pernah
//! membaca memori framebuffer: memori itu dipetakan write-combining, dan
//! membacanya sangat lambat.
//!
//! Crate ini tidak tahu soal hardware. Framebuffer hanyalah `&mut [u8]`
//! dengan tata letak piksel tertentu, sehingga semuanya bisa diuji di host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod font;

use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

/// Warna 24 bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

pub const DEFAULT_FOREGROUND: Rgb = Rgb::new(0xc0, 0xc0, 0xc0);
pub const DEFAULT_BACKGROUND: Rgb = Rgb::new(0x00, 0x00, 0x00);

/// Letak satu komponen warna di dalam nilai piksel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Channel {
    pub shift: u8,
    pub size: u8,
}

/// Tata letak piksel framebuffer. Nilai piksel disimpan little-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub bytes_per_pixel: usize,
    pub red: Channel,
    pub green: Channel,
    pub blue: Channel,
}

impl PixelFormat {
    /// Format paling umum: piksel 32 bit `0x00RRGGBB`.
    pub const XRGB8888: Self = Self {
        bytes_per_pixel: 4,
        red: Channel { shift: 16, size: 8 },
        green: Channel { shift: 8, size: 8 },
        blue: Channel { shift: 0, size: 8 },
    };

    fn is_valid(&self) -> bool {
        let bits = self.bytes_per_pixel as u32 * 8;
        (2..=4).contains(&self.bytes_per_pixel)
            && [self.red, self.green, self.blue].iter().all(|c| {
                (1..=8).contains(&c.size) && u32::from(c.shift) + u32::from(c.size) <= bits
            })
    }

    /// Nilai piksel untuk `color`.
    pub fn encode(&self, color: Rgb) -> u32 {
        let channel = |value: u8, c: Channel| (u32::from(value) >> (8 - c.size)) << c.shift;
        channel(color.r, self.red) | channel(color.g, self.green) | channel(color.b, self.blue)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    UnsupportedFormat,
    /// Layar lebih kecil dari satu karakter.
    TooSmall,
    /// Buffer lebih pendek dari yang dibutuhkan `pitch * height`.
    BufferTooShort,
}

/// Framebuffer linear: `height` baris piksel, masing-masing `pitch` byte.
pub struct Framebuffer<'a> {
    bytes: &'a mut [u8],
    width: usize,
    height: usize,
    pitch: usize,
    format: PixelFormat,
}

impl<'a> Framebuffer<'a> {
    pub fn new(
        bytes: &'a mut [u8],
        width: usize,
        height: usize,
        pitch: usize,
        format: PixelFormat,
    ) -> Result<Self, Error> {
        if !format.is_valid() {
            return Err(Error::UnsupportedFormat);
        }
        if width < font::WIDTH || height < font::HEIGHT {
            return Err(Error::TooSmall);
        }
        let row_bytes = width * format.bytes_per_pixel;
        if pitch < row_bytes || bytes.len() < pitch * (height - 1) + row_bytes {
            return Err(Error::BufferTooShort);
        }
        Ok(Self {
            bytes,
            width,
            height,
            pitch,
            format,
        })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    fn fill(&mut self, color: Rgb) {
        let pixel = self.format.encode(color).to_le_bytes();
        let bpp = self.format.bytes_per_pixel;
        for y in 0..self.height {
            let row = &mut self.bytes[y * self.pitch..][..self.width * bpp];
            for chunk in row.chunks_exact_mut(bpp) {
                chunk.copy_from_slice(&pixel[..bpp]);
            }
        }
    }

    /// Nilai piksel di `(x, y)`. Hanya untuk tes.
    #[cfg(test)]
    fn pixel(&self, x: usize, y: usize) -> u32 {
        let bpp = self.format.bytes_per_pixel;
        let mut value = [0; 4];
        value[..bpp].copy_from_slice(&self.bytes[y * self.pitch + x * bpp..][..bpp]);
        u32::from_le_bytes(value)
    }
}

/// Karakter yang tampil di sel. Karakter di luar ASCII yang bisa dicetak
/// disimpan sebagai [`REPLACEMENT`].
const REPLACEMENT: u8 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    byte: u8,
    fg: Rgb,
    bg: Rgb,
}

impl Cell {
    const fn blank(bg: Rgb) -> Self {
        Self {
            byte: b' ',
            fg: DEFAULT_FOREGROUND,
            bg,
        }
    }

    fn glyph(self) -> &'static [u8; font::HEIGHT] {
        match self.byte {
            0x20..=0x7e => &font::ASCII[usize::from(self.byte - font::FIRST)],
            _ => &font::REPLACEMENT,
        }
    }
}

/// Lebar tab, seperti terminal pada umumnya.
const TAB_WIDTH: usize = 8;
/// Jumlah kolom minimum yang diusahakan saat memilih skala font.
const TARGET_COLUMNS: usize = 160;
const MAX_SCALE: usize = 4;

/// Konsol teks dengan scroll.
pub struct Console<'a> {
    fb: Framebuffer<'a>,
    /// Setiap piksel font menjadi `scale` x `scale` piksel layar.
    scale: usize,
    columns: usize,
    rows: usize,
    /// Isi yang diinginkan.
    cells: Vec<Cell>,
    /// Isi yang sedang tampil di layar.
    shown: Vec<Cell>,
    column: usize,
    row: usize,
    fg: Rgb,
    bg: Rgb,
}

impl<'a> Console<'a> {
    /// Membuat konsol yang memenuhi seluruh framebuffer, lalu mengosongkan
    /// layar. Font diperbesar di layar beresolusi tinggi.
    pub fn new(mut fb: Framebuffer<'a>) -> Self {
        let scale = (fb.width / (font::WIDTH * TARGET_COLUMNS)).clamp(1, MAX_SCALE);
        let columns = fb.width / (font::WIDTH * scale);
        let rows = fb.height / (font::HEIGHT * scale);
        fb.fill(DEFAULT_BACKGROUND);
        let blank = Cell::blank(DEFAULT_BACKGROUND);
        Self {
            fb,
            scale,
            columns,
            rows,
            cells: vec![blank; columns * rows],
            shown: vec![blank; columns * rows],
            column: 0,
            row: 0,
            fg: DEFAULT_FOREGROUND,
            bg: DEFAULT_BACKGROUND,
        }
    }

    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Posisi kursor: `(kolom, baris)`.
    pub fn cursor(&self) -> (usize, usize) {
        (self.column, self.row)
    }

    pub fn set_foreground(&mut self, color: Rgb) {
        self.fg = color;
    }

    /// Isi baris `row` sebagai teks, tanpa spasi di ujung. Karakter di luar
    /// ASCII tampil sebagai `?`.
    pub fn row_text(&self, row: usize) -> alloc::string::String {
        let cells = &self.cells[row * self.columns..][..self.columns];
        let text: alloc::string::String = cells
            .iter()
            .map(|c| match c.byte {
                REPLACEMENT => '?',
                byte => char::from(byte),
            })
            .collect();
        text.trim_end().into()
    }

    pub fn write_str(&mut self, text: &str) {
        for c in text.chars() {
            self.write_char(c);
        }
    }

    /// Menulis satu byte: ASCII apa adanya, byte lain sebagai karakter
    /// pengganti.
    pub fn write_byte(&mut self, byte: u8) {
        self.write_char(char::from(byte));
    }

    fn write_char(&mut self, c: char) {
        match c {
            '\n' => self.newline(),
            '\r' => self.column = 0,
            '\t' => {
                let stop = (self.column / TAB_WIDTH + 1) * TAB_WIDTH;
                while self.column < stop.min(self.columns) {
                    self.put(b' ');
                }
            }
            '\u{8}' => self.column = self.column.saturating_sub(1),
            c if (' '..='~').contains(&c) => self.put(c as u8),
            _ => self.put(REPLACEMENT),
        }
    }

    /// Menaruh satu karakter di kursor. Kursor boleh berada tepat setelah
    /// kolom terakhir; baris baru baru dibuat saat karakter berikutnya datang
    /// (seperti terminal VT100), sehingga baris yang pas selebar layar lalu
    /// diikuti `\n` tidak menghasilkan baris kosong.
    fn put(&mut self, byte: u8) {
        if self.column == self.columns {
            self.newline();
        }
        self.cells[self.row * self.columns + self.column] = Cell {
            byte,
            fg: self.fg,
            bg: self.bg,
        };
        self.column += 1;
    }

    fn newline(&mut self) {
        self.column = 0;
        if self.row + 1 < self.rows {
            self.row += 1;
            return;
        }
        self.cells.copy_within(self.columns.., 0);
        let last = (self.rows - 1) * self.columns;
        self.cells[last..].fill(Cell::blank(self.bg));
    }

    /// Menggambar semua sel yang berubah sejak `flush` terakhir.
    pub fn flush(&mut self) {
        for index in 0..self.cells.len() {
            if self.cells[index] != self.shown[index] {
                self.draw(index);
                self.shown[index] = self.cells[index];
            }
        }
    }

    fn draw(&mut self, index: usize) {
        let cell = self.cells[index];
        let format = self.fb.format;
        let bpp = format.bytes_per_pixel;
        let fg = format.encode(cell.fg).to_le_bytes();
        let bg = format.encode(cell.bg).to_le_bytes();
        let scale = self.scale;
        let x = index % self.columns * font::WIDTH * scale;
        let y = index / self.columns * font::HEIGHT * scale;

        // Satu baris glyph disusun dulu di stack, lalu disalin utuh ke
        // setiap baris layar yang ditempatinya.
        let mut line = [0u8; font::WIDTH * MAX_SCALE * 4];
        let line = &mut line[..font::WIDTH * scale * bpp];
        for (glyph_row, &bits) in cell.glyph().iter().enumerate() {
            for (pixel, chunk) in line.chunks_exact_mut(bpp).enumerate() {
                let set = bits & (0x80 >> (pixel / scale)) != 0;
                chunk.copy_from_slice(&(if set { fg } else { bg })[..bpp]);
            }
            for sub_row in 0..scale {
                let screen_row = y + glyph_row * scale + sub_row;
                let start = screen_row * self.fb.pitch + x * bpp;
                self.fb.bytes[start..start + line.len()].copy_from_slice(line);
            }
        }
    }
}

impl fmt::Write for Console<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        Console::write_str(self, text);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: Rgb = Rgb::new(0xff, 0xff, 0xff);
    const RED: Rgb = Rgb::new(0xff, 0, 0);

    /// Framebuffer XRGB8888 di memori host, dengan pitch lebih lebar dari
    /// baris piksel seperti di hardware sungguhan.
    fn buffer(width: usize, height: usize) -> (Vec<u8>, usize) {
        let pitch = width * 4 + 64;
        (vec![0xaa; pitch * height], pitch)
    }

    fn console(bytes: &mut [u8], width: usize, height: usize, pitch: usize) -> Console<'_> {
        Console::new(Framebuffer::new(bytes, width, height, pitch, PixelFormat::XRGB8888).unwrap())
    }

    /// Memeriksa bahwa sel `(column, row)` menampilkan glyph `byte`.
    fn assert_cell(console: &Console<'_>, column: usize, row: usize, byte: u8, fg: Rgb) {
        let glyph = Cell {
            byte,
            fg,
            bg: DEFAULT_BACKGROUND,
        }
        .glyph();
        let fg = PixelFormat::XRGB8888.encode(fg);
        let bg = PixelFormat::XRGB8888.encode(DEFAULT_BACKGROUND);
        for (gy, &bits) in glyph.iter().enumerate() {
            for gx in 0..font::WIDTH {
                let expected = if bits & (0x80 >> gx) != 0 { fg } else { bg };
                let pixel = console
                    .fb
                    .pixel(column * font::WIDTH + gx, row * font::HEIGHT + gy);
                assert_eq!(pixel, expected, "cell ({column}, {row}) pixel ({gx}, {gy})");
            }
        }
    }

    #[test]
    fn pixel_formats_encode_channels() {
        assert_eq!(
            PixelFormat::XRGB8888.encode(Rgb::new(0x12, 0x34, 0x56)),
            0x0012_3456
        );
        let rgb565 = PixelFormat {
            bytes_per_pixel: 2,
            red: Channel { shift: 11, size: 5 },
            green: Channel { shift: 5, size: 6 },
            blue: Channel { shift: 0, size: 5 },
        };
        assert_eq!(rgb565.encode(WHITE), 0xffff);
        assert_eq!(rgb565.encode(RED), 0xf800);
        let bad = PixelFormat {
            bytes_per_pixel: 2,
            ..PixelFormat::XRGB8888
        };
        let mut bytes = vec![0; 4096];
        assert_eq!(
            Framebuffer::new(&mut bytes, 16, 16, 64, bad).err(),
            Some(Error::UnsupportedFormat)
        );
    }

    #[test]
    fn framebuffer_geometry_is_validated() {
        let mut bytes = vec![0; 100];
        let format = PixelFormat::XRGB8888;
        assert_eq!(
            Framebuffer::new(&mut bytes, 4, 4, 16, format).err(),
            Some(Error::TooSmall)
        );
        assert_eq!(
            Framebuffer::new(&mut bytes, 16, 16, 64, format).err(),
            Some(Error::BufferTooShort)
        );
        assert_eq!(
            Framebuffer::new(&mut bytes, 16, 16, 32, format).err(),
            Some(Error::BufferTooShort)
        );
    }

    #[test]
    fn new_console_clears_the_screen_and_fits_the_grid() {
        let (mut bytes, pitch) = buffer(100, 50);
        let console = console(&mut bytes, 100, 50, pitch);
        assert_eq!((console.columns(), console.rows()), (12, 3));
        assert_eq!(console.fb.pixel(99, 49), 0);
        // Byte padding di ujung setiap baris tidak disentuh.
        assert_eq!(console.fb.bytes[100 * 4], 0xaa);
    }

    #[test]
    fn text_is_drawn_with_the_current_colors() {
        let (mut bytes, pitch) = buffer(80, 32);
        let mut console = console(&mut bytes, 80, 32, pitch);
        console.write_str("Hi");
        console.set_foreground(RED);
        console.write_str("!\u{e9}");
        console.flush();
        assert_cell(&console, 0, 0, b'H', DEFAULT_FOREGROUND);
        assert_cell(&console, 1, 0, b'i', DEFAULT_FOREGROUND);
        assert_cell(&console, 2, 0, b'!', RED);
        assert_cell(&console, 3, 0, REPLACEMENT, RED);
        assert_eq!(console.row_text(0), "Hi!?");
        assert_eq!(console.cursor(), (4, 0));
    }

    #[test]
    fn control_characters_move_the_cursor() {
        let (mut bytes, pitch) = buffer(160, 48);
        let mut console = console(&mut bytes, 160, 48, pitch);
        console.write_str("ab\tc");
        assert_eq!(console.cursor(), (9, 0));
        // `\r` ke kolom 0, `X` ditimpa `Y`; `b` di kolom 1 tidak tersentuh.
        console.write_str("\rX\u{8}\u{8}Y\nnext");
        assert_eq!(console.row_text(0), "Yb      c");
        assert_eq!(console.row_text(1), "next");
    }

    #[test]
    fn long_lines_wrap_without_extra_blank_lines() {
        let (mut bytes, pitch) = buffer(32, 48);
        let mut console = console(&mut bytes, 32, 48, pitch);
        // Tepat selebar layar lalu `\n`: tidak ada baris kosong.
        console.write_str("abcd\nefghij");
        assert_eq!(console.row_text(0), "abcd");
        assert_eq!(console.row_text(1), "efgh");
        assert_eq!(console.row_text(2), "ij");
    }

    #[test]
    fn writing_past_the_last_row_scrolls() {
        let (mut bytes, pitch) = buffer(32, 48);
        let mut console = console(&mut bytes, 32, 48, pitch);
        // 4 kolom x 3 baris: "three" terlipat, jadi layar scroll dua kali.
        console.write_str("one\ntwo\nthree\nfour");
        console.flush();
        assert_eq!(console.row_text(0), "thre");
        assert_eq!(console.row_text(1), "e");
        assert_eq!(console.row_text(2), "four");
        assert_cell(&console, 0, 0, b't', DEFAULT_FOREGROUND);

        // Baris yang keluar dari atas layar hilang dari grid. Layar baru
        // berubah setelah `flush`.
        console.write_str("\n");
        assert_eq!(console.row_text(0), "e");
        assert_eq!(console.row_text(2), "");
        assert_cell(&console, 0, 0, b't', DEFAULT_FOREGROUND);
        console.flush();
        assert_cell(&console, 0, 0, b'e', DEFAULT_FOREGROUND);
        assert_cell(&console, 0, 2, b' ', DEFAULT_FOREGROUND);
    }

    #[test]
    fn incremental_flushes_match_a_full_redraw() {
        let text: String = (0..40)
            .map(|i| format!("line {i}: {}\n", "x".repeat(i % 23)))
            .collect();

        let (mut incremental, pitch) = buffer(120, 64);
        let mut a = console(&mut incremental, 120, 64, pitch);
        for (i, chunk) in text.as_bytes().chunks(7).enumerate() {
            if i % 5 == 0 {
                a.set_foreground(if i % 2 == 0 { RED } else { WHITE });
            }
            a.write_str(core::str::from_utf8(chunk).unwrap());
            a.flush();
        }

        // Konsol kedua mendapat grid akhir yang sama, lalu menggambar
        // semuanya sekaligus.
        let (mut full, _) = buffer(120, 64);
        let mut b = console(&mut full, 120, 64, pitch);
        b.cells.copy_from_slice(&a.cells);
        b.flush();
        drop((a, b));
        assert!(
            incremental == full,
            "incremental redraw differs from a full redraw"
        );
    }

    #[test]
    fn scale_grows_on_wide_screens_and_24_bit_pixels_work() {
        let format = PixelFormat {
            bytes_per_pixel: 3,
            ..PixelFormat::XRGB8888
        };
        let (width, height) = (2560, 40);
        let pitch = width * 3;
        let mut bytes = vec![0; pitch * height];
        let mut console =
            Console::new(Framebuffer::new(&mut bytes, width, height, pitch, format).unwrap());
        assert_eq!(
            (console.scale, console.columns(), console.rows()),
            (2, 160, 1)
        );
        console.write_str("A");
        console.flush();
        // Baris ketiga glyph 'A' (0x7c): piksel font 1-5 menyala, masing-masing
        // dua piksel layar.
        let row = 2 * 2;
        let pixel = |x: usize| console.fb.pixel(x, row);
        assert_eq!(pixel(0), 0);
        assert_eq!(pixel(2), 0x00c0_c0c0);
        assert_eq!(pixel(11), 0x00c0_c0c0);
        assert_eq!(pixel(12), 0);
    }
}

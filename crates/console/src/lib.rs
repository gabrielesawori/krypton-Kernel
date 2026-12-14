//! Konsol teks di atas framebuffer linear.
//!
//! Teks disimpan sebagai grid sel (karakter dan warna). Menulis hanya
//! mengubah grid; [`Console::flush`] lalu menggambar sel yang berbeda dari
//! yang sudah tampil. Scroll menggeser grid, jadi sel yang isinya kebetulan
//! tetap sama (misalnya kosong) tidak digambar ulang. Konsol tidak pernah
//! membaca memori framebuffer: memori itu dipetakan write-combining, dan
//! membacanya sangat lambat.
//!
//! Konsol ini sekaligus terminal: ia mengurai escape ANSI/VT100 yang umum
//! dipakai program (lihat [`Console`]) dan menampilkan kursor.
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
    fn glyph(self) -> &'static [u8; font::HEIGHT] {
        match self.byte {
            0x20..=0x7e => &font::ASCII[usize::from(self.byte - font::FIRST)],
            _ => &font::REPLACEMENT,
        }
    }
}

/// Palet 16 warna konsol Linux (VGA): 8 warna dasar, lalu versi terangnya.
const PALETTE: [Rgb; 16] = [
    Rgb::new(0x00, 0x00, 0x00),
    Rgb::new(0xaa, 0x00, 0x00),
    Rgb::new(0x00, 0xaa, 0x00),
    Rgb::new(0xaa, 0x55, 0x00),
    Rgb::new(0x00, 0x00, 0xaa),
    Rgb::new(0xaa, 0x00, 0xaa),
    Rgb::new(0x00, 0xaa, 0xaa),
    Rgb::new(0xaa, 0xaa, 0xaa),
    Rgb::new(0x55, 0x55, 0x55),
    Rgb::new(0xff, 0x55, 0x55),
    Rgb::new(0x55, 0xff, 0x55),
    Rgb::new(0xff, 0xff, 0x55),
    Rgb::new(0x55, 0x55, 0xff),
    Rgb::new(0xff, 0x55, 0xff),
    Rgb::new(0x55, 0xff, 0xff),
    Rgb::new(0xff, 0xff, 0xff),
];

/// Warna ke-`index` dari 256 warna xterm: 16 warna palet, kubus 6x6x6, lalu
/// 24 tingkat abu-abu.
fn indexed_color(index: u8) -> Rgb {
    match index {
        0..=15 => PALETTE[usize::from(index)],
        16..=231 => {
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            let i = index - 16;
            Rgb::new(level(i / 36), level(i / 6 % 6), level(i % 6))
        }
        _ => {
            let v = 8 + (index - 232) * 10;
            Rgb::new(v, v, v)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
    Default,
    /// Salah satu dari 256 warna xterm.
    Indexed(u8),
    Rgb(Rgb),
}

/// Atribut untuk karakter berikutnya: warna dan gaya dari escape SGR, atau
/// warna yang dipasang langsung dengan [`Console::set_foreground`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    fg: Color,
    bg: Color,
    bold: bool,
    reverse: bool,
}

impl Attributes {
    pub const DEFAULT: Self = Self {
        fg: Color::Default,
        bg: Color::Default,
        bold: false,
        reverse: false,
    };

    /// Warna depan dan belakang yang benar-benar digambar.
    fn colors(&self) -> (Rgb, Rgb) {
        let fg = match self.fg {
            // Seperti konsol Linux, teks tebal memakai versi terang warnanya.
            Color::Default if self.bold => PALETTE[15],
            Color::Default => DEFAULT_FOREGROUND,
            Color::Indexed(i) if self.bold && i < 8 => PALETTE[usize::from(i) + 8],
            Color::Indexed(i) => indexed_color(i),
            Color::Rgb(rgb) => rgb,
        };
        let bg = match self.bg {
            Color::Default => DEFAULT_BACKGROUND,
            Color::Indexed(i) => indexed_color(i),
            Color::Rgb(rgb) => rgb,
        };
        if self.reverse { (bg, fg) } else { (fg, bg) }
    }
}

/// Lebar tab, seperti terminal pada umumnya.
const TAB_WIDTH: usize = 8;
/// Jumlah kolom minimum yang diusahakan saat memilih skala font.
const TARGET_COLUMNS: usize = 160;
const MAX_SCALE: usize = 4;
/// Tinggi kursor garis bawah, dalam baris piksel font.
const CURSOR_HEIGHT: usize = 2;
/// Paling banyak parameter angka dalam satu escape CSI.
const MAX_PARAMS: usize = 16;

/// Posisi pengurai escape sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ground,
    /// Setelah ESC.
    Escape,
    /// `ESC (` dan sejenisnya: satu byte berikutnya (set karakter) diabaikan.
    Charset,
    /// Setelah `ESC [`.
    Csi,
    /// `ESC ]` (misalnya judul jendela): diabaikan sampai BEL atau `ESC \`.
    Osc,
    /// ESC di dalam OSC.
    OscEscape,
    /// Di tengah karakter UTF-8; isinya sisa byte lanjutan.
    Utf8(u8),
}

/// Konsol teks dengan scroll, yang juga berperan sebagai terminal.
///
/// Byte yang ditulis diurai seperti terminal konsol Linux: karakter kontrol
/// (`\n` berarti CR+LF), UTF-8 (karakter di luar ASCII tampil sebagai
/// pengganti), dan subset escape ANSI/VT100: gerak kursor (`CUU`, `CUD`,
/// `CUF`, `CUB`, `CUP`, `CHA`, `VPA`), hapus layar dan baris (`ED`, `EL`,
/// `ECH`), sisip dan hapus karakter atau baris (`ICH`, `DCH`, `IL`, `DL`),
/// scroll dan wilayah scroll (`SU`, `SD`, `DECSTBM`, `IND`, `RI`), warna SGR
/// (16, 256, dan 24 bit, tebal, terbalik), simpan dan pulihkan kursor,
/// tampil atau sembunyikan kursor (`DECTCEM`), dan reset (`RIS`). Escape
/// lain dibuang tanpa tampil. Laporan ke program (misalnya posisi kursor)
/// belum didukung.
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
    /// Kolom kursor. Boleh sama dengan `columns`: baris baru baru dibuat
    /// saat karakter berikutnya datang (seperti VT100), sehingga baris yang
    /// pas selebar layar lalu diikuti `\n` tidak menghasilkan baris kosong.
    column: usize,
    row: usize,
    attrs: Attributes,
    /// Batas atas dan bawah wilayah scroll (inklusif).
    top: usize,
    bottom: usize,
    saved: (usize, usize, Attributes),
    cursor_visible: bool,
    /// Sel tempat kursor sedang tergambar.
    cursor_shown: Option<usize>,
    state: State,
    params: [u16; MAX_PARAMS],
    param_count: usize,
    /// CSI dengan penanda privat (`?`, `>`, ...), misalnya `ESC [ ? 25 l`.
    private: bool,
}

impl<'a> Console<'a> {
    /// Membuat konsol yang memenuhi seluruh framebuffer, lalu mengosongkan
    /// layar. Font diperbesar di layar beresolusi tinggi.
    pub fn new(mut fb: Framebuffer<'a>) -> Self {
        let scale = (fb.width / (font::WIDTH * TARGET_COLUMNS)).clamp(1, MAX_SCALE);
        let columns = fb.width / (font::WIDTH * scale);
        let rows = fb.height / (font::HEIGHT * scale);
        fb.fill(DEFAULT_BACKGROUND);
        let (fg, bg) = Attributes::DEFAULT.colors();
        let blank = Cell { byte: b' ', fg, bg };
        Self {
            fb,
            scale,
            columns,
            rows,
            cells: vec![blank; columns * rows],
            shown: vec![blank; columns * rows],
            column: 0,
            row: 0,
            attrs: Attributes::DEFAULT,
            top: 0,
            bottom: rows - 1,
            saved: (0, 0, Attributes::DEFAULT),
            cursor_visible: true,
            cursor_shown: None,
            state: State::Ground,
            params: [0; MAX_PARAMS],
            param_count: 0,
            private: false,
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
        self.attrs.fg = Color::Rgb(color);
    }

    /// Atribut sekarang, misalnya untuk dipulihkan setelah menulis log
    /// berwarna di tengah output program.
    pub fn attributes(&self) -> Attributes {
        self.attrs
    }

    pub fn set_attributes(&mut self, attrs: Attributes) {
        self.attrs = attrs;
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
        self.write_bytes(text.as_bytes());
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_byte(byte);
        }
    }

    /// Mengolah satu byte output: karakter, kontrol, atau bagian escape.
    pub fn write_byte(&mut self, byte: u8) {
        match self.state {
            State::Ground => self.ground(byte),
            State::Utf8(remaining) => {
                if byte & 0xc0 == 0x80 {
                    if remaining == 1 {
                        self.state = State::Ground;
                        self.put(REPLACEMENT);
                    } else {
                        self.state = State::Utf8(remaining - 1);
                    }
                } else {
                    // Urutan UTF-8 terpotong.
                    self.state = State::Ground;
                    self.put(REPLACEMENT);
                    self.ground(byte);
                }
            }
            State::Escape => self.escape(byte),
            State::Charset => self.state = State::Ground,
            State::Csi => self.csi(byte),
            State::Osc => match byte {
                0x07 => self.state = State::Ground,
                0x1b => self.state = State::OscEscape,
                _ => {}
            },
            State::OscEscape => {
                if byte == b'\\' {
                    self.state = State::Ground;
                } else {
                    self.escape(byte);
                }
            }
        }
    }

    fn ground(&mut self, byte: u8) {
        match byte {
            0x20..=0x7e => self.put(byte),
            b'\n' | 0x0b | 0x0c => {
                self.column = 0;
                self.line_feed();
            }
            b'\r' => self.column = 0,
            b'\t' => {
                if self.column < self.columns {
                    let stop = (self.column / TAB_WIDTH + 1) * TAB_WIDTH;
                    self.column = stop.min(self.columns - 1);
                }
            }
            0x08 => self.column = self.column.saturating_sub(1),
            0x1b => self.state = State::Escape,
            0xc2..=0xdf => self.state = State::Utf8(1),
            0xe0..=0xef => self.state = State::Utf8(2),
            0xf0..=0xf4 => self.state = State::Utf8(3),
            0x80..=0xff => self.put(REPLACEMENT),
            // BEL dan kontrol C0 lainnya tidak tampil.
            _ => {}
        }
    }

    fn escape(&mut self, byte: u8) {
        self.state = State::Ground;
        match byte {
            b'[' => {
                self.state = State::Csi;
                self.params = [0; MAX_PARAMS];
                self.param_count = 0;
                self.private = false;
            }
            b']' => self.state = State::Osc,
            b'(' | b')' | b'*' | b'+' | b'#' => self.state = State::Charset,
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.line_feed(),
            b'E' => {
                self.column = 0;
                self.line_feed();
            }
            b'M' => self.reverse_line_feed(),
            b'c' => self.reset(),
            _ => {}
        }
    }

    fn csi(&mut self, byte: u8) {
        match byte {
            b'0'..=b'9' => {
                self.param_count = self.param_count.max(1);
                let param = &mut self.params[self.param_count - 1];
                *param = param
                    .saturating_mul(10)
                    .saturating_add(u16::from(byte - b'0'));
            }
            b';' | b':' => {
                self.param_count = (self.param_count.max(1) + 1).min(MAX_PARAMS);
            }
            b'<'..=b'?' => self.private = true,
            0x40..=0x7e => {
                self.state = State::Ground;
                self.dispatch(byte);
            }
            0x18 | 0x1a => self.state = State::Ground,
            0x1b => self.state = State::Escape,
            // Byte perantara dan kontrol di tengah CSI diabaikan.
            _ => {}
        }
    }

    /// Parameter ke-`index`; `default` jika tidak ada atau nol.
    fn param(&self, index: usize, default: usize) -> usize {
        match self.params[..self.param_count].get(index) {
            Some(&value) if value != 0 => usize::from(value),
            _ => default,
        }
    }

    fn dispatch(&mut self, command: u8) {
        if self.private {
            if matches!(command, b'h' | b'l') && self.params[..self.param_count].contains(&25) {
                self.cursor_visible = command == b'h';
            }
            return;
        }
        if command != b'm' {
            // Perintah apa pun selain warna mengakhiri "baris penuh".
            self.column = self.column.min(self.columns - 1);
        }
        let n = self.param(0, 1);
        let (last_row, last_column) = (self.rows - 1, self.columns - 1);
        match command {
            b'A' => self.row = self.row.saturating_sub(n),
            b'B' | b'e' => self.row = (self.row + n).min(last_row),
            b'C' | b'a' => self.column = (self.column + n).min(last_column),
            b'D' => self.column = self.column.saturating_sub(n),
            b'E' => {
                self.row = (self.row + n).min(last_row);
                self.column = 0;
            }
            b'F' => {
                self.row = self.row.saturating_sub(n);
                self.column = 0;
            }
            b'G' | b'`' => self.column = (n - 1).min(last_column),
            b'd' => self.row = (n - 1).min(last_row),
            b'H' | b'f' => {
                self.row = (self.param(0, 1) - 1).min(last_row);
                self.column = (self.param(1, 1) - 1).min(last_column);
            }
            b'J' => self.erase_display(self.param(0, 0)),
            b'K' => self.erase_line(self.param(0, 0)),
            b'X' => {
                let start = self.row * self.columns + self.column;
                let end = self.row * self.columns + (self.column + n).min(self.columns);
                self.erase(start..end);
            }
            b'P' => self.delete_chars(n),
            b'@' => self.insert_chars(n),
            b'L' if (self.top..=self.bottom).contains(&self.row) => {
                self.scroll_down(self.row, self.bottom, n);
                self.column = 0;
            }
            b'M' if (self.top..=self.bottom).contains(&self.row) => {
                self.scroll_up(self.row, self.bottom, n);
                self.column = 0;
            }
            b'S' => self.scroll_up(self.top, self.bottom, n),
            b'T' => self.scroll_down(self.top, self.bottom, n),
            b'm' => self.select_graphic_rendition(),
            b'r' => {
                let top = self.param(0, 1) - 1;
                let bottom = self.param(1, self.rows) - 1;
                if top < bottom && bottom < self.rows {
                    (self.top, self.bottom) = (top, bottom);
                    (self.column, self.row) = (0, 0);
                }
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn select_graphic_rendition(&mut self) {
        let params = &self.params[..self.param_count.max(1)];
        let mut attrs = self.attrs;
        let mut i = 0;
        while let Some(&param) = params.get(i) {
            match param {
                0 => attrs = Attributes::DEFAULT,
                1 => attrs.bold = true,
                22 => attrs.bold = false,
                7 => attrs.reverse = true,
                27 => attrs.reverse = false,
                30..=37 => attrs.fg = Color::Indexed(param as u8 - 30),
                39 => attrs.fg = Color::Default,
                40..=47 => attrs.bg = Color::Indexed(param as u8 - 40),
                49 => attrs.bg = Color::Default,
                90..=97 => attrs.fg = Color::Indexed(param as u8 - 90 + 8),
                100..=107 => attrs.bg = Color::Indexed(param as u8 - 100 + 8),
                38 | 48 => {
                    let channel = |j: usize| params.get(j).map(|&v| v.min(255) as u8);
                    let color = match params.get(i + 1) {
                        Some(5) => channel(i + 2).map(|index| (Color::Indexed(index), 2)),
                        Some(2) => match (channel(i + 2), channel(i + 3), channel(i + 4)) {
                            (Some(r), Some(g), Some(b)) => Some((Color::Rgb(Rgb::new(r, g, b)), 4)),
                            _ => None,
                        },
                        _ => None,
                    };
                    let Some((color, used)) = color else {
                        break;
                    };
                    if param == 38 {
                        attrs.fg = color;
                    } else {
                        attrs.bg = color;
                    }
                    i += used;
                }
                // Garis bawah, kedip, dan gaya lain belum digambar.
                _ => {}
            }
            i += 1;
        }
        self.attrs = attrs;
    }

    fn save_cursor(&mut self) {
        self.saved = (self.column, self.row, self.attrs);
    }

    fn restore_cursor(&mut self) {
        let (column, row, attrs) = self.saved;
        self.column = column.min(self.columns);
        self.row = row.min(self.rows - 1);
        self.attrs = attrs;
    }

    /// `ESC c`: kembali ke keadaan awal dan mengosongkan layar.
    fn reset(&mut self) {
        self.attrs = Attributes::DEFAULT;
        (self.top, self.bottom) = (0, self.rows - 1);
        self.saved = (0, 0, Attributes::DEFAULT);
        self.cursor_visible = true;
        (self.column, self.row) = (0, 0);
        self.erase(0..self.cells.len());
    }

    /// Sel kosong dengan warna latar sekarang.
    fn blank(&self) -> Cell {
        let (fg, bg) = self.attrs.colors();
        Cell { byte: b' ', fg, bg }
    }

    fn erase(&mut self, range: core::ops::Range<usize>) {
        let blank = self.blank();
        self.cells[range].fill(blank);
    }

    fn erase_display(&mut self, mode: usize) {
        let cursor = self.row * self.columns + self.column;
        match mode {
            0 => self.erase(cursor..self.cells.len()),
            1 => self.erase(0..cursor + 1),
            2 | 3 => self.erase(0..self.cells.len()),
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: usize) {
        let start = self.row * self.columns;
        let cursor = start + self.column;
        match mode {
            0 => self.erase(cursor..start + self.columns),
            1 => self.erase(start..cursor + 1),
            2 => self.erase(start..start + self.columns),
            _ => {}
        }
    }

    fn delete_chars(&mut self, n: usize) {
        let line = self.row * self.columns;
        let n = n.min(self.columns - self.column);
        self.cells.copy_within(
            line + self.column + n..line + self.columns,
            line + self.column,
        );
        self.erase(line + self.columns - n..line + self.columns);
    }

    fn insert_chars(&mut self, n: usize) {
        let line = self.row * self.columns;
        let n = n.min(self.columns - self.column);
        self.cells.copy_within(
            line + self.column..line + self.columns - n,
            line + self.column + n,
        );
        self.erase(line + self.column..line + self.column + n);
    }

    /// Menggeser baris `top..=bottom` ke atas sebanyak `n`.
    fn scroll_up(&mut self, top: usize, bottom: usize, n: usize) {
        let n = n.min(bottom + 1 - top);
        let columns = self.columns;
        self.cells
            .copy_within((top + n) * columns..(bottom + 1) * columns, top * columns);
        self.erase((bottom + 1 - n) * columns..(bottom + 1) * columns);
    }

    /// Menggeser baris `top..=bottom` ke bawah sebanyak `n`.
    fn scroll_down(&mut self, top: usize, bottom: usize, n: usize) {
        let n = n.min(bottom + 1 - top);
        let columns = self.columns;
        self.cells.copy_within(
            top * columns..(bottom + 1 - n) * columns,
            (top + n) * columns,
        );
        self.erase(top * columns..(top + n) * columns);
    }

    /// Turun satu baris; di batas bawah wilayah scroll, isinya digeser.
    fn line_feed(&mut self) {
        if self.row == self.bottom {
            self.scroll_up(self.top, self.bottom, 1);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn reverse_line_feed(&mut self) {
        if self.row == self.top {
            self.scroll_down(self.top, self.bottom, 1);
        } else {
            self.row = self.row.saturating_sub(1);
        }
    }

    /// Menaruh satu karakter di kursor, dengan pindah baris tertunda.
    fn put(&mut self, byte: u8) {
        if self.column >= self.columns {
            self.column = 0;
            self.line_feed();
        }
        let (fg, bg) = self.attrs.colors();
        self.cells[self.row * self.columns + self.column] = Cell { byte, fg, bg };
        self.column += 1;
    }

    /// Menggambar semua sel yang berubah sejak `flush` terakhir, beserta
    /// kursor jika tampil.
    pub fn flush(&mut self) {
        let cursor = self
            .cursor_visible
            .then(|| self.row * self.columns + self.column.min(self.columns - 1));
        for index in 0..self.cells.len() {
            let has_cursor = cursor == Some(index);
            let had_cursor = self.cursor_shown == Some(index);
            if self.cells[index] != self.shown[index] || has_cursor != had_cursor {
                self.draw(index, has_cursor);
                self.shown[index] = self.cells[index];
            }
        }
        self.cursor_shown = cursor;
    }

    fn draw(&mut self, index: usize, cursor: bool) {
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
            // Kursor: garis bawah setebal `CURSOR_HEIGHT` dengan warna teks.
            let bits = if cursor && glyph_row >= font::HEIGHT - CURSOR_HEIGHT {
                0xff
            } else {
                bits
            };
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
        // Kursor disembunyikan supaya sel kosong benar-benar kosong.
        console.write_str("\x1b[?25lone\ntwo\nthree\nfour");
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
        (b.column, b.row) = (a.column, a.row);
        b.flush();
        drop((a, b));
        assert!(
            incremental == full,
            "incremental redraw differs from a full redraw"
        );
    }

    /// Konsol 8 kolom x 4 baris berisi `text`.
    fn terminal<'a>(bytes: &'a mut Vec<u8>, text: &str) -> Console<'a> {
        let (buffer, pitch) = buffer(64, 64);
        *bytes = buffer;
        let mut console = console(bytes, 64, 64, pitch);
        console.write_str(text);
        console
    }

    fn rows(console: &Console<'_>) -> Vec<String> {
        (0..console.rows()).map(|r| console.row_text(r)).collect()
    }

    #[test]
    fn escapes_move_the_cursor_and_erase() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "abcdefgh\x1b[2;3Hxy\x1b[1;5H\x1b[K");
        assert_eq!(rows(&t), ["abcd", "  xy", "", ""]);
        assert_eq!(t.cursor(), (4, 0));
        // Gerak relatif berhenti di tepi layar; parameter kosong atau nol
        // berarti satu.
        t.write_str("\x1b[9B\x1b[0C\x1b[2D!\x1b[A\x1b[G?");
        assert_eq!(rows(&t), ["abcd", "  xy", "?", "   !"]);
        t.write_str("\x1b[2;3H\x1b[1K\x1b[4;1H\x1b[2K");
        assert_eq!(rows(&t), ["abcd", "   y", "?", ""]);
        // ED 0 dari kursor ke akhir layar, ED 2 seluruh layar tanpa
        // memindah kursor.
        t.write_str("\x1b[1;3H\x1b[J");
        assert_eq!(rows(&t), ["ab", "", "", ""]);
        t.write_str("\x1b[2J");
        assert_eq!(rows(&t), ["", "", "", ""]);
        assert_eq!(t.cursor(), (2, 0));
    }

    #[test]
    fn characters_and_lines_are_inserted_and_deleted() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "abcdef\x1b[1;3H\x1b[2P");
        assert_eq!(t.row_text(0), "abef");
        t.write_str("\x1b[@");
        assert_eq!(t.row_text(0), "ab ef");
        t.write_str("\x1b[2Cx\x1b[1;3H\x1b[2X");
        assert_eq!(t.row_text(0), "ab  x");
        t.write_str("\x1b[2;1H2\r\n3\r\n4\x1b[2;1H\x1b[L");
        assert_eq!(rows(&t), ["ab  x", "", "2", "3"]);
        t.write_str("\x1b[2M");
        assert_eq!(rows(&t), ["ab  x", "3", "", ""]);
    }

    #[test]
    fn scrolling_stays_inside_the_scroll_region() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "1\n2\n3\n4\x1b[2;3r");
        assert_eq!(t.cursor(), (0, 0));
        // Baris baru di batas bawah wilayah hanya menggeser baris 2-3.
        t.write_str("\x1b[3;1H\nx");
        assert_eq!(rows(&t), ["1", "3", "x", "4"]);
        // Reverse index di batas atas menggeser wilayah ke bawah.
        t.write_str("\x1b[2;1H\x1bMy");
        assert_eq!(rows(&t), ["1", "y", "3", "4"]);
        t.write_str("\x1b[S");
        assert_eq!(rows(&t), ["1", "3", "", "4"]);
        t.write_str("\x1b[r\x1b[4;1H\n");
        assert_eq!(rows(&t), ["3", "", "4", ""]);
    }

    #[test]
    fn sgr_sets_colors_and_styles() {
        let mut bytes = Vec::new();
        let t = terminal(
            &mut bytes,
            "\x1b[31mr\x1b[1;32mg\x1b[0;7mv\x1b[27;38;5;196;48;2;1;2;3mx\x1b[mz\x1b[94;101mb",
        );
        let cell = |i: usize| (t.cells[i].fg, t.cells[i].bg);
        assert_eq!(cell(0), (PALETTE[1], DEFAULT_BACKGROUND));
        // Tebal memakai versi terang.
        assert_eq!(cell(1), (PALETTE[10], DEFAULT_BACKGROUND));
        assert_eq!(cell(2), (DEFAULT_BACKGROUND, DEFAULT_FOREGROUND));
        assert_eq!(cell(3), (Rgb::new(0xff, 0, 0), Rgb::new(1, 2, 3)));
        assert_eq!(cell(4), (DEFAULT_FOREGROUND, DEFAULT_BACKGROUND));
        assert_eq!(cell(5), (PALETTE[12], PALETTE[9]));
        assert_eq!(indexed_color(16), Rgb::new(0, 0, 0));
        assert_eq!(indexed_color(110), Rgb::new(0x87, 0xaf, 0xd7));
        assert_eq!(indexed_color(255), Rgb::new(0xee, 0xee, 0xee));
    }

    #[test]
    fn erasing_uses_the_current_background() {
        let mut bytes = Vec::new();
        let t = terminal(&mut bytes, "\x1b[44m\x1b[2K");
        assert!(t.cells[..8].iter().all(|c| c.bg == PALETTE[4]));
        assert_eq!(t.cells[8].bg, DEFAULT_BACKGROUND);
    }

    #[test]
    fn cursor_is_saved_restored_and_reset() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "ab\x1b7\x1b[31mcd\x1b8X\x1b[2;2H\x1b[sz\x1b[uw");
        assert_eq!(rows(&t), ["abXd", " w", "", ""]);
        // `X` memakai atribut yang disimpan bersama posisi kursor.
        assert_eq!(t.cells[2].fg, DEFAULT_FOREGROUND);
        t.write_str("\x1b[31m\x1bc");
        assert_eq!(rows(&t), ["", "", "", ""]);
        assert_eq!(t.cursor(), (0, 0));
        assert_eq!(t.attributes(), Attributes::DEFAULT);
    }

    #[test]
    fn utf8_and_unsupported_escapes_do_not_leak_onto_the_screen() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "a\u{e9}\u{1f408}b");
        assert_eq!(t.row_text(0), "a??b");
        t.write_bytes(b"\x1b]0;title\x07c\x1b]2;x\x1b\\d\x1b(Be\x1b[?1049h\x1b[>0cf\x07");
        assert_eq!(t.row_text(0), "a??bcdef");
        // Urutan UTF-8 yang terpotong menjadi satu karakter pengganti.
        t.write_bytes(b"\r\n\xe2\x82x\xff");
        assert_eq!(t.row_text(1), "?x?");
    }

    #[test]
    fn the_cursor_is_drawn_and_can_be_hidden() {
        let mut bytes = Vec::new();
        let mut t = terminal(&mut bytes, "ab");
        t.flush();
        let fg = PixelFormat::XRGB8888.encode(DEFAULT_FOREGROUND);
        let bottom = font::HEIGHT - 1;
        let underline = |t: &Console<'_>, column: usize| {
            (0..font::WIDTH).all(|x| t.fb.pixel(column * font::WIDTH + x, bottom) == fg)
        };
        assert!(underline(&t, 2));
        // Kursor pindah: sel lama digambar ulang tanpa garis.
        t.write_str("\x08");
        t.flush();
        assert!(underline(&t, 1) && !underline(&t, 2));
        t.write_str("\x1b[?25l");
        t.flush();
        assert!(!underline(&t, 1));
        assert_cell(&t, 1, 0, b'b', DEFAULT_FOREGROUND);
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

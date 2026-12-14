//! Line discipline terminal dan `termios`, mengikuti perilaku `n_tty` di
//! Linux.
//!
//! [`LineDiscipline`] menerima byte dari perangkat (keyboard, serial), lalu
//! memutuskan apa yang di-echo, apa yang menjadi sinyal (`^C`), dan apa yang
//! siap dibaca program:
//! - **mode kanonik** (`ICANON`): input dikumpulkan per baris dengan
//!   penyuntingan (erase, `^U`, `^W`); satu `read` mengembalikan paling
//!   banyak satu baris, dan `^D` di awal baris berarti akhir file;
//! - **mode raw**: setiap byte langsung bisa dibaca, sesuai `VMIN`.
//!
//! Crate ini tidak tahu soal perangkat, jadi seluruhnya bisa diuji di host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;

/// Nilai flag dan indeks `c_cc`, sama dengan Linux.
pub mod flags {
    pub const ISTRIP: u32 = 0o40;
    pub const INLCR: u32 = 0o100;
    pub const IGNCR: u32 = 0o200;
    pub const ICRNL: u32 = 0o400;
    pub const IXON: u32 = 0o2000;
    pub const IUTF8: u32 = 0o40000;

    pub const OPOST: u32 = 0o1;
    pub const ONLCR: u32 = 0o4;

    pub const B38400: u32 = 0o17;
    pub const CS8: u32 = 0o60;
    pub const CREAD: u32 = 0o200;
    pub const HUPCL: u32 = 0o2000;

    pub const ISIG: u32 = 0o1;
    pub const ICANON: u32 = 0o2;
    pub const ECHO: u32 = 0o10;
    pub const ECHOE: u32 = 0o20;
    pub const ECHOK: u32 = 0o40;
    pub const ECHONL: u32 = 0o100;
    pub const ECHOCTL: u32 = 0o1000;
    pub const ECHOKE: u32 = 0o4000;
    pub const IEXTEN: u32 = 0o100000;

    pub const VINTR: usize = 0;
    pub const VQUIT: usize = 1;
    pub const VERASE: usize = 2;
    pub const VKILL: usize = 3;
    pub const VEOF: usize = 4;
    pub const VTIME: usize = 5;
    pub const VMIN: usize = 6;
    pub const VSUSP: usize = 10;
    pub const VEOL: usize = 11;
    pub const VREPRINT: usize = 12;
    pub const VWERASE: usize = 14;
    pub const VEOL2: usize = 16;
}

use flags::*;

/// Jumlah karakter kontrol di `struct termios` kernel Linux.
pub const NCCS: usize = 19;
/// Panjang baris kanonik terpanjang, seperti `N_TTY_BUF_SIZE` - 1.
pub const MAX_LINE: usize = 4095;

/// `struct termios` milik ABI kernel Linux (dipakai `TCGETS`/`TCSETS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Termios {
    pub iflag: u32,
    pub oflag: u32,
    pub cflag: u32,
    pub lflag: u32,
    pub line: u8,
    pub cc: [u8; NCCS],
}

impl Termios {
    /// Ukuran struct di memori user.
    pub const SIZE: usize = 36;

    /// Pengaturan awal terminal Linux (`stty sane`).
    pub const DEFAULT: Self = Self {
        iflag: ICRNL | IXON | IUTF8,
        oflag: OPOST | ONLCR,
        cflag: B38400 | CS8 | CREAD | HUPCL,
        lflag: ISIG | ICANON | ECHO | ECHOE | ECHOK | ECHOCTL | ECHOKE | IEXTEN,
        line: 0,
        cc: [
            0x03, // VINTR  ^C
            0x1c, // VQUIT  ^\
            0x7f, // VERASE DEL
            0x15, // VKILL  ^U
            0x04, // VEOF   ^D
            0,    // VTIME
            1,    // VMIN
            0,    // VSWTC
            0x11, // VSTART ^Q
            0x13, // VSTOP  ^S
            0x1a, // VSUSP  ^Z
            0,    // VEOL
            0x12, // VREPRINT ^R
            0x0f, // VDISCARD ^O
            0x17, // VWERASE ^W
            0x16, // VLNEXT ^V
            0,    // VEOL2
            0, 0,
        ],
    };

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        for (i, value) in [self.iflag, self.oflag, self.cflag, self.lflag]
            .into_iter()
            .enumerate()
        {
            bytes[i * 4..i * 4 + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes[16] = self.line;
        bytes[17..17 + NCCS].copy_from_slice(&self.cc);
        bytes
    }

    pub fn from_bytes(bytes: &[u8; Self::SIZE]) -> Self {
        let word = |i: usize| u32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap());
        let mut cc = [0; NCCS];
        cc.copy_from_slice(&bytes[17..17 + NCCS]);
        Self {
            iflag: word(0),
            oflag: word(1),
            cflag: word(2),
            lflag: word(3),
            line: bytes[16],
            cc,
        }
    }

    fn has(&self, field: u32, flag: u32) -> bool {
        field & flag != 0
    }

    pub fn canonical(&self) -> bool {
        self.has(self.lflag, ICANON)
    }
}

/// `struct winsize` milik ABI Linux (`TIOCGWINSZ`/`TIOCSWINSZ`): ukuran
/// terminal dalam karakter, ditambah ukuran piksel yang jarang dipakai.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Winsize {
    pub rows: u16,
    pub columns: u16,
    pub x_pixels: u16,
    pub y_pixels: u16,
}

impl Winsize {
    /// Ukuran struct di memori user.
    pub const SIZE: usize = 8;
    /// Ukuran VT100 klasik.
    pub const DEFAULT: Self = Self::new(25, 80);

    pub const fn new(rows: u16, columns: u16) -> Self {
        Self {
            rows,
            columns,
            x_pixels: 0,
            y_pixels: 0,
        }
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut bytes = [0; Self::SIZE];
        for (i, value) in [self.rows, self.columns, self.x_pixels, self.y_pixels]
            .into_iter()
            .enumerate()
        {
            bytes[i * 2..i * 2 + 2].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    pub fn from_bytes(bytes: &[u8; Self::SIZE]) -> Self {
        let field = |i: usize| u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]);
        Self {
            rows: field(0),
            columns: field(1),
            x_pixels: field(2),
            y_pixels: field(3),
        }
    }
}

/// Sinyal yang dibangkitkan karakter khusus (dengan `ISIG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// `^C`: SIGINT.
    Interrupt,
    /// `^\`: SIGQUIT.
    Quit,
    /// `^Z`: SIGTSTP.
    Suspend,
}

pub struct LineDiscipline {
    termios: Termios,
    /// Baris yang sedang diketik (mode kanonik).
    line: Vec<u8>,
    /// Baris yang siap dibaca (mode kanonik). Baris kosong adalah tanda
    /// akhir file dari `^D` di awal baris.
    lines: VecDeque<Vec<u8>>,
    /// Byte yang siap dibaca (mode raw).
    raw: VecDeque<u8>,
}

impl Default for LineDiscipline {
    fn default() -> Self {
        Self::new()
    }
}

impl LineDiscipline {
    pub const fn new() -> Self {
        Self {
            termios: Termios::DEFAULT,
            line: Vec::new(),
            lines: VecDeque::new(),
            raw: VecDeque::new(),
        }
    }

    pub fn termios(&self) -> &Termios {
        &self.termios
    }

    /// Mengganti pengaturan. Data yang menunggu dipindah ke bentuk mode
    /// baru, supaya tidak hilang saat program berganti mode.
    pub fn set_termios(&mut self, termios: Termios) {
        let was_canonical = self.termios.canonical();
        self.termios = termios;
        match (was_canonical, termios.canonical()) {
            (true, false) => {
                for line in self.lines.drain(..) {
                    self.raw.extend(line);
                }
                self.raw.extend(self.line.drain(..));
            }
            (false, true) => self.line.extend(self.raw.drain(..)),
            _ => {}
        }
    }

    /// Membuang semua input yang belum dibaca (`TCFLSH`, `TCSETSF`).
    pub fn flush_input(&mut self) {
        self.line.clear();
        self.lines.clear();
        self.raw.clear();
    }

    /// Jumlah byte yang siap dibaca (`FIONREAD`).
    pub fn pending(&self) -> usize {
        self.raw.len() + self.lines.iter().map(Vec::len).sum::<usize>()
    }

    /// Apakah `read` sekarang akan mendapat data (atau akhir file).
    pub fn readable(&self) -> bool {
        if self.termios.canonical() {
            !self.lines.is_empty()
        } else {
            let vmin = usize::from(self.termios.cc[VMIN]);
            vmin == 0 || self.raw.len() >= vmin
        }
    }

    /// Mengolah satu byte dari perangkat. Byte yang harus ditampilkan
    /// ditambahkan ke `echo`.
    pub fn receive(&mut self, mut byte: u8, echo: &mut Vec<u8>) -> Option<Signal> {
        let t = self.termios;
        if t.has(t.iflag, ISTRIP) {
            byte &= 0x7f;
        }
        if byte == b'\r' {
            if t.has(t.iflag, IGNCR) {
                return None;
            }
            if t.has(t.iflag, ICRNL) {
                byte = b'\n';
            }
        } else if byte == b'\n' && t.has(t.iflag, INLCR) {
            byte = b'\r';
        }

        if t.has(t.lflag, ISIG) {
            let signal = if byte == t.cc[VINTR] {
                Some(Signal::Interrupt)
            } else if byte == t.cc[VQUIT] {
                Some(Signal::Quit)
            } else if byte == t.cc[VSUSP] {
                Some(Signal::Suspend)
            } else {
                None
            };
            if let Some(signal) = signal {
                // Seperti Linux tanpa NOFLSH: input yang belum dibaca dibuang.
                self.flush_input();
                if t.has(t.lflag, ECHO) {
                    self.echo_char(byte, echo);
                }
                return Some(signal);
            }
        }

        if !t.canonical() {
            self.raw.push_back(byte);
            if t.has(t.lflag, ECHO) {
                self.echo_char(byte, echo);
            }
            return None;
        }

        if byte == t.cc[VERASE] {
            self.erase(1, echo);
        } else if byte == t.cc[VWERASE] && t.has(t.lflag, IEXTEN) {
            // Buang spasi di belakang, lalu kata sebelumnya.
            let trailing = self
                .line
                .iter()
                .rev()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let word = self.line[..self.line.len() - trailing]
                .iter()
                .rev()
                .take_while(|b| !b.is_ascii_whitespace())
                .count();
            self.erase(trailing + word, echo);
        } else if byte == t.cc[VKILL] {
            if t.has(t.lflag, ECHOKE) || !t.has(t.lflag, ECHOK) {
                self.erase(self.line.len(), echo);
            } else {
                self.line.clear();
                if t.has(t.lflag, ECHO) {
                    echo.push(b'\n');
                }
            }
        } else if byte == t.cc[VEOF] {
            // Menyerahkan baris tanpa newline; di awal baris berarti EOF.
            self.lines.push_back(core::mem::take(&mut self.line));
        } else if byte == b'\n' || (byte != 0 && (byte == t.cc[VEOL] || byte == t.cc[VEOL2])) {
            self.line.push(byte);
            self.lines.push_back(core::mem::take(&mut self.line));
            if t.has(t.lflag, ECHO) || (byte == b'\n' && t.has(t.lflag, ECHONL)) {
                echo.push(b'\n');
            }
        } else if byte == t.cc[VREPRINT] && t.has(t.lflag, IEXTEN) {
            if t.has(t.lflag, ECHO) {
                self.echo_char(byte, echo);
                echo.push(b'\n');
                echo.extend_from_slice(&self.line);
            }
        } else if self.line.len() < MAX_LINE {
            self.line.push(byte);
            if t.has(t.lflag, ECHO) {
                self.echo_char(byte, echo);
            }
        } else {
            // Baris penuh: bunyikan bel, seperti Linux.
            echo.push(0x07);
        }
        None
    }

    /// Menampilkan byte input; karakter kontrol sebagai `^X` jika
    /// `ECHOCTL`.
    fn echo_char(&self, byte: u8, echo: &mut Vec<u8>) {
        if self.is_control_echo(byte) {
            echo.extend_from_slice(&[b'^', byte ^ 0x40]);
        } else {
            echo.push(byte);
        }
    }

    fn is_control_echo(&self, byte: u8) -> bool {
        let t = &self.termios;
        t.has(t.lflag, ECHOCTL) && (byte < 0x20 || byte == 0x7f) && byte != b'\t' && byte != b'\n'
    }

    /// Menghapus `count` karakter terakhir baris (karakter UTF-8 dihitung
    /// sebagai satu jika `IUTF8`).
    fn erase(&mut self, count: usize, echo: &mut Vec<u8>) {
        let t = self.termios;
        for _ in 0..count {
            let Some(mut byte) = self.line.pop() else {
                return;
            };
            if t.has(t.iflag, IUTF8) {
                // Byte lanjutan UTF-8 (10xxxxxx) ikut dihapus.
                while byte & 0xc0 == 0x80 {
                    match self.line.pop() {
                        Some(previous) => byte = previous,
                        None => break,
                    }
                }
            }
            if t.has(t.lflag, ECHO) && t.has(t.lflag, ECHOE) {
                let width = if self.is_control_echo(byte) { 2 } else { 1 };
                for _ in 0..width {
                    echo.extend_from_slice(b"\x08 \x08");
                }
            }
        }
    }

    /// Mengambil data yang siap dibaca ke `buffer`. `None` berarti belum ada
    /// data dan pembaca harus menunggu; `Some(0)` berarti akhir file.
    pub fn read(&mut self, buffer: &mut [u8]) -> Option<usize> {
        if self.termios.canonical() {
            let line = self.lines.front_mut()?;
            let n = line.len().min(buffer.len());
            buffer[..n].copy_from_slice(&line[..n]);
            line.drain(..n);
            if line.is_empty() {
                self.lines.pop_front();
            }
            return Some(n);
        }
        let vmin = usize::from(self.termios.cc[VMIN]);
        if self.raw.len() < vmin.min(buffer.len()).max(1) {
            // `VMIN` 0 tanpa `VTIME`: kembali segera walaupun kosong.
            return (vmin == 0).then_some(0);
        }
        let n = self.raw.len().min(buffer.len());
        for (slot, byte) in buffer.iter_mut().zip(self.raw.drain(..n)) {
            *slot = byte;
        }
        Some(n)
    }

    /// Menyiapkan output program untuk perangkat: `\n` menjadi `\r\n` jika
    /// `OPOST` dan `ONLCR`.
    pub fn output(&self, bytes: &[u8], out: &mut Vec<u8>) {
        let t = &self.termios;
        if !(t.has(t.oflag, OPOST) && t.has(t.oflag, ONLCR)) {
            out.extend_from_slice(bytes);
            return;
        }
        for &byte in bytes {
            if byte == b'\n' {
                out.extend_from_slice(b"\r\n");
            } else {
                out.push(byte);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mengetik `input` byte demi byte; mengembalikan echo dan sinyal.
    fn type_in(ld: &mut LineDiscipline, input: &[u8]) -> (Vec<u8>, Vec<Signal>) {
        let mut echo = Vec::new();
        let signals = input
            .iter()
            .filter_map(|&b| ld.receive(b, &mut echo))
            .collect();
        (echo, signals)
    }

    fn read_all(ld: &mut LineDiscipline) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut buffer = [0u8; 64];
        while let Some(n) = ld.read(&mut buffer) {
            out.push(buffer[..n].to_vec());
            if n == 0 {
                break;
            }
        }
        out
    }

    #[test]
    fn winsize_uses_the_linux_layout() {
        let winsize = Winsize {
            rows: 50,
            columns: 160,
            x_pixels: 1280,
            y_pixels: 800,
        };
        let bytes = winsize.to_bytes();
        assert_eq!(bytes, [50, 0, 160, 0, 0x00, 0x05, 0x20, 0x03]);
        assert_eq!(Winsize::from_bytes(&bytes), winsize);
    }

    #[test]
    fn canonical_lines_are_delivered_one_per_read() {
        let mut ld = LineDiscipline::new();
        let (echo, _) = type_in(&mut ld, b"ls -l\rpwd\n");
        assert_eq!(echo, b"ls -l\npwd\n", "CR becomes NL and is echoed");
        assert!(ld.readable());
        assert_eq!(read_all(&mut ld), [b"ls -l\n".to_vec(), b"pwd\n".to_vec()]);
        assert!(!ld.readable());
        assert_eq!(ld.read(&mut [0; 8]), None, "nothing typed yet");
    }

    #[test]
    fn partial_line_is_not_readable_and_long_lines_split_across_reads() {
        let mut ld = LineDiscipline::new();
        type_in(&mut ld, b"abcdef");
        assert_eq!(ld.read(&mut [0; 8]), None);
        type_in(&mut ld, b"\n");
        let mut small = [0u8; 4];
        assert_eq!(ld.read(&mut small), Some(4));
        assert_eq!(&small, b"abcd");
        assert_eq!(ld.read(&mut small), Some(3));
        assert_eq!(&small[..3], b"ef\n");
    }

    #[test]
    fn erase_kill_and_word_erase_edit_the_line() {
        let mut ld = LineDiscipline::new();
        let (echo, _) = type_in(&mut ld, b"helo\x7flo\n");
        assert_eq!(echo, b"helo\x08 \x08lo\n");
        let (echo, _) = type_in(&mut ld, b"one two  \x17three\n");
        assert!(echo.ends_with(b"three\n"));
        type_in(&mut ld, b"discard\x15kept\n");
        assert_eq!(
            read_all(&mut ld),
            [
                b"hello\n".to_vec(),
                b"one three\n".to_vec(),
                b"kept\n".to_vec()
            ]
        );
        // Menghapus karakter UTF-8 sekaligus, bukan per byte.
        type_in(&mut ld, "é\x7fe\n".as_bytes());
        assert_eq!(read_all(&mut ld), [b"e\n".to_vec()]);
    }

    #[test]
    fn ctrl_d_is_end_of_file_only_at_line_start() {
        let mut ld = LineDiscipline::new();
        let (echo, _) = type_in(&mut ld, b"partial\x04\x04");
        assert!(echo.is_empty() || echo == b"partial");
        assert_eq!(read_all(&mut ld), [b"partial".to_vec(), Vec::new()]);
    }

    #[test]
    fn signal_characters_flush_input_and_echo_as_control() {
        let mut ld = LineDiscipline::new();
        let (echo, signals) = type_in(&mut ld, b"rm -rf /\x03");
        assert_eq!(signals, [Signal::Interrupt]);
        assert!(echo.ends_with(b"^C"));
        assert!(!ld.readable() && ld.pending() == 0);
        let (_, signals) = type_in(&mut ld, b"\x1c\x1a");
        assert_eq!(signals, [Signal::Quit, Signal::Suspend]);
    }

    #[test]
    fn raw_mode_follows_vmin_and_keeps_pending_input() {
        let mut ld = LineDiscipline::new();
        type_in(&mut ld, b"ab");
        let mut raw = *ld.termios();
        raw.lflag &= !(ICANON | ECHO | ISIG);
        ld.set_termios(raw);
        // Baris yang sedang diketik pindah ke antrean raw.
        assert_eq!(ld.read(&mut [0; 8]), Some(2));

        let (echo, signals) = type_in(&mut ld, b"\x03x");
        assert!(echo.is_empty() && signals.is_empty(), "no echo, ^C is data");
        let mut buffer = [0u8; 8];
        assert_eq!(ld.read(&mut buffer), Some(2));
        assert_eq!(&buffer[..2], b"\x03x");

        raw.cc[VMIN] = 3;
        ld.set_termios(raw);
        type_in(&mut ld, b"12");
        assert_eq!(ld.read(&mut buffer), None, "VMIN not reached");
        type_in(&mut ld, b"3");
        assert_eq!(ld.read(&mut buffer), Some(3));

        raw.cc[VMIN] = 0;
        ld.set_termios(raw);
        assert_eq!(ld.read(&mut buffer), Some(0), "non-blocking read");
    }

    #[test]
    fn output_translates_newlines_unless_disabled() {
        let mut ld = LineDiscipline::new();
        let mut out = Vec::new();
        ld.output(b"a\nb", &mut out);
        assert_eq!(out, b"a\r\nb");
        let mut t = *ld.termios();
        t.oflag &= !OPOST;
        ld.set_termios(t);
        out.clear();
        ld.output(b"a\nb", &mut out);
        assert_eq!(out, b"a\nb");
    }

    #[test]
    fn termios_round_trips_through_bytes() {
        let bytes = Termios::DEFAULT.to_bytes();
        assert_eq!(Termios::from_bytes(&bytes), Termios::DEFAULT);
        assert_eq!(
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            Termios::DEFAULT.lflag
        );
        assert_eq!(bytes[17 + VERASE], 0x7f);
    }
}

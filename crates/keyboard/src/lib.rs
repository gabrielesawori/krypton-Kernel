//! Keyboard PC: mengurai scancode set 1 lalu menerjemahkan tombol menjadi
//! byte untuk terminal, seperti konsol Linux dengan layout US.
//!
//! Controller i8042 dengan translasi aktif selalu memberikan set 1, apa pun
//! set yang dipakai keyboard. Terjemahannya mengikuti keymap bawaan Linux:
//! Enter mengirim `\r` (line discipline mengubahnya menjadi `\n`), Backspace
//! mengirim DEL, Ctrl membentuk kode kontrol, Alt memberi awalan ESC, dan
//! tombol navigasi mengirim escape VT (`ESC [ A`, `ESC [ 3 ~`, ...).
//!
//! [`Keyboard`] juga menjalankan protokol lampu Caps/Num/Scroll Lock
//! (perintah `0xED` yang dijawab `0xFA`) tanpa pernah menunggu: setiap byte
//! yang perlu dikirim ke keyboard dikembalikan ke pemanggil.
//!
//! Crate ini tidak menyentuh hardware, jadi seluruhnya bisa diuji di host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::vec::Vec;

/// Tombol fisik yang dikenali.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Tombol huruf (disimpan huruf kecil); Caps Lock berlaku.
    Letter(u8),
    /// Tombol karakter lain: tanpa Shift dan dengan Shift.
    Symbol(u8, u8),
    Enter,
    Backspace,
    Tab,
    Escape,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    LeftAlt,
    RightAlt,
    CapsLock,
    NumLock,
    ScrollLock,
    /// F1 sampai F12.
    Function(u8),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// Angka atau titik di keypad, yang bergantung Num Lock.
    Keypad(u8),
    KeypadEnter,
}

/// Peristiwa dari aliran byte keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Key {
        key: Key,
        pressed: bool,
    },
    /// Keyboard menerima perintah (`0xFA`).
    Ack,
    /// Keyboard meminta perintah terakhir dikirim ulang (`0xFE`).
    Resend,
}

/// Pengurai scancode set 1.
#[derive(Debug, Default)]
pub struct Decoder {
    /// Byte sebelumnya adalah awalan `0xE0`.
    extended: bool,
    /// Sisa byte urutan Pause (`E1 1D 45 E1 9D C5`) yang dilewati.
    skip: u8,
}

impl Decoder {
    pub const fn new() -> Self {
        Self {
            extended: false,
            skip: 0,
        }
    }

    /// Mengolah satu byte. `None` untuk awalan, byte yang dilewati, dan
    /// tombol yang tidak menghasilkan input (Print Screen, Pause, tombol
    /// Windows, tombol multimedia, dan "Shift palsu" yang dikirim keyboard di
    /// sekitar tombol navigasi).
    pub fn feed(&mut self, byte: u8) -> Option<Event> {
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        match byte {
            0xe0 => {
                self.extended = true;
                return None;
            }
            0xe1 => {
                self.skip = 2;
                return None;
            }
            0xfa => return Some(Event::Ack),
            0xfe => return Some(Event::Resend),
            // Galat dan luapan buffer keyboard, gema, dan hasil self-test
            // yang gagal.
            0x00 | 0xff | 0xee | 0xfc | 0xfd => return None,
            _ => {}
        }
        let extended = core::mem::take(&mut self.extended);
        let code = byte & 0x7f;
        let key = if extended {
            extended_key(code)
        } else {
            base_key(code)
        }?;
        Some(Event::Key {
            key,
            pressed: byte & 0x80 == 0,
        })
    }
}

/// Tombol untuk make code set 1 tanpa awalan.
fn base_key(code: u8) -> Option<Key> {
    use Key::*;
    let index = |first: u8| usize::from(code - first);
    Some(match code {
        0x01 => Escape,
        0x02..=0x0b => Symbol(b"1234567890"[index(0x02)], b"!@#$%^&*()"[index(0x02)]),
        0x0c => Symbol(b'-', b'_'),
        0x0d => Symbol(b'=', b'+'),
        0x0e => Backspace,
        0x0f => Tab,
        0x10..=0x19 => Letter(b"qwertyuiop"[index(0x10)]),
        0x1a => Symbol(b'[', b'{'),
        0x1b => Symbol(b']', b'}'),
        0x1c => Enter,
        0x1d => LeftCtrl,
        0x1e..=0x26 => Letter(b"asdfghjkl"[index(0x1e)]),
        0x27 => Symbol(b';', b':'),
        0x28 => Symbol(b'\'', b'"'),
        0x29 => Symbol(b'`', b'~'),
        0x2a => LeftShift,
        0x2b => Symbol(b'\\', b'|'),
        0x2c..=0x32 => Letter(b"zxcvbnm"[index(0x2c)]),
        0x33 => Symbol(b',', b'<'),
        0x34 => Symbol(b'.', b'>'),
        0x35 => Symbol(b'/', b'?'),
        0x36 => RightShift,
        0x37 => Symbol(b'*', b'*'),
        0x38 => LeftAlt,
        0x39 => Symbol(b' ', b' '),
        0x3a => CapsLock,
        0x3b..=0x44 => Function(code - 0x3b + 1),
        0x45 => NumLock,
        0x46 => ScrollLock,
        0x47..=0x49 => Keypad(b"789"[index(0x47)]),
        0x4a => Symbol(b'-', b'-'),
        0x4b..=0x4d => Keypad(b"456"[index(0x4b)]),
        0x4e => Symbol(b'+', b'+'),
        0x4f..=0x51 => Keypad(b"123"[index(0x4f)]),
        0x52 => Keypad(b'0'),
        0x53 => Keypad(b'.'),
        // Tombol tambahan keyboard ISO di sebelah Shift kiri; keymap US
        // Linux memberinya `<` dan `>`.
        0x56 => Symbol(b'<', b'>'),
        0x57 => Function(11),
        0x58 => Function(12),
        _ => return None,
    })
}

/// Tombol untuk make code set 1 dengan awalan `0xE0`.
fn extended_key(code: u8) -> Option<Key> {
    use Key::*;
    Some(match code {
        0x1c => KeypadEnter,
        0x1d => RightCtrl,
        0x35 => Symbol(b'/', b'/'),
        0x38 => RightAlt,
        0x47 => Home,
        0x48 => Up,
        0x49 => PageUp,
        0x4b => Left,
        0x4d => Right,
        0x4f => End,
        0x50 => Down,
        0x51 => PageDown,
        0x52 => Insert,
        0x53 => Delete,
        _ => return None,
    })
}

/// Escape F1 sampai F12 di konsol Linux.
const FUNCTION_KEYS: [&[u8]; 12] = [
    b"\x1b[[A",
    b"\x1b[[B",
    b"\x1b[[C",
    b"\x1b[[D",
    b"\x1b[[E",
    b"\x1b[17~",
    b"\x1b[18~",
    b"\x1b[19~",
    b"\x1b[20~",
    b"\x1b[21~",
    b"\x1b[23~",
    b"\x1b[24~",
];

/// Ctrl + karakter, seperti terminal: huruf dan `@[\]^_` menjadi kode
/// kontrol 0x00–0x1f; beberapa angka mengikuti konsol Linux.
fn control(c: u8) -> u8 {
    match c {
        b'@'..=b'_' | b'a'..=b'z' => c & 0x1f,
        b' ' | b'2' => 0x00,
        b'3' => 0x1b,
        b'4' => 0x1c,
        b'5' => 0x1d,
        b'6' => 0x1e,
        b'7' | b'/' | b'-' => 0x1f,
        b'8' | b'?' => 0x7f,
        _ => c,
    }
}

/// Perintah keyboard untuk menyalakan lampu; byte berikutnya berisi lampu.
pub const SET_LEDS: u8 = 0xed;
pub const LED_SCROLL_LOCK: u8 = 1 << 0;
pub const LED_NUM_LOCK: u8 = 1 << 1;
pub const LED_CAPS_LOCK: u8 = 1 << 2;
/// Batas kirim ulang sebelum menyerah mengatur lampu (misalnya emulasi
/// keyboard USB di firmware yang tidak mendukung lampu).
const MAX_RESENDS: u8 = 3;

/// Tahap protokol lampu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leds {
    Idle,
    /// `SET_LEDS` terkirim; menunggu `0xFA`.
    CommandSent,
    /// Nilai lampu terkirim; menunggu `0xFA`.
    ValueSent,
}

/// Keadaan keyboard: modifier, lock, dan protokol lampu.
#[derive(Debug)]
pub struct Keyboard {
    decoder: Decoder,
    /// Bit 0 untuk tombol kiri, bit 1 untuk kanan.
    shift: u8,
    ctrl: u8,
    alt: u8,
    caps_lock: bool,
    num_lock: bool,
    scroll_lock: bool,
    leds: Leds,
    /// Lock berubah saat protokol lampu sedang berjalan.
    leds_dirty: bool,
    resends: u8,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Keyboard {
    /// Keadaan awal: tanpa modifier, Num Lock menyala.
    pub const fn new() -> Self {
        Self {
            decoder: Decoder::new(),
            shift: 0,
            ctrl: 0,
            alt: 0,
            caps_lock: false,
            num_lock: true,
            scroll_lock: false,
            leds: Leds::Idle,
            leds_dirty: false,
            resends: 0,
        }
    }

    /// Lampu yang seharusnya menyala, dalam format nilai `SET_LEDS`.
    pub fn leds(&self) -> u8 {
        let mut leds = 0;
        if self.scroll_lock {
            leds |= LED_SCROLL_LOCK;
        }
        if self.num_lock {
            leds |= LED_NUM_LOCK;
        }
        if self.caps_lock {
            leds |= LED_CAPS_LOCK;
        }
        leds
    }

    /// Mulai menyamakan lampu keyboard dengan keadaan sekarang. Hasilnya
    /// byte yang harus dikirim ke keyboard, jika ada.
    pub fn sync_leds(&mut self) -> Option<u8> {
        if self.leds != Leds::Idle {
            self.leds_dirty = true;
            return None;
        }
        self.leds = Leds::CommandSent;
        self.resends = 0;
        Some(SET_LEDS)
    }

    /// Mengolah satu byte dari keyboard. Byte untuk terminal ditambahkan ke
    /// `out`; nilai kembaliannya adalah byte yang harus dikirim ke keyboard
    /// (bagian dari protokol lampu), jika ada.
    pub fn receive(&mut self, byte: u8, out: &mut Vec<u8>) -> Option<u8> {
        match self.decoder.feed(byte)? {
            Event::Ack => self.leds_acked(),
            Event::Resend => self.leds_resend(),
            Event::Key { key, pressed } => self.key(key, pressed, out),
        }
    }

    fn leds_acked(&mut self) -> Option<u8> {
        match self.leds {
            Leds::Idle => None,
            Leds::CommandSent => {
                self.leds = Leds::ValueSent;
                self.resends = 0;
                Some(self.leds())
            }
            Leds::ValueSent => {
                self.leds = Leds::Idle;
                if core::mem::take(&mut self.leds_dirty) {
                    self.sync_leds()
                } else {
                    None
                }
            }
        }
    }

    fn leds_resend(&mut self) -> Option<u8> {
        if self.leds == Leds::Idle {
            return None;
        }
        if self.resends == MAX_RESENDS {
            self.leds = Leds::Idle;
            self.leds_dirty = false;
            return None;
        }
        self.resends += 1;
        match self.leds {
            Leds::CommandSent => Some(SET_LEDS),
            _ => Some(self.leds()),
        }
    }

    fn key(&mut self, key: Key, pressed: bool, out: &mut Vec<u8>) -> Option<u8> {
        let modifier = match key {
            Key::LeftShift => Some((&mut self.shift, 1)),
            Key::RightShift => Some((&mut self.shift, 2)),
            Key::LeftCtrl => Some((&mut self.ctrl, 1)),
            Key::RightCtrl => Some((&mut self.ctrl, 2)),
            Key::LeftAlt => Some((&mut self.alt, 1)),
            Key::RightAlt => Some((&mut self.alt, 2)),
            _ => None,
        };
        if let Some((state, bit)) = modifier {
            if pressed {
                *state |= bit;
            } else {
                *state &= !bit;
            }
            return None;
        }
        if !pressed {
            return None;
        }
        let lock = match key {
            Key::CapsLock => &mut self.caps_lock,
            Key::NumLock => &mut self.num_lock,
            Key::ScrollLock => &mut self.scroll_lock,
            _ => {
                self.translate(key, out);
                return None;
            }
        };
        *lock = !*lock;
        self.sync_leds()
    }

    /// Byte terminal untuk tombol yang ditekan.
    fn translate(&self, key: Key, out: &mut Vec<u8>) {
        let shift = self.shift != 0;
        let ctrl = self.ctrl != 0;
        let byte = match key {
            Key::Letter(c) if ctrl => control(c),
            Key::Letter(c) if shift != self.caps_lock => c.to_ascii_uppercase(),
            Key::Letter(c) => c,
            Key::Symbol(normal, shifted) => {
                let c = if shift { shifted } else { normal };
                if ctrl { control(c) } else { c }
            }
            Key::Enter | Key::KeypadEnter => b'\r',
            Key::Backspace if ctrl => 0x08,
            Key::Backspace => 0x7f,
            Key::Tab if shift => return out.extend_from_slice(b"\x1b[Z"),
            Key::Tab => b'\t',
            Key::Escape => 0x1b,
            Key::Keypad(c) if self.num_lock => c,
            Key::Keypad(c) => return out.extend_from_slice(keypad_navigation(c)),
            other => return out.extend_from_slice(navigation(other)),
        };
        // Alt sebagai Meta: awalan ESC, seperti bawaan konsol Linux.
        if self.alt != 0 {
            out.push(0x1b);
        }
        out.push(byte);
    }
}

/// Escape tombol navigasi dan fungsi.
fn navigation(key: Key) -> &'static [u8] {
    match key {
        Key::Up => b"\x1b[A",
        Key::Down => b"\x1b[B",
        Key::Right => b"\x1b[C",
        Key::Left => b"\x1b[D",
        Key::Home => b"\x1b[1~",
        Key::Insert => b"\x1b[2~",
        Key::Delete => b"\x1b[3~",
        Key::End => b"\x1b[4~",
        Key::PageUp => b"\x1b[5~",
        Key::PageDown => b"\x1b[6~",
        Key::Function(n @ 1..=12) => FUNCTION_KEYS[usize::from(n) - 1],
        _ => b"",
    }
}

/// Keypad tanpa Num Lock: tombol navigasi yang tercetak di bawah angkanya.
fn keypad_navigation(c: u8) -> &'static [u8] {
    let key = match c {
        b'7' => Key::Home,
        b'8' => Key::Up,
        b'9' => Key::PageUp,
        b'4' => Key::Left,
        b'6' => Key::Right,
        b'1' => Key::End,
        b'2' => Key::Down,
        b'3' => Key::PageDown,
        b'0' => Key::Insert,
        b'.' => Key::Delete,
        // Angka 5 di konsol Linux.
        _ => return b"\x1b[G",
    };
    navigation(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSHIFT: u8 = 0x2a;
    const LCTRL: u8 = 0x1d;
    const LALT: u8 = 0x38;
    const CAPS: u8 = 0x3a;
    const NUM: u8 = 0x45;
    const RELEASE: u8 = 0x80;

    /// Byte terminal dari aliran scancode.
    fn typed(keyboard: &mut Keyboard, scancodes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for &byte in scancodes {
            keyboard.receive(byte, &mut out);
        }
        out
    }

    fn type_fresh(scancodes: &[u8]) -> Vec<u8> {
        typed(&mut Keyboard::new(), scancodes)
    }

    #[test]
    fn letters_digits_and_symbols_follow_shift_and_caps_lock() {
        // "Hi!" lalu spasi, `-`, `?`, `<`.
        let text = type_fresh(&[
            LSHIFT,
            0x23,
            LSHIFT | RELEASE,
            0x17,
            LSHIFT,
            0x02,
            LSHIFT | RELEASE,
            0x39,
            0x0c,
            0x36,
            0x35,
            0x56,
            0x36 | RELEASE,
        ]);
        assert_eq!(text, b"Hi! -?>");

        // Caps Lock hanya mengubah huruf, dan Shift membaliknya.
        let mut keyboard = Keyboard::new();
        let text = typed(
            &mut keyboard,
            &[
                CAPS,
                CAPS | RELEASE,
                0x1e,
                0x02,
                LSHIFT,
                0x1e,
                0x02,
                LSHIFT | RELEASE,
            ],
        );
        assert_eq!(text, b"A1a!");
        assert_eq!(keyboard.leds() & LED_CAPS_LOCK, LED_CAPS_LOCK);
    }

    #[test]
    fn break_codes_produce_nothing_and_typematic_repeats_do() {
        assert_eq!(type_fresh(&[0x1e, 0x1e, 0x1e, 0x1e | RELEASE]), b"aaa");
        assert_eq!(type_fresh(&[0x1e | RELEASE, 0x1c | RELEASE]), b"");
    }

    #[test]
    fn control_keys_match_the_linux_console() {
        assert_eq!(type_fresh(&[0x1c, 0x0e, 0x0f, 0x01]), b"\r\x7f\t\x1b");
        // Ctrl+C, Ctrl+[, Ctrl+Shift+2 (`@`), Ctrl+Backspace.
        let text = type_fresh(&[LCTRL, 0x2e, 0x1a, LSHIFT, 0x03, LSHIFT | RELEASE, 0x0e]);
        assert_eq!(text, b"\x03\x1b\x00\x08");
        // Ctrl kanan (`E0 1D`) juga; setelah dilepas, `c` biasa lagi.
        assert_eq!(type_fresh(&[0xe0, 0x1d, 0x2e, 0xe0, 0x9d, 0x2e]), b"\x03c");
        // Alt memberi awalan ESC; Shift+Tab adalah backtab.
        assert_eq!(type_fresh(&[LALT, 0x2d, LALT | RELEASE, 0x2d]), b"\x1bxx");
        assert_eq!(type_fresh(&[LSHIFT, 0x0f]), b"\x1b[Z");
    }

    #[test]
    fn navigation_and_function_keys_send_vt_escapes() {
        let text = type_fresh(&[
            0xe0, 0x48, 0xe0, 0xc8, 0xe0, 0x4b, 0xe0, 0x47, 0xe0, 0x53, 0xe0, 0x51, 0x3b, 0x58,
        ]);
        assert_eq!(text, b"\x1b[A\x1b[D\x1b[1~\x1b[3~\x1b[6~\x1b[[A\x1b[24~");
    }

    #[test]
    fn the_keypad_follows_num_lock() {
        let mut keyboard = Keyboard::new();
        let text = typed(&mut keyboard, &[0x47, 0x53, 0x4e, 0xe0, 0x35, 0xe0, 0x1c]);
        assert_eq!(text, b"7.+/\r");
        let text = typed(&mut keyboard, &[NUM, NUM | RELEASE, 0x47, 0x4c, 0x52]);
        assert_eq!(text, b"\x1b[1~\x1b[G\x1b[2~");
        assert_eq!(keyboard.leds() & LED_NUM_LOCK, 0);
    }

    #[test]
    fn fake_shifts_print_screen_and_pause_are_ignored() {
        let mut keyboard = Keyboard::new();
        let text = typed(
            &mut keyboard,
            &[
                // Print Screen ditekan dan dilepas.
                0xe0, 0x2a, 0xe0, 0x37, 0xe0, 0xb7, 0xe0, 0xaa, //
                // Pause.
                0xe1, 0x1d, 0x45, 0xe1, 0x9d, 0xc5, //
                // Panah dengan Shift palsu saat Num Lock menyala.
                0xe0, 0x2a, 0xe0, 0x48, 0xe0, 0xc8, 0xe0, 0xaa, //
                // Tombol Windows, ACK nyasar, dan galat keyboard.
                0xe0, 0x5b, 0xe0, 0xdb, 0xfa, 0x00, 0xff, 0x1e,
            ],
        );
        // Tidak ada Shift yang tertinggal, dan Pause tidak menelan `a`.
        assert_eq!(text, b"\x1b[Aa");
    }

    #[test]
    fn lock_keys_update_the_leds_without_waiting() {
        let mut keyboard = Keyboard::new();
        let mut out = Vec::new();
        assert_eq!(keyboard.sync_leds(), Some(SET_LEDS));
        assert_eq!(keyboard.receive(0xfa, &mut out), Some(LED_NUM_LOCK));
        // Caps Lock ditekan sebelum nilai lampu dijawab: lampu disamakan lagi
        // setelah jawaban itu.
        assert_eq!(keyboard.receive(CAPS, &mut out), None);
        assert_eq!(keyboard.receive(0xfa, &mut out), Some(SET_LEDS));
        assert_eq!(
            keyboard.receive(0xfa, &mut out),
            Some(LED_NUM_LOCK | LED_CAPS_LOCK)
        );
        assert_eq!(keyboard.receive(0xfa, &mut out), None);
        // `0xFE` meminta byte terakhir dikirim ulang, paling banyak tiga kali.
        assert_eq!(keyboard.receive(0x46, &mut out), Some(SET_LEDS));
        for _ in 0..3 {
            assert_eq!(keyboard.receive(0xfe, &mut out), Some(SET_LEDS));
        }
        assert_eq!(keyboard.receive(0xfe, &mut out), None);
        // Setelah menyerah, Caps Lock berikutnya mencoba lagi dari awal.
        assert_eq!(keyboard.receive(CAPS, &mut out), Some(SET_LEDS));
        assert!(out.is_empty());
    }
}

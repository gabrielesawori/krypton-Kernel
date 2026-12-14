//! Arsip cpio format "newc", format initramfs Linux.
//!
//! Setiap entri terdiri dari header ASCII 110 byte (magic `070701` lalu 13
//! angka heksadesimal 8 digit), nama (diakhiri NUL), lalu isi file. Nama dan
//! isi masing-masing dirata 4 byte. Arsip diakhiri entri `TRAILER!!!`.
//!
//! [`entries`] membaca arsip; [`Builder`] membuatnya (dipakai `xtask` untuk
//! membangun initramfs).

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use core::fmt;

const HEADER_LEN: usize = 110;
const MAGIC: &[u8; 6] = b"070701";
/// Varian dengan checksum; isinya sama, checksum diabaikan.
const MAGIC_CRC: &[u8; 6] = b"070702";
const TRAILER: &str = "TRAILER!!!";

const MODE_TYPE: u32 = 0o170_000;
const MODE_FILE: u32 = 0o100_000;
const MODE_DIR: u32 = 0o040_000;
const MODE_SYMLINK: u32 = 0o120_000;
const MODE_CHAR_DEVICE: u32 = 0o020_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Arsip berakhir di tengah entri.
    Truncated,
    BadMagic,
    /// Field header bukan angka heksadesimal.
    BadNumber,
    /// Nama tidak diakhiri NUL atau bukan UTF-8.
    BadName,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Truncated => "archive is truncated",
            Self::BadMagic => "not a newc cpio archive",
            Self::BadNumber => "bad number in header",
            Self::BadName => "bad file name",
        })
    }
}

/// Satu entri arsip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// Path relatif, misalnya `bin/sh` (tanpa `/` di depan).
    pub name: &'a str,
    pub mode: u32,
    /// Isi file, atau target untuk symlink.
    pub data: &'a [u8],
    /// Nomor perangkat `(major, minor)` untuk node perangkat.
    pub rdev: (u32, u32),
}

impl Entry<'_> {
    pub fn is_char_device(&self) -> bool {
        self.mode & MODE_TYPE == MODE_CHAR_DEVICE
    }

    pub fn is_file(&self) -> bool {
        self.mode & MODE_TYPE == MODE_FILE
    }

    pub fn is_dir(&self) -> bool {
        self.mode & MODE_TYPE == MODE_DIR
    }

    pub fn is_symlink(&self) -> bool {
        self.mode & MODE_TYPE == MODE_SYMLINK
    }
}

const fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn hex_field(header: &[u8], index: usize) -> Result<u32, Error> {
    let start = 6 + index * 8;
    let digits = core::str::from_utf8(&header[start..start + 8]).map_err(|_| Error::BadNumber)?;
    u32::from_str_radix(digits, 16).map_err(|_| Error::BadNumber)
}

/// Iterator entri dari [`entries`].
pub struct Entries<'a> {
    archive: &'a [u8],
    offset: usize,
    done: bool,
}

/// Membaca entri arsip satu per satu, sampai `TRAILER!!!`.
pub fn entries(archive: &[u8]) -> Entries<'_> {
    Entries {
        archive,
        offset: 0,
        done: false,
    }
}

impl<'a> Entries<'a> {
    fn read_entry(&mut self) -> Result<Option<Entry<'a>>, Error> {
        let header = self
            .archive
            .get(self.offset..self.offset + HEADER_LEN)
            .ok_or(Error::Truncated)?;
        if &header[..6] != MAGIC && &header[..6] != MAGIC_CRC {
            return Err(Error::BadMagic);
        }
        // Semua field divalidasi, juga yang tidak dipakai, supaya arsip
        // yang rusak ditolak sedini mungkin.
        let mut fields = [0u32; 13];
        for (index, field) in fields.iter_mut().enumerate() {
            *field = hex_field(header, index)?;
        }
        let mode = fields[1];
        let file_size = fields[6] as usize;
        let name_size = fields[11] as usize;

        let name_start = self.offset + HEADER_LEN;
        let name = self
            .archive
            .get(name_start..name_start + name_size)
            .ok_or(Error::Truncated)?;
        let name = name.strip_suffix(&[0]).ok_or(Error::BadName)?;
        let name = core::str::from_utf8(name).map_err(|_| Error::BadName)?;

        let data_start = align4(name_start + name_size);
        let data = self
            .archive
            .get(data_start..data_start + file_size)
            .ok_or(Error::Truncated)?;
        self.offset = align4(data_start + file_size);

        if name == TRAILER {
            return Ok(None);
        }
        Ok(Some(Entry {
            name,
            mode,
            data,
            rdev: (fields[9], fields[10]),
        }))
    }
}

impl<'a> Iterator for Entries<'a> {
    type Item = Result<Entry<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let result = self.read_entry().transpose();
        if !matches!(result, Some(Ok(_))) {
            self.done = true;
        }
        result
    }
}

/// Mencari entri dengan path `path` (boleh diawali `/` atau `./`).
pub fn find<'a>(archive: &'a [u8], path: &str) -> Result<Option<Entry<'a>>, Error> {
    let wanted = path.trim_start_matches("./").trim_start_matches('/');
    for entry in entries(archive) {
        let entry = entry?;
        if entry.name.trim_start_matches("./") == wanted {
            return Ok(Some(entry));
        }
    }
    Ok(None)
}

/// Membuat arsip newc.
#[derive(Default)]
pub struct Builder {
    bytes: Vec<u8>,
    next_inode: u32,
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_dir(&mut self, name: &str) -> &mut Self {
        self.add(name, MODE_DIR | 0o755, &[])
    }

    /// Menambah file biasa dengan izin `permissions` (misalnya `0o755`).
    pub fn add_file(&mut self, name: &str, permissions: u32, data: &[u8]) -> &mut Self {
        self.add(name, MODE_FILE | (permissions & 0o7777), data)
    }

    /// Menambah symlink `name` yang menunjuk ke `target`.
    pub fn add_symlink(&mut self, name: &str, target: &str) -> &mut Self {
        self.add(name, MODE_SYMLINK | 0o777, target.as_bytes())
    }

    /// Menambah node perangkat karakter, seperti `mknod name c major minor`.
    pub fn add_char_device(
        &mut self,
        name: &str,
        permissions: u32,
        major: u32,
        minor: u32,
    ) -> &mut Self {
        self.add_with_rdev(
            name,
            MODE_CHAR_DEVICE | (permissions & 0o7777),
            &[],
            (major, minor),
        )
    }

    fn add(&mut self, name: &str, mode: u32, data: &[u8]) -> &mut Self {
        self.add_with_rdev(name, mode, data, (0, 0))
    }

    fn add_with_rdev(&mut self, name: &str, mode: u32, data: &[u8], rdev: (u32, u32)) -> &mut Self {
        self.next_inode += 1;
        let name_size = name.len() + 1;
        let fields = [
            self.next_inode,
            mode,
            0, // uid
            0, // gid
            if mode & MODE_TYPE == MODE_DIR { 2 } else { 1 },
            0, // mtime
            u32::try_from(data.len()).expect("file too large for cpio"),
            0, // devmajor
            0, // devminor
            rdev.0,
            rdev.1,
            u32::try_from(name_size).expect("name too long"),
            0, // check
        ];
        self.bytes.extend_from_slice(MAGIC);
        for field in fields {
            self.bytes
                .extend_from_slice(alloc::format!("{field:08x}").as_bytes());
        }
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes.push(0);
        self.pad();
        self.bytes.extend_from_slice(data);
        self.pad();
        self
    }

    fn pad(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }

    /// Menutup arsip dengan entri `TRAILER!!!`.
    pub fn finish(mut self) -> Vec<u8> {
        self.add(TRAILER, 0, &[]);
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut builder = Builder::new();
        builder
            .add_dir("bin")
            .add_file("bin/hello", 0o755, b"\x7fELF...")
            .add_file("etc/motd", 0o644, b"hi")
            .add_symlink("bin/hi", "hello")
            .add_char_device("dev/null", 0o666, 1, 3);
        builder.finish()
    }

    #[test]
    fn built_archives_read_back() {
        let archive = sample();
        assert!(archive.len().is_multiple_of(4));
        let entries: Vec<_> = entries(&archive).map(Result::unwrap).collect();
        assert_eq!(entries.len(), 5);
        assert!(entries[0].is_dir() && entries[0].name == "bin");
        assert!(entries[1].is_file());
        assert_eq!(entries[1].mode & 0o7777, 0o755);
        assert_eq!(entries[1].data, b"\x7fELF...");
        assert_eq!(entries[2].data, b"hi");
        assert!(entries[3].is_symlink());
        assert_eq!(entries[3].data, b"hello");
        assert!(entries[4].is_char_device());
        assert_eq!((entries[4].rdev, entries[4].mode & 0o7777), ((1, 3), 0o666));

        assert_eq!(
            find(&archive, "/bin/hello").unwrap().unwrap().data,
            b"\x7fELF..."
        );
        assert_eq!(find(&archive, "./etc/motd").unwrap().unwrap().data, b"hi");
        assert_eq!(find(&archive, "/missing").unwrap(), None);
    }

    /// Arsip buatan `cpio -o -H newc` GNU: nama diawali `./` dan memakai
    /// angka heksadesimal huruf besar.
    #[test]
    fn gnu_style_archives_are_accepted() {
        let mut archive = Vec::new();
        let name = b"./init\0";
        archive.extend_from_slice(b"070701");
        for field in [
            1,
            0o100_755,
            0,
            0,
            1,
            0,
            3,
            0,
            0,
            0,
            0,
            name.len() as u32,
            0,
        ] {
            archive.extend_from_slice(format!("{field:08X}").as_bytes());
        }
        archive.extend_from_slice(name);
        while archive.len() % 4 != 0 {
            archive.push(0);
        }
        archive.extend_from_slice(b"abc\0");
        let mut trailer = Builder::new();
        trailer.next_inode = 1;
        archive.extend_from_slice(&trailer.finish());
        assert_eq!(find(&archive, "/init").unwrap().unwrap().data, b"abc");
    }

    #[test]
    fn damaged_archives_are_errors() {
        let archive = sample();
        let mut bad = archive.clone();
        bad[0] = b'X';
        assert_eq!(entries(&bad).next(), Some(Err(Error::BadMagic)));
        let mut bad = archive.clone();
        bad[10] = b'z';
        assert_eq!(entries(&bad).next(), Some(Err(Error::BadNumber)));
        let truncated = &archive[..archive.len() - 200];
        assert!(entries(truncated).any(|e| e == Err(Error::Truncated)));
        // Setelah error, iterator berhenti.
        let mut iter = entries(&bad);
        iter.next();
        assert_eq!(iter.next(), None);
    }
}

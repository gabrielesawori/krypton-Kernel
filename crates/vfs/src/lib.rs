//! Pohon file di memori dan resolusi path gaya Unix.
//!
//! Untuk sekarang pohon ini hanya-baca dan dibangun sekali dari initramfs:
//! direktori, file biasa (isinya menunjuk langsung ke arsip), symlink, dan
//! node perangkat karakter. VFS lengkap (mount, tmpfs, devfs) datang di
//! v0.4 dan memakai aturan resolusi path yang sama.
//!
//! Crate ini juga menyusun `struct stat` dan `struct linux_dirent64` dalam
//! tata letak ABI Linux x86_64, supaya bisa diuji di host.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::borrow::ToOwned;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

/// Panjang path terpanjang, termasuk NUL, seperti `PATH_MAX`.
pub const PATH_MAX: usize = 4096;
/// Panjang nama terpanjang dalam satu komponen path, seperti `NAME_MAX`.
pub const NAME_MAX: usize = 255;
/// Symlink paling banyak dalam satu resolusi, seperti `MAXSYMLINKS` Linux.
pub const MAX_SYMLINKS: usize = 40;

/// Bit tipe di `st_mode`.
pub mod mode {
    pub const S_IFMT: u32 = 0o170_000;
    pub const S_IFREG: u32 = 0o100_000;
    pub const S_IFDIR: u32 = 0o040_000;
    pub const S_IFLNK: u32 = 0o120_000;
    pub const S_IFCHR: u32 = 0o020_000;
}

/// Kegagalan resolusi path. Lapisan syscall memetakannya ke errno.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// `ENOENT`.
    NotFound,
    /// `ENOTDIR`: komponen di tengah path bukan direktori.
    NotDirectory,
    /// `ELOOP`: terlalu banyak symlink.
    Loop,
    /// `ENAMETOOLONG`.
    NameTooLong,
}

/// Jenis node beserta isinya.
pub enum NodeKind {
    Directory(BTreeMap<String, Arc<Node>>),
    /// Isi file; menunjuk ke arsip initramfs, tidak disalin.
    File(&'static [u8]),
    Symlink(String),
    CharDevice {
        major: u32,
        minor: u32,
    },
}

/// Satu inode.
pub struct Node {
    pub ino: u64,
    /// Bit izin (`0o7777`), tanpa bit tipe.
    pub permissions: u32,
    pub kind: NodeKind,
}

/// Nilai `d_type` di `linux_dirent64`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FileType {
    CharDevice = 2,
    Directory = 4,
    Regular = 8,
    Symlink = 10,
}

impl Node {
    pub fn file_type(&self) -> FileType {
        match self.kind {
            NodeKind::Directory(_) => FileType::Directory,
            NodeKind::File(_) => FileType::Regular,
            NodeKind::Symlink(_) => FileType::Symlink,
            NodeKind::CharDevice { .. } => FileType::CharDevice,
        }
    }

    /// `st_mode`: tipe dan izin.
    pub fn mode(&self) -> u32 {
        let kind = match self.kind {
            NodeKind::Directory(_) => mode::S_IFDIR,
            NodeKind::File(_) => mode::S_IFREG,
            NodeKind::Symlink(_) => mode::S_IFLNK,
            NodeKind::CharDevice { .. } => mode::S_IFCHR,
        };
        kind | self.permissions
    }

    pub fn is_dir(&self) -> bool {
        matches!(self.kind, NodeKind::Directory(_))
    }

    pub fn children(&self) -> Option<&BTreeMap<String, Arc<Node>>> {
        match &self.kind {
            NodeKind::Directory(children) => Some(children),
            _ => None,
        }
    }

    /// Ukuran dalam byte: isi file atau panjang target symlink.
    pub fn size(&self) -> u64 {
        match &self.kind {
            NodeKind::File(data) => data.len() as u64,
            NodeKind::Symlink(target) => target.len() as u64,
            NodeKind::Directory(_) | NodeKind::CharDevice { .. } => 0,
        }
    }

    pub fn stat(&self) -> Stat {
        let (nlink, rdev) = match &self.kind {
            // "." dan entri di induk, ditambah ".." setiap subdirektori.
            NodeKind::Directory(children) => {
                let subdirs = children.values().filter(|c| c.is_dir()).count();
                (2 + subdirs as u64, 0)
            }
            NodeKind::CharDevice { major, minor } => (1, makedev(*major, *minor)),
            _ => (1, 0),
        };
        let size = self.size();
        Stat {
            dev: ROOT_DEVICE,
            ino: self.ino,
            nlink,
            mode: self.mode(),
            uid: 0,
            gid: 0,
            rdev,
            size,
            blksize: 4096,
            blocks: size.div_ceil(512),
        }
    }
}

/// Nomor perangkat sistem file initramfs (`st_dev`).
pub const ROOT_DEVICE: u64 = 1;

/// `makedev` glibc/musl: nomor perangkat 64 bit dari major dan minor.
pub const fn makedev(major: u32, minor: u32) -> u64 {
    let (major, minor) = (major as u64, minor as u64);
    ((major & 0xffff_f000) << 32)
        | ((major & 0xfff) << 8)
        | ((minor & 0xffff_ff00) << 12)
        | (minor & 0xff)
}

/// Isi `struct stat` yang dipakai. Waktu selalu nol untuk sekarang.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub size: u64,
    pub blksize: u64,
    pub blocks: u64,
}

impl Stat {
    /// Ukuran `struct stat` x86_64.
    pub const SIZE: usize = 144;

    /// Tata letak `struct stat` x86_64: `st_dev`, `st_ino`, `st_nlink`,
    /// `st_mode`, `st_uid`, `st_gid`, padding, `st_rdev`, `st_size`,
    /// `st_blksize`, `st_blocks`, lalu tiga pasang waktu dan cadangan.
    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..8].copy_from_slice(&self.dev.to_le_bytes());
        out[8..16].copy_from_slice(&self.ino.to_le_bytes());
        out[16..24].copy_from_slice(&self.nlink.to_le_bytes());
        out[24..28].copy_from_slice(&self.mode.to_le_bytes());
        out[28..32].copy_from_slice(&self.uid.to_le_bytes());
        out[32..36].copy_from_slice(&self.gid.to_le_bytes());
        out[40..48].copy_from_slice(&self.rdev.to_le_bytes());
        out[48..56].copy_from_slice(&self.size.to_le_bytes());
        out[56..64].copy_from_slice(&self.blksize.to_le_bytes());
        out[64..72].copy_from_slice(&self.blocks.to_le_bytes());
        out
    }
}

/// Menambah satu `struct linux_dirent64` ke `out`: `d_ino`, `d_off`,
/// `d_reclen`, `d_type`, lalu nama berakhiran NUL, dirata 8 byte.
/// `false` (tanpa menulis apa pun) jika tidak muat dalam `limit` byte.
pub fn push_dirent64(
    out: &mut Vec<u8>,
    limit: usize,
    ino: u64,
    next_offset: u64,
    file_type: FileType,
    name: &str,
) -> bool {
    let reclen = (19 + name.len() + 1).next_multiple_of(8);
    if out.len() + reclen > limit {
        return false;
    }
    let start = out.len();
    out.extend_from_slice(&ino.to_le_bytes());
    out.extend_from_slice(&next_offset.to_le_bytes());
    out.extend_from_slice(&(reclen as u16).to_le_bytes());
    out.push(file_type as u8);
    out.extend_from_slice(name.as_bytes());
    out.resize(start + reclen, 0);
    true
}

/// Hasil resolusi: node dan path kanonik absolutnya (tanpa symlink, `.`,
/// atau `..`).
#[derive(Clone)]
pub struct Resolved {
    pub node: Arc<Node>,
    pub path: String,
}

/// Pohon file hanya-baca.
pub struct Tree {
    root: Arc<Node>,
}

impl Tree {
    pub fn root(&self) -> &Arc<Node> {
        &self.root
    }

    /// Menyelesaikan `path`. Path relatif dimulai dari `base`, path kanonik
    /// absolut sebuah direktori (misalnya cwd proses). Symlink di komponen
    /// terakhir diikuti hanya jika `follow`, atau jika path diakhiri `/`.
    pub fn resolve(&self, base: &str, path: &str, follow: bool) -> Result<Resolved, Error> {
        if path.is_empty() {
            return Err(Error::NotFound);
        }
        if path.len() >= PATH_MAX || base.len() >= PATH_MAX {
            return Err(Error::NameTooLong);
        }
        let mut stack = Vec::new();
        let mut links = 0;
        if !path.starts_with('/') {
            self.walk(&mut stack, base, true, &mut links)?;
            if !self.current(&stack).is_dir() {
                return Err(Error::NotDirectory);
            }
        }
        self.walk(&mut stack, path, follow, &mut links)?;
        let node = self.current(&stack).clone();
        let mut canonical = String::new();
        for (name, _) in &stack {
            canonical.push('/');
            canonical.push_str(name);
        }
        if canonical.is_empty() {
            canonical.push('/');
        }
        Ok(Resolved {
            node,
            path: canonical,
        })
    }

    fn current<'a>(&'a self, stack: &'a [(String, Arc<Node>)]) -> &'a Arc<Node> {
        stack.last().map_or(&self.root, |(_, node)| node)
    }

    /// Berjalan sepanjang `path` mulai dari ujung `stack` (atau dari akar
    /// jika `path` absolut). `stack` berisi leluhur dari akar, jadi `..`
    /// cukup membuang ujungnya.
    fn walk(
        &self,
        stack: &mut Vec<(String, Arc<Node>)>,
        path: &str,
        follow: bool,
        links: &mut usize,
    ) -> Result<(), Error> {
        if path.starts_with('/') {
            stack.clear();
        }
        let trailing_slash = path.ends_with('/');
        let components: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        for (index, &name) in components.iter().enumerate() {
            let last = index + 1 == components.len();
            let children = self.current(stack).children().ok_or(Error::NotDirectory)?;
            match name {
                "." => {}
                ".." => {
                    stack.pop();
                }
                name if name.len() > NAME_MAX => return Err(Error::NameTooLong),
                name => {
                    let child = children.get(name).ok_or(Error::NotFound)?.clone();
                    match &child.kind {
                        NodeKind::Symlink(target) if !last || follow || trailing_slash => {
                            *links += 1;
                            if *links > MAX_SYMLINKS {
                                return Err(Error::Loop);
                            }
                            if target.is_empty() {
                                return Err(Error::NotFound);
                            }
                            // Target relatif dihitung dari direktori yang
                            // memuat symlink itu, yaitu ujung `stack` sekarang.
                            self.walk(stack, target, true, links)?;
                        }
                        _ => stack.push((name.to_owned(), child)),
                    }
                }
            }
        }
        if trailing_slash && !self.current(stack).is_dir() {
            return Err(Error::NotDirectory);
        }
        Ok(())
    }
}

/// Isi node yang akan ditambahkan ke [`TreeBuilder`].
pub enum Entry<'a> {
    Directory,
    File(&'static [u8]),
    Symlink(&'a str),
    CharDevice { major: u32, minor: u32 },
}

enum Building {
    Directory {
        permissions: u32,
        children: BTreeMap<String, Building>,
    },
    Leaf {
        permissions: u32,
        kind: NodeKind,
    },
}

/// Membangun [`Tree`] dari entri satu per satu, misalnya dari arsip cpio.
pub struct TreeBuilder {
    root: Building,
}

impl Default for TreeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl TreeBuilder {
    pub fn new() -> Self {
        Self {
            root: Building::Directory {
                permissions: 0o755,
                children: BTreeMap::new(),
            },
        }
    }

    /// Menambah node di `path` (relatif terhadap akar; `/` atau `./` di
    /// depan diabaikan). Direktori perantara dibuat otomatis dengan izin
    /// `0o755`. Entri yang datang belakangan menggantikan yang lebih dulu,
    /// seperti saat Linux membongkar initramfs. `false` jika `path` tidak
    /// sah (komponen `..`, nama terlalu panjang, atau melewati file).
    pub fn add(&mut self, path: &str, permissions: u32, entry: Entry<'_>) -> bool {
        let components: Vec<&str> = path
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .collect();
        if components.iter().any(|c| *c == ".." || c.len() > NAME_MAX) {
            return false;
        }
        let permissions = permissions & 0o7777;
        let Some((&name, parents)) = components.split_last() else {
            // Akar itu sendiri: hanya izinnya yang bisa diubah.
            if let (Building::Directory { permissions: p, .. }, Entry::Directory) =
                (&mut self.root, entry)
            {
                *p = permissions;
            }
            return true;
        };
        let mut dir = &mut self.root;
        for &parent in parents {
            let Building::Directory { children, .. } = dir else {
                return false;
            };
            dir = children
                .entry(parent.to_owned())
                .or_insert_with(|| Building::Directory {
                    permissions: 0o755,
                    children: BTreeMap::new(),
                });
        }
        let Building::Directory { children, .. } = dir else {
            return false;
        };
        let node = match entry {
            Entry::Directory => {
                if let Some(Building::Directory { permissions: p, .. }) = children.get_mut(name) {
                    *p = permissions;
                    return true;
                }
                Building::Directory {
                    permissions,
                    children: BTreeMap::new(),
                }
            }
            Entry::File(data) => Building::Leaf {
                permissions,
                kind: NodeKind::File(data),
            },
            Entry::Symlink(target) => Building::Leaf {
                permissions: 0o777,
                kind: NodeKind::Symlink(target.to_owned()),
            },
            Entry::CharDevice { major, minor } => Building::Leaf {
                permissions,
                kind: NodeKind::CharDevice { major, minor },
            },
        };
        children.insert(name.to_owned(), node);
        true
    }

    /// Membekukan pohon dan memberi nomor inode (akar = 1).
    pub fn finish(self) -> Tree {
        let mut next_ino = 1;
        Tree {
            root: freeze(self.root, &mut next_ino),
        }
    }
}

fn freeze(node: Building, next_ino: &mut u64) -> Arc<Node> {
    let ino = *next_ino;
    *next_ino += 1;
    match node {
        Building::Directory {
            permissions,
            children,
        } => Arc::new(Node {
            ino,
            permissions,
            kind: NodeKind::Directory(
                children
                    .into_iter()
                    .map(|(name, child)| (name, freeze(child, next_ino)))
                    .collect(),
            ),
        }),
        Building::Leaf { permissions, kind } => Arc::new(Node {
            ino,
            permissions,
            kind,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Tree {
        let mut builder = TreeBuilder::new();
        for (path, permissions, entry) in [
            ("bin", 0o755, Entry::Directory),
            ("bin/busybox", 0o755, Entry::File(b"\x7fELF")),
            ("bin/sh", 0o777, Entry::Symlink("busybox")),
            ("bin/loop", 0o777, Entry::Symlink("loop")),
            ("bin/dangling", 0o777, Entry::Symlink("missing")),
            ("usr/bin", 0o777, Entry::Symlink("../bin")),
            ("etc/motd", 0o644, Entry::File(b"hello\n")),
            ("abs", 0o777, Entry::Symlink("/etc")),
            ("dev/null", 0o666, Entry::CharDevice { major: 1, minor: 3 }),
        ] {
            assert!(builder.add(path, permissions, entry), "{path}");
        }
        builder.finish()
    }

    fn resolve(tree: &Tree, base: &str, path: &str) -> Result<String, Error> {
        tree.resolve(base, path, true).map(|r| r.path)
    }

    #[test]
    fn absolute_and_relative_paths_resolve_to_canonical_paths() {
        let tree = sample();
        assert_eq!(resolve(&tree, "/", "/"), Ok("/".into()));
        assert_eq!(
            resolve(&tree, "/", "/bin/busybox"),
            Ok("/bin/busybox".into())
        );
        assert_eq!(resolve(&tree, "/bin", "busybox"), Ok("/bin/busybox".into()));
        assert_eq!(
            resolve(&tree, "/bin", "./busybox"),
            Ok("/bin/busybox".into())
        );
        assert_eq!(
            resolve(&tree, "/bin", "../etc//motd"),
            Ok("/etc/motd".into())
        );
        assert_eq!(resolve(&tree, "/", "/../../bin/."), Ok("/bin".into()));
        assert_eq!(resolve(&tree, "/etc", ".."), Ok("/".into()));
    }

    #[test]
    fn symlinks_are_followed_relative_to_their_directory() {
        let tree = sample();
        assert_eq!(resolve(&tree, "/", "/bin/sh"), Ok("/bin/busybox".into()));
        assert_eq!(
            resolve(&tree, "/", "/usr/bin/sh"),
            Ok("/bin/busybox".into())
        );
        assert_eq!(resolve(&tree, "/usr", "bin/../etc"), Ok("/etc".into()));
        assert_eq!(resolve(&tree, "/", "/abs/motd"), Ok("/etc/motd".into()));

        // Tanpa `follow`, symlink terakhir dikembalikan apa adanya...
        let link = tree.resolve("/", "/usr/bin", false).unwrap();
        assert_eq!(link.path, "/usr/bin");
        assert!(matches!(&link.node.kind, NodeKind::Symlink(t) if t == "../bin"));
        // ...kecuali diakhiri `/`, yang meminta direktori.
        let dir = tree.resolve("/", "/usr/bin/", false).unwrap();
        assert_eq!(dir.path, "/bin");
    }

    #[test]
    fn broken_paths_report_linux_errors() {
        let tree = sample();
        assert_eq!(resolve(&tree, "/", "/nope"), Err(Error::NotFound));
        assert_eq!(resolve(&tree, "/", ""), Err(Error::NotFound));
        assert_eq!(resolve(&tree, "/", "/bin/dangling"), Err(Error::NotFound));
        assert_eq!(resolve(&tree, "/", "/etc/motd/x"), Err(Error::NotDirectory));
        assert_eq!(resolve(&tree, "/", "/etc/motd/"), Err(Error::NotDirectory));
        assert_eq!(
            resolve(&tree, "/", "/etc/motd/.."),
            Err(Error::NotDirectory)
        );
        assert_eq!(resolve(&tree, "/etc/motd", "x"), Err(Error::NotDirectory));
        assert_eq!(resolve(&tree, "/", "/bin/loop"), Err(Error::Loop));
        let long = "x".repeat(NAME_MAX + 1);
        assert_eq!(resolve(&tree, "/", &long), Err(Error::NameTooLong));
        let deep = "/a".repeat(PATH_MAX / 2);
        assert_eq!(resolve(&tree, "/", &deep), Err(Error::NameTooLong));
        // Symlink yang tidak diikuti boleh menggantung.
        assert!(tree.resolve("/", "/bin/dangling", false).is_ok());
    }

    #[test]
    fn builder_creates_parents_and_later_entries_win() {
        let mut builder = TreeBuilder::new();
        assert!(builder.add("./a/b/c", 0o600, Entry::File(b"1")));
        assert!(builder.add("/a/b/c", 0o644, Entry::File(b"22")));
        assert!(builder.add("a", 0o700, Entry::Directory));
        assert!(
            !builder.add("a/b/c/d", 0o644, Entry::File(b"x")),
            "through a file"
        );
        assert!(!builder.add("a/../x", 0o644, Entry::File(b"x")));
        let tree = builder.finish();
        let file = tree.resolve("/", "/a/b/c", true).unwrap().node;
        assert_eq!((file.size(), file.permissions), (2, 0o644));
        let a = tree.resolve("/", "/a", true).unwrap().node;
        assert_eq!(a.mode(), mode::S_IFDIR | 0o700);
        let b = tree.resolve("/", "/a/b", true).unwrap().node;
        assert_eq!(b.permissions, 0o755);
        // Nomor inode unik.
        let inos = [tree.root().ino, a.ino, b.ino, file.ino];
        assert!(
            inos.iter()
                .all(|i| inos.iter().filter(|j| *j == i).count() == 1)
        );
    }

    #[test]
    fn stat_uses_the_x86_64_layout() {
        let tree = sample();
        let null = tree.resolve("/", "/dev/null", true).unwrap().node;
        let stat = null.stat();
        assert_eq!(stat.mode, mode::S_IFCHR | 0o666);
        assert_eq!(stat.rdev, 0x103, "makedev(1, 3)");
        let bytes = stat.to_bytes();
        assert_eq!(
            u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
            null.ino
        );
        assert_eq!(
            u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            stat.mode
        );
        assert_eq!(u64::from_le_bytes(bytes[40..48].try_into().unwrap()), 0x103);

        let motd = tree.resolve("/", "/etc/motd", true).unwrap().node.stat();
        assert_eq!((motd.size, motd.blocks, motd.nlink), (6, 1, 1));
        let bytes = motd.to_bytes();
        assert_eq!(u64::from_le_bytes(bytes[48..56].try_into().unwrap()), 6);
        // `/` berisi bin, usr, etc, dan dev.
        assert_eq!(tree.root().stat().nlink, 6);
        assert_eq!(makedev(4, 64), 0x440);
        assert_eq!(makedev(259, 1 << 20), 0x1_0001_0300);
    }

    #[test]
    fn dirents_are_aligned_and_respect_the_limit() {
        let mut out = Vec::new();
        assert!(push_dirent64(&mut out, 64, 7, 1, FileType::Directory, "."));
        assert_eq!(out.len(), 24);
        assert_eq!(u64::from_le_bytes(out[0..8].try_into().unwrap()), 7);
        assert_eq!(u64::from_le_bytes(out[8..16].try_into().unwrap()), 1);
        assert_eq!(u16::from_le_bytes(out[16..18].try_into().unwrap()), 24);
        assert_eq!((out[18], out[19], out[20]), (4, b'.', 0));
        assert!(!push_dirent64(
            &mut out,
            64,
            8,
            2,
            FileType::Regular,
            "a-name-that-is-too-long-to-fit"
        ));
        assert_eq!(out.len(), 24, "nothing written when it does not fit");
        assert!(push_dirent64(
            &mut out,
            64,
            8,
            2,
            FileType::Regular,
            "busybox"
        ));
        assert_eq!(out.len(), 24 + 32);
    }
}

//! Sistem file: pohon dari initramfs, file terbuka, dan tabel fd.
//!
//! Untuk sekarang hanya ada satu sistem file, hanya-baca, yang dibangun dari
//! arsip initramfs saat boot (crate `vfs`). Node perangkat karakter di arsip
//! itu (`/dev/console`, `/dev/null`, ...) menunjuk ke driver kernel lewat
//! nomor major dan minor, seperti di Linux. VFS lengkap dengan mount, tmpfs,
//! dan devfs datang di v0.4.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use vfs::{Entry, Node, NodeKind, Resolved, Stat, Tree, TreeBuilder};

use crate::sync::{Once, SpinLock};

static TREE: Once<Tree> = Once::new();

/// Membangun pohon file dari arsip initramfs (cpio newc).
pub fn init(archive: &'static [u8]) {
    let mut builder = TreeBuilder::new();
    let mut count = 0;
    for entry in cpio::entries(archive) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                log::warn!("initramfs: {error}; ignoring the rest of the archive");
                break;
            }
        };
        let content = if entry.is_dir() {
            Entry::Directory
        } else if entry.is_file() {
            Entry::File(entry.data)
        } else if entry.is_symlink() {
            match core::str::from_utf8(entry.data) {
                Ok(target) => Entry::Symlink(target),
                Err(_) => {
                    log::warn!("initramfs: {}: symlink target is not UTF-8", entry.name);
                    continue;
                }
            }
        } else if entry.is_char_device() {
            let (major, minor) = entry.rdev;
            Entry::CharDevice { major, minor }
        } else {
            log::warn!("initramfs: {}: unsupported file type", entry.name);
            continue;
        };
        if builder.add(entry.name, entry.mode, content) {
            count += 1;
        } else {
            log::warn!("initramfs: {}: invalid path", entry.name);
        }
    }
    TREE.set(builder.finish());
    log::info!("initramfs: {count} entries");
}

/// Menyelesaikan `path` relatif terhadap direktori `base` (path kanonik).
pub fn lookup(base: &str, path: &str, follow: bool) -> Result<Resolved, vfs::Error> {
    TREE.get()
        .ok_or(vfs::Error::NotFound)?
        .resolve(base, path, follow)
}

/// Driver di balik node perangkat karakter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// Terminal konsol (`/dev/console`, `/dev/tty`).
    Terminal,
    /// `/dev/null`.
    Null,
    /// `/dev/zero`.
    Zero,
}

impl Device {
    /// Driver untuk nomor perangkat Linux `(major, minor)`.
    pub fn from_number(major: u32, minor: u32) -> Option<Self> {
        match (major, minor) {
            (5, 0 | 1) => Some(Self::Terminal),
            (1, 3) => Some(Self::Null),
            (1, 5) => Some(Self::Zero),
            _ => None,
        }
    }
}

/// Isi file terbuka.
#[derive(Clone, Copy)]
pub enum Contents {
    Device(Device),
    Regular(&'static [u8]),
    Directory,
}

pub const O_ACCMODE: u32 = 0o3;
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 0o1;
pub const O_RDWR: u32 = 0o2;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;

/// File terbuka ("open file description"): dipakai bersama oleh fd hasil
/// `dup` dan `fork`, termasuk offset-nya.
pub struct File {
    /// Node asalnya; `None` untuk konsol yang dibuka tanpa initramfs.
    pub node: Option<Arc<Node>>,
    /// Path kanonik saat dibuka (dipakai `fchdir`, `openat`, dan `..`).
    pub path: String,
    contents: Contents,
    /// Posisi baca. Kernel tidak di-preempt di tengah syscall dan hanya ada
    /// satu CPU, jadi baca lalu tulis offset sudah atomik; di SMP (v0.5)
    /// ini menjadi lock seperti `f_pos_lock` di Linux.
    offset: SpinLock<u64>,
    /// Mode akses dan flag status (`O_APPEND`, `O_NONBLOCK`).
    flags: AtomicU32,
}

impl File {
    pub fn new(resolved: Resolved, contents: Contents, flags: u32) -> Arc<Self> {
        Arc::new(Self {
            node: Some(resolved.node),
            path: resolved.path,
            contents,
            offset: SpinLock::new(0),
            flags: AtomicU32::new(flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)),
        })
    }

    /// Konsol untuk stdin, stdout, dan stderr proses dari kernel:
    /// `/dev/console`, atau terminal tanpa node jika initramfs tidak
    /// menyediakannya.
    pub fn console() -> Arc<Self> {
        if let Ok(resolved) = lookup("/", "/dev/console", true)
            && let NodeKind::CharDevice { major, minor } = resolved.node.kind
            && Device::from_number(major, minor) == Some(Device::Terminal)
        {
            return Self::new(resolved, Contents::Device(Device::Terminal), O_RDWR);
        }
        Arc::new(Self {
            node: None,
            path: String::from("/dev/console"),
            contents: Contents::Device(Device::Terminal),
            offset: SpinLock::new(0),
            flags: AtomicU32::new(O_RDWR),
        })
    }

    pub fn contents(&self) -> Contents {
        self.contents
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self.contents, Contents::Device(Device::Terminal))
    }

    pub fn is_directory(&self) -> bool {
        matches!(self.contents, Contents::Directory)
    }

    pub fn readable(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & O_ACCMODE != O_WRONLY
    }

    pub fn writable(&self) -> bool {
        matches!(
            self.flags.load(Ordering::Relaxed) & O_ACCMODE,
            O_WRONLY | O_RDWR
        )
    }

    pub fn flags(&self) -> u32 {
        self.flags.load(Ordering::Relaxed)
    }

    /// `F_SETFL`: hanya `O_APPEND` dan `O_NONBLOCK` yang bisa diubah.
    pub fn set_status_flags(&self, flags: u32) {
        let changeable = O_APPEND | O_NONBLOCK;
        let old = self.flags.load(Ordering::Relaxed);
        self.flags.store(
            (old & !changeable) | (flags & changeable),
            Ordering::Relaxed,
        );
    }

    pub fn offset(&self) -> u64 {
        *self.offset.lock()
    }

    pub fn set_offset(&self, offset: u64) {
        *self.offset.lock() = offset;
    }

    pub fn stat(&self) -> Stat {
        match &self.node {
            Some(node) => node.stat(),
            None => Stat {
                dev: vfs::ROOT_DEVICE,
                ino: 0,
                nlink: 1,
                mode: vfs::mode::S_IFCHR | 0o600,
                uid: 0,
                gid: 0,
                rdev: vfs::makedev(5, 1),
                size: 0,
                blksize: 4096,
                blocks: 0,
            },
        }
    }
}

/// Satu fd: file terbuka dan flag milik fd itu sendiri.
#[derive(Clone)]
pub struct Descriptor {
    pub file: Arc<File>,
    /// `FD_CLOEXEC`: ditutup saat `execve`.
    pub cloexec: bool,
}

/// Jumlah fd paling banyak per proses, seperti `RLIMIT_NOFILE` bawaan Linux.
pub const MAX_FDS: usize = 1024;

/// Tabel fd satu proses. `fork` menyalinnya; fd di kedua proses menunjuk
/// file terbuka yang sama.
#[derive(Clone, Default)]
pub struct FdTable {
    slots: Vec<Option<Descriptor>>,
}

impl FdTable {
    /// Tabel dengan `file` di fd 0, 1, dan 2.
    pub fn with_stdio(file: Arc<File>) -> Self {
        let descriptor = Descriptor {
            file,
            cloexec: false,
        };
        Self {
            slots: alloc::vec![Some(descriptor); 3],
        }
    }

    pub fn get(&self, fd: u64) -> Option<&Descriptor> {
        self.slots.get(usize::try_from(fd).ok()?)?.as_ref()
    }

    pub fn get_mut(&mut self, fd: u64) -> Option<&mut Descriptor> {
        self.slots.get_mut(usize::try_from(fd).ok()?)?.as_mut()
    }

    /// Memasang `descriptor` di fd kosong terkecil yang tidak kurang dari
    /// `min`. `None` jika tabel penuh.
    pub fn insert(&mut self, descriptor: Descriptor, min: usize) -> Option<usize> {
        let fd = (min..MAX_FDS).find(|&fd| self.slots.get(fd).is_none_or(Option::is_none))?;
        if fd >= self.slots.len() {
            self.slots.resize(fd + 1, None);
        }
        self.slots[fd] = Some(descriptor);
        Some(fd)
    }

    /// Memasang `descriptor` tepat di `fd` (`dup2`), mengembalikan yang
    /// digantikan. `fd` harus kurang dari [`MAX_FDS`].
    pub fn replace(&mut self, fd: usize, descriptor: Descriptor) -> Option<Descriptor> {
        assert!(fd < MAX_FDS);
        if fd >= self.slots.len() {
            self.slots.resize(fd + 1, None);
        }
        self.slots[fd].replace(descriptor)
    }

    pub fn remove(&mut self, fd: u64) -> Option<Descriptor> {
        self.slots.get_mut(usize::try_from(fd).ok()?)?.take()
    }

    /// Menutup semua fd bertanda `FD_CLOEXEC` (saat `execve`).
    pub fn close_on_exec(&mut self) {
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|d| d.cloexec) {
                *slot = None;
            }
        }
    }
}

//! Reader-writer lock async.

use core::cell::UnsafeCell;
use core::fmt;
use core::future::Future;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::panic::Location;
use core::pin::Pin;
use core::task::{Context, Poll};

use super::semaphore::{Acquire, Semaphore, SemaphorePermit};

/// Jumlah pembaca bersamaan terbesar. Penulis mengambil semua izin ini
/// sekaligus.
const MAX_READERS: usize = (u32::MAX >> 3) as usize;

/// Reader-writer lock async: banyak pembaca sekaligus, atau satu penulis.
///
/// Dibangun di atas [`Semaphore`] yang FIFO. Penulis yang sedang antre
/// menahan pembaca yang datang sesudahnya, jadi penulis tidak bisa kelaparan
/// oleh arus pembaca yang tidak pernah berhenti.
pub struct RwLock<T: ?Sized> {
    semaphore: Semaphore,
    value: UnsafeCell<T>,
}

// SAFETY: lock memindahkan akses ke `T` antar thread.
unsafe impl<T: ?Sized + Send> Send for RwLock<T> {}
// SAFETY: pembaca berbagi `&T` antar thread (butuh `T: Sync`), dan penulis
// memindahkan akses eksklusif (butuh `T: Send`).
unsafe impl<T: ?Sized + Send + Sync> Sync for RwLock<T> {}

impl<T> RwLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            semaphore: Semaphore::new(MAX_READERS),
            value: UnsafeCell::new(value),
        }
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Menunggu akses baca.
    #[track_caller]
    pub fn read(&self) -> Read<'_, T> {
        Read {
            lock: self,
            acquire: self.semaphore.acquire_at(1, Location::caller()),
        }
    }

    /// Menunggu akses tulis.
    #[track_caller]
    pub fn write(&self) -> Write<'_, T> {
        Write {
            lock: self,
            acquire: self.semaphore.acquire_at(MAX_READERS, Location::caller()),
        }
    }

    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        let permit = self.semaphore.try_acquire().ok()?;
        Some(RwLockReadGuard {
            lock: self,
            _permit: permit,
            _marker: PhantomData,
        })
    }

    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        let permit = self.semaphore.try_acquire_many(MAX_READERS).ok()?;
        Some(RwLockWriteGuard {
            lock: self,
            _permit: permit,
            _marker: PhantomData,
        })
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

impl<T: ?Sized> fmt::Debug for RwLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RwLock { .. }")
    }
}

/// Future dari [`RwLock::read`].
#[must_use = "futures do nothing unless awaited"]
pub struct Read<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    acquire: Acquire<'a>,
}

impl<'a, T: ?Sized> Future for Read<'a, T> {
    type Output = RwLockReadGuard<'a, T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let lock = self.lock;
        Pin::new(&mut self.acquire)
            .poll(cx)
            .map(|permit| RwLockReadGuard {
                lock,
                _permit: permit.expect("rwlock semaphore is never closed"),
                _marker: PhantomData,
            })
    }
}

/// Future dari [`RwLock::write`].
#[must_use = "futures do nothing unless awaited"]
pub struct Write<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    acquire: Acquire<'a>,
}

impl<'a, T: ?Sized> Future for Write<'a, T> {
    type Output = RwLockWriteGuard<'a, T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let lock = self.lock;
        Pin::new(&mut self.acquire)
            .poll(cx)
            .map(|permit| RwLockWriteGuard {
                lock,
                _permit: permit.expect("rwlock semaphore is never closed"),
                _marker: PhantomData,
            })
    }
}

/// Akses baca. Dilepas saat di-drop.
pub struct RwLockReadGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    _permit: SemaphorePermit<'a>,
    /// `Send` dan `Sync` hanya jika `T: Sync`, sama seperti `&T`.
    _marker: PhantomData<&'a T>,
}

impl<T: ?Sized> Deref for RwLockReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: selama ada pembaca, penulis tidak bisa mendapat semua izin.
        unsafe { &*self.lock.value.get() }
    }
}

/// Akses tulis. Dilepas saat di-drop.
pub struct RwLockWriteGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
    _permit: SemaphorePermit<'a>,
    /// `Send` hanya jika `T: Send` dan `Sync` hanya jika `T: Sync`, sama
    /// seperti `&mut T`.
    _marker: PhantomData<&'a mut T>,
}

impl<T: ?Sized> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: penulis memegang semua izin, jadi aksesnya eksklusif.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> DerefMut for RwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: seperti `deref`.
        unsafe { &mut *self.lock.value.get() }
    }
}

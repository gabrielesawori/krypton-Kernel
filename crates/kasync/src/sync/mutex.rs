//! Mutex async.

use core::cell::UnsafeCell;
use core::fmt;
use core::future::Future;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::panic::Location;
use core::pin::Pin;
use core::task::{Context, Poll};

use super::semaphore::{Acquire, Semaphore, SemaphorePermit};

/// Mutex async: menunggu lock dengan `.await`, bukan dengan berputar, dan
/// guard-nya boleh dipegang melewati `.await`. Antrean penunggu FIFO.
///
/// Untuk bagian kritis pendek yang tidak pernah menunggu, `SpinLock` kernel
/// lebih murah.
pub struct Mutex<T: ?Sized> {
    semaphore: Semaphore,
    value: UnsafeCell<T>,
}

// SAFETY: mutex hanya memindahkan akses ke `T` antar thread, satu pemegang
// pada satu waktu, jadi cukup `T: Send`.
unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
// SAFETY: seperti di atas; `&Mutex<T>` hanya memberi akses ke `T` lewat
// guard yang eksklusif.
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Self {
            semaphore: Semaphore::new(1),
            value: UnsafeCell::new(value),
        }
    }

    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Menunggu lock.
    #[track_caller]
    pub fn lock(&self) -> Lock<'_, T> {
        Lock {
            mutex: self,
            acquire: self.semaphore.acquire_at(1, Location::caller()),
        }
    }

    /// Mengambil lock jika sedang bebas dan tidak ada yang antre.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        let permit = self.semaphore.try_acquire().ok()?;
        Some(MutexGuard::new(self, permit))
    }

    /// Akses langsung: `&mut self` sudah menjamin tidak ada pemegang lain.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T: ?Sized> fmt::Debug for Mutex<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mutex { .. }")
    }
}

/// Future dari [`Mutex::lock`].
#[must_use = "futures do nothing unless awaited"]
pub struct Lock<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
    acquire: Acquire<'a>,
}

impl<'a, T: ?Sized> Future for Lock<'a, T> {
    type Output = MutexGuard<'a, T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mutex = self.mutex;
        Pin::new(&mut self.acquire)
            .poll(cx)
            .map(|permit| MutexGuard::new(mutex, permit.expect("mutex semaphore is never closed")))
    }
}

/// Bukti lock dipegang. Lock dilepas saat guard di-drop.
pub struct MutexGuard<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
    _permit: SemaphorePermit<'a>,
    /// Membuat guard `Send` hanya jika `T: Send` dan `Sync` hanya jika
    /// `T: Sync`, sama seperti `&mut T`.
    _marker: PhantomData<&'a mut T>,
}

impl<'a, T: ?Sized> MutexGuard<'a, T> {
    fn new(mutex: &'a Mutex<T>, permit: SemaphorePermit<'a>) -> Self {
        Self {
            mutex,
            _permit: permit,
            _marker: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: guard memegang satu-satunya izin semaphore, jadi aksesnya
        // eksklusif.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: seperti `deref`.
        unsafe { &mut *self.mutex.value.get() }
    }
}

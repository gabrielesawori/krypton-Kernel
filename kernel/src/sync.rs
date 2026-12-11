//! Primitif sinkronisasi.
//!
//! `SpinLock` di sini adalah versi M0: belum mematikan interrupt karena
//! interrupt memang belum diaktifkan. Mulai v0.1 lock ini wajib mematikan IRQ
//! selama dipegang (ROADMAP §4.2).
//!
//! Guard-nya bertipe `!Send`. Nanti semua future task wajib `Send`, jadi
//! memegang spinlock melewati `.await` akan gagal dikompilasi.

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

/// Lock yang menunggu dengan berputar (busy-wait).
pub struct SpinLock<T> {
    locked: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: `value` hanya bisa diakses lewat guard, dan paling banyak satu guard
// ada pada satu waktu. Jadi berbagi `SpinLock` antar CPU aman selama `T` boleh
// berpindah antar CPU.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            value: UnsafeCell::new(value),
        }
    }

    /// Mengambil lock, berputar sampai lock tersedia.
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_lock() {
                return guard;
            }
            // Tunggu dengan pembacaan biasa supaya cache line tidak terus
            // diperebutkan oleh compare-exchange.
            while self.locked.load(Ordering::Relaxed) {
                spin_loop();
            }
        }
    }

    /// Mengambil lock jika sedang bebas.
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| SpinLockGuard {
                lock: self,
                _not_send: PhantomData,
            })
    }
}

/// Bukti bahwa lock sedang dipegang. Lock dilepas saat guard di-drop.
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    /// Membuat guard `!Send` (lihat dokumentasi modul).
    _not_send: PhantomData<*mut ()>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: guard ini ada berarti lock dipegang secara eksklusif.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: guard ini ada berarti lock dipegang secara eksklusif.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::SpinLock;

    ktest::ktest! {
        fn lock_gives_access_to_value() {
            let lock = SpinLock::new(1);
            *lock.lock() += 1;
            assert_eq!(*lock.lock(), 2);
        }
    }

    ktest::ktest! {
        fn try_lock_fails_while_held() {
            let lock = SpinLock::new(());
            let guard = lock.lock();
            assert!(lock.try_lock().is_none());
            drop(guard);
            assert!(lock.try_lock().is_some());
        }
    }
}

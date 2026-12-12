//! Primitif atomik yang dipakai kasync.
//!
//! Di bawah `--cfg loom`, atomik diganti dengan versi loom sehingga model
//! checker bisa menjelajahi semua urutan eksekusi yang mungkin. Hanya modul
//! yang diuji loom (state task, inbox, `AtomicWaker`) yang memakai shim ini.

#[cfg(loom)]
pub(crate) use loom::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

#[cfg(not(loom))]
pub(crate) use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

/// `UnsafeCell` dengan API loom: akses lewat closure, sehingga loom bisa
/// memeriksa akses yang tumpang tindih.
#[cfg(loom)]
pub(crate) use loom::cell::UnsafeCell;

#[cfg(not(loom))]
#[derive(Debug)]
pub(crate) struct UnsafeCell<T>(core::cell::UnsafeCell<T>);

#[cfg(not(loom))]
impl<T> UnsafeCell<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(core::cell::UnsafeCell::new(value))
    }

    pub(crate) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
        f(self.0.get())
    }
}

/// Spinlock sederhana untuk struktur milik executor (daftar task, timer).
///
/// Tidak mematikan interrupt, jadi **tidak boleh** dipakai dari handler
/// interrupt. Jalur yang dipanggil interrupt (`wake`) sengaja tidak memakai
/// lock sama sekali.
#[cfg(not(loom))]
pub(crate) mod spin {
    use core::cell::UnsafeCell;
    use core::hint::spin_loop;
    use core::ops::{Deref, DerefMut};
    use core::sync::atomic::{AtomicBool, Ordering};

    pub(crate) struct SpinMutex<T> {
        locked: AtomicBool,
        value: UnsafeCell<T>,
    }

    // SAFETY: `value` hanya diakses lewat guard, dan paling banyak satu guard
    // ada pada satu waktu.
    unsafe impl<T: Send> Sync for SpinMutex<T> {}

    impl<T> SpinMutex<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self {
                locked: AtomicBool::new(false),
                value: UnsafeCell::new(value),
            }
        }

        pub(crate) fn lock(&self) -> SpinGuard<'_, T> {
            while self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                while self.locked.load(Ordering::Relaxed) {
                    spin_loop();
                }
            }
            SpinGuard { mutex: self }
        }
    }

    pub(crate) struct SpinGuard<'a, T> {
        mutex: &'a SpinMutex<T>,
    }

    impl<T> Deref for SpinGuard<'_, T> {
        type Target = T;

        fn deref(&self) -> &T {
            // SAFETY: guard ini ada berarti lock dipegang secara eksklusif.
            unsafe { &*self.mutex.value.get() }
        }
    }

    impl<T> DerefMut for SpinGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            // SAFETY: guard ini ada berarti lock dipegang secara eksklusif.
            unsafe { &mut *self.mutex.value.get() }
        }
    }

    impl<T> Drop for SpinGuard<'_, T> {
        fn drop(&mut self) {
            self.mutex.locked.store(false, Ordering::Release);
        }
    }
}

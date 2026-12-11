//! Primitif sinkronisasi.
//!
//! [`SpinLock`] mematikan interrupt di CPU ini selama dipegang (ROADMAP
//! §4.2), seperti `spin_lock_irqsave` di Linux. Tanpa itu, handler interrupt
//! yang mengambil lock yang sama dengan kode yang diselanya akan berputar
//! selamanya. Guard menyimpan status interrupt sebelumnya dan memulihkannya
//! saat di-drop, jadi lock boleh bersarang asalkan guard di-drop dalam urutan
//! terbalik dari pengambilannya.
//!
//! Guard-nya bertipe `!Send`. Nanti semua future task wajib `Send`, jadi
//! memegang spinlock melewati `.await` akan gagal dikompilasi.

use core::cell::UnsafeCell;
use core::hint::spin_loop;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use arch::cpu::{self, SavedInterrupts};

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

    /// Mematikan interrupt, lalu mengambil lock, berputar sampai tersedia.
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        let interrupts = cpu::save_and_disable_interrupts();
        while !self.acquire() {
            // Tunggu dengan pembacaan biasa supaya cache line tidak terus
            // diperebutkan oleh compare-exchange.
            while self.locked.load(Ordering::Relaxed) {
                spin_loop();
            }
        }
        self.guard(interrupts)
    }

    /// Mengambil lock jika sedang bebas.
    #[cfg_attr(
        not(feature = "ktest"),
        expect(dead_code, reason = "first user is the panic path of the console")
    )]
    pub fn try_lock(&self) -> Option<SpinLockGuard<'_, T>> {
        let interrupts = cpu::save_and_disable_interrupts();
        if self.acquire() {
            Some(self.guard(interrupts))
        } else {
            cpu::restore_interrupts(interrupts);
            None
        }
    }

    fn acquire(&self) -> bool {
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    fn guard(&self, interrupts: SavedInterrupts) -> SpinLockGuard<'_, T> {
        SpinLockGuard {
            lock: self,
            interrupts: Some(interrupts),
            _not_send: PhantomData,
        }
    }
}

/// Bukti bahwa lock sedang dipegang. Lock dilepas dan status interrupt
/// dipulihkan saat guard di-drop.
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
    /// Selalu `Some` sampai `drop`.
    interrupts: Option<SavedInterrupts>,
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
        if let Some(interrupts) = self.interrupts.take() {
            cpu::restore_interrupts(interrupts);
        }
    }
}

const EMPTY: u8 = 0;
const WRITING: u8 = 1;
const READY: u8 = 2;

/// Nilai yang diisi tepat sekali lalu hanya dibaca, misalnya konfigurasi
/// platform yang ditemukan saat boot.
pub struct Once<T> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<T>>,
}

// SAFETY: nilai hanya ditulis sekali, oleh pemenang compare-exchange, sebelum
// state menjadi `READY` (Release). Pembaca hanya melihatnya setelah membaca
// `READY` (Acquire), lalu hanya lewat `&T`.
unsafe impl<T: Send + Sync> Sync for Once<T> {}

impl<T> Once<T> {
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(EMPTY),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Mengisi nilai. Panic jika sudah pernah diisi.
    pub fn set(&self, value: T) -> &T {
        let won = self
            .state
            .compare_exchange(EMPTY, WRITING, Ordering::Acquire, Ordering::Relaxed)
            .is_ok();
        assert!(won, "Once value set twice");
        // SAFETY: hanya pemenang compare-exchange yang sampai di sini, dan
        // belum ada pembaca karena state belum `READY`.
        let value = unsafe { (*self.value.get()).write(value) };
        self.state.store(READY, Ordering::Release);
        value
    }

    /// Nilai yang sudah diisi, jika ada.
    pub fn get(&self) -> Option<&T> {
        if self.state.load(Ordering::Acquire) == READY {
            // SAFETY: state `READY` berarti nilai sudah ditulis lengkap dan
            // tidak akan diubah lagi.
            Some(unsafe { (*self.value.get()).assume_init_ref() })
        } else {
            None
        }
    }
}

impl<T> Drop for Once<T> {
    fn drop(&mut self) {
        if *self.state.get_mut() == READY {
            // SAFETY: nilai sudah diisi dan tidak ada yang meminjamnya lagi.
            unsafe { self.value.get_mut().assume_init_drop() };
        }
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::{Once, SpinLock};
    use arch::cpu;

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

    ktest::ktest! {
        fn lock_disables_interrupts_while_held() {
            assert!(cpu::interrupts_enabled(), "tests run with interrupts on");
            let outer = SpinLock::new(());
            let inner = SpinLock::new(());
            {
                let _outer = outer.lock();
                assert!(!cpu::interrupts_enabled());
                {
                    let _inner = inner.lock();
                    assert!(!cpu::interrupts_enabled());
                }
                // Melepas lock dalam tidak boleh menyalakan interrupt selama
                // lock luar masih dipegang.
                assert!(!cpu::interrupts_enabled());
            }
            assert!(cpu::interrupts_enabled());

            let held = outer.lock();
            assert!(outer.try_lock().is_none());
            drop(held);
            assert!(cpu::interrupts_enabled(), "failed try_lock restores interrupts");
        }

        fn once_is_set_exactly_once() {
            let once = Once::new();
            assert_eq!(once.get(), None);
            assert_eq!(*once.set(5), 5);
            assert_eq!(once.get(), Some(&5));
        }
    }
}

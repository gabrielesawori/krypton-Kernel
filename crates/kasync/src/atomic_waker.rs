//! Slot satu waker yang bisa diisi dari task dan dibangunkan dari mana saja,
//! termasuk handler interrupt.
//!
//! Algoritmanya sama dengan `AtomicWaker` di crate `futures`: dua bit
//! (`REGISTERING`, `WAKING`) menjaga agar penyimpanan waker dan
//! pengambilannya tidak pernah tumpang tindih, tanpa lock dan tanpa alokasi.

use core::task::Waker;

use crate::shim::Ordering::{AcqRel, Acquire, Release};
use crate::shim::{AtomicUsize, UnsafeCell};

const WAITING: usize = 0;
const REGISTERING: usize = 0b01;
const WAKING: usize = 0b10;

pub struct AtomicWaker {
    state: AtomicUsize,
    waker: UnsafeCell<Option<Waker>>,
}

// SAFETY: `waker` hanya diakses oleh pemegang bit `REGISTERING` atau
// `WAKING`, yang didapat lewat operasi atomik dan tidak pernah dimiliki dua
// pihak sekaligus.
unsafe impl Send for AtomicWaker {}
// SAFETY: seperti di atas.
unsafe impl Sync for AtomicWaker {}

impl Default for AtomicWaker {
    fn default() -> Self {
        Self::new()
    }
}

impl AtomicWaker {
    #[cfg(not(loom))]
    pub const fn new() -> Self {
        Self {
            state: AtomicUsize::new(WAITING),
            waker: UnsafeCell::new(None),
        }
    }

    #[cfg(loom)]
    pub fn new() -> Self {
        Self {
            state: AtomicUsize::new(WAITING),
            waker: UnsafeCell::new(None),
        }
    }

    /// Menyimpan `waker` untuk dibangunkan nanti, menggantikan waker lama.
    ///
    /// Hanya satu pihak yang boleh memanggil `register` pada satu waktu
    /// (biasanya satu-satunya task yang menunggu). Jika `wake` berjalan
    /// bersamaan, `waker` langsung dibangunkan.
    pub fn register(&self, waker: &Waker) {
        match self
            .state
            .compare_exchange(WAITING, REGISTERING, Acquire, Acquire)
            .unwrap_or_else(|actual| actual)
        {
            WAITING => {
                // SAFETY: bit `REGISTERING` milik kita, jadi tidak ada pihak
                // lain yang menyentuh slot.
                let old = self.waker.with_mut(|slot| unsafe {
                    match &*slot {
                        Some(current) if current.will_wake(waker) => None,
                        _ => (*slot).replace(waker.clone()),
                    }
                });
                match self
                    .state
                    .compare_exchange(REGISTERING, WAITING, AcqRel, Acquire)
                {
                    Ok(_) => drop(old),
                    Err(actual) => {
                        // `wake` datang selagi kita menyimpan. Ia tidak bisa
                        // mengambil waker, jadi kitalah yang membangunkan.
                        debug_assert_eq!(actual, REGISTERING | WAKING);
                        // SAFETY: bit `REGISTERING` masih milik kita.
                        let waker = self.waker.with_mut(|slot| unsafe { (*slot).take() });
                        self.state.swap(WAITING, AcqRel);
                        drop(old);
                        if let Some(waker) = waker {
                            waker.wake();
                        }
                    }
                }
            }
            WAKING => {
                // `wake` sedang berjalan dan mungkin sudah mengambil waker
                // lama. Bangunkan waker baru supaya tidak ada yang terlewat.
                waker.wake_by_ref();
            }
            state => {
                debug_assert!(
                    state == REGISTERING || state == REGISTERING | WAKING,
                    "AtomicWaker::register called concurrently"
                );
            }
        }
    }

    /// Mengambil waker yang tersimpan, jika ada dan tidak sedang diganti.
    pub fn take(&self) -> Option<Waker> {
        match self.state.fetch_or(WAKING, AcqRel) {
            WAITING => {
                // SAFETY: bit `WAKING` milik kita dan tidak ada `register`
                // yang sedang berjalan.
                let waker = self.waker.with_mut(|slot| unsafe { (*slot).take() });
                self.state.fetch_and(!WAKING, Release);
                waker
            }
            // `register` yang sedang berjalan akan melihat `WAKING` dan
            // membangunkan sendiri; `wake` lain sedang berjalan.
            _ => None,
        }
    }

    /// Membangunkan waker yang tersimpan. Aman dipanggil dari handler
    /// interrupt: tanpa lock dan tanpa alokasi.
    pub fn wake(&self) {
        if let Some(waker) = self.take() {
            waker.wake();
        }
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use std::sync::Arc as StdArc;
    use std::task::Wake;

    use loom::sync::Arc;
    use loom::sync::atomic::AtomicBool;
    use loom::sync::atomic::Ordering::SeqCst;
    use loom::thread;

    use super::*;

    struct Flag(AtomicBool);

    impl Wake for Flag {
        fn wake(self: StdArc<Self>) {
            self.0.store(true, SeqCst);
        }
    }

    /// Pola pemakaian standar: pihak yang menunggu mendaftar lalu memeriksa
    /// kondisi; pihak lain mengubah kondisi lalu memanggil `wake`. Waker
    /// harus dibangunkan atau kondisi terlihat, tidak boleh keduanya terlewat.
    #[test]
    fn wake_is_never_lost() {
        loom::model(|| {
            let atomic = Arc::new(AtomicWaker::new());
            let ready = Arc::new(AtomicBool::new(false));
            let flag = StdArc::new(Flag(AtomicBool::new(false)));
            let waker = Waker::from(flag.clone());

            let notifier = {
                let (atomic, ready) = (atomic.clone(), ready.clone());
                thread::spawn(move || {
                    ready.store(true, SeqCst);
                    atomic.wake();
                })
            };

            atomic.register(&waker);
            let saw_ready = ready.load(SeqCst);
            notifier.join().unwrap();
            assert!(
                saw_ready || flag.0.load(SeqCst),
                "neither the condition nor the wake was observed"
            );
        });
    }
}

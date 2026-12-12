//! [`WaitQueue`] dan [`Event`].

use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};

use super::semaphore::record_wait;
use super::waitlist::{WaitKey, WaitList};
use crate::shim::spin::SpinMutex;

/// Antrean task yang menunggu sebuah kondisi, seperti `wait_queue_head_t`
/// di Linux.
///
/// Pihak yang mengubah keadaan memanggil [`notify_one`](Self::notify_one)
/// atau [`notify_all`](Self::notify_all) *setelah* perubahan itu.
/// [`wait_until`](Self::wait_until) memeriksa kondisi sebelum dan sesudah
/// mendaftar, jadi pemberitahuan tidak pernah terlewat.
pub struct WaitQueue {
    waiters: SpinMutex<WaitList<()>>,
}

impl Default for WaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitQueue {
    pub const fn new() -> Self {
        Self {
            waiters: SpinMutex::new(WaitList::new()),
        }
    }

    /// Membangunkan penunggu terlama. `false` jika tidak ada yang menunggu.
    pub fn notify_one(&self) -> bool {
        self.waiters.lock().notify_front()
    }

    /// Membangunkan semua penunggu. Mengembalikan jumlahnya.
    pub fn notify_all(&self) -> usize {
        let mut waiters = self.waiters.lock();
        let mut count = 0;
        while waiters.notify_front() {
            count += 1;
        }
        count
    }

    /// Menunggu sampai `condition` bernilai `true`. Kondisi dipanggil setiap
    /// kali task dibangunkan; bangun tanpa kondisi terpenuhi tidak masalah.
    #[track_caller]
    pub fn wait_until<C: FnMut() -> bool>(&self, condition: C) -> WaitUntil<'_, C> {
        WaitUntil {
            queue: self,
            condition,
            key: None,
            location: Location::caller(),
        }
    }
}

/// Future dari [`WaitQueue::wait_until`].
#[must_use = "futures do nothing unless awaited"]
pub struct WaitUntil<'a, C> {
    queue: &'a WaitQueue,
    condition: C,
    key: Option<WaitKey>,
    location: &'static Location<'static>,
}

// `condition` tidak pernah dipin; ia hanya dipanggil lewat `&mut`.
impl<C> Unpin for WaitUntil<'_, C> {}

impl<C> WaitUntil<'_, C> {
    /// Keluar dari antrean. Jika kita sudah dibangunkan `notify_one` tetapi
    /// pergi tanpa memakainya, pemberitahuan diteruskan ke penunggu berikutnya.
    fn leave(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let mut waiters = self.queue.waiters.lock();
        if waiters.remove(key).is_some_and(|w| w.notified) {
            waiters.notify_front();
        }
    }
}

impl<C: FnMut() -> bool> Future for WaitUntil<'_, C> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        if (this.condition)() {
            this.leave();
            return Poll::Ready(());
        }
        {
            let mut waiters = this.queue.waiters.lock();
            match this
                .key
                .and_then(|key| waiters.get(key).map(|w| (key, w.notified)))
            {
                Some((key, false)) => waiters.update_waker(key, cx.waker()),
                Some((key, true)) => {
                    // Sudah dibangunkan tetapi kondisi belum terpenuhi: antre
                    // lagi di belakang.
                    waiters.remove(key);
                    this.key = Some(waiters.push_back(cx.waker(), ()));
                }
                None => this.key = Some(waiters.push_back(cx.waker(), ())),
            }
        }
        // Periksa lagi setelah terdaftar: perubahan yang terjadi sebelum
        // pendaftaran tidak akan memberi tahu kita.
        if (this.condition)() {
            this.leave();
            return Poll::Ready(());
        }
        record_wait(cx, this.location);
        Poll::Pending
    }
}

impl<C> Drop for WaitUntil<'_, C> {
    fn drop(&mut self) {
        self.leave();
    }
}

/// Event manual-reset: setelah [`set`](Self::set), semua penunggu (sekarang
/// dan berikutnya) lanjut sampai [`reset`](Self::reset).
pub struct Event {
    set: AtomicBool,
    queue: WaitQueue,
}

impl Default for Event {
    fn default() -> Self {
        Self::new()
    }
}

impl Event {
    pub const fn new() -> Self {
        Self {
            set: AtomicBool::new(false),
            queue: WaitQueue::new(),
        }
    }

    pub fn set(&self) {
        self.set.store(true, Ordering::Release);
        self.queue.notify_all();
    }

    pub fn reset(&self) {
        self.set.store(false, Ordering::Release);
    }

    pub fn is_set(&self) -> bool {
        self.set.load(Ordering::Acquire)
    }

    /// Menunggu event menyala.
    #[track_caller]
    pub fn wait(&self) -> WaitUntil<'_, impl FnMut() -> bool + '_> {
        self.queue.wait_until(move || self.is_set())
    }
}

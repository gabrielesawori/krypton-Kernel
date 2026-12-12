//! Semaphore async yang adil.

use core::fmt;
use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::task::{Context, Poll};

use super::waitlist::{WaitKey, WaitList};
use crate::shim::spin::SpinMutex;
use crate::task::header_of;

/// Jumlah izin terbesar yang bisa dimiliki semaphore.
pub const MAX_PERMITS: usize = usize::MAX >> 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Waiting,
    Granted,
    Closed,
}

struct Request {
    needed: usize,
    outcome: Outcome,
}

struct Inner {
    permits: usize,
    closed: bool,
    waiters: WaitList<Request>,
}

impl Inner {
    /// Memberi izin kepada penunggu terdepan selama izinnya cukup. Berhenti di
    /// penunggu pertama yang belum bisa dilayani, supaya urutan FIFO terjaga.
    fn grant(&mut self) {
        while let Some(front) = self.waiters.front_mut() {
            if front.needed > self.permits {
                break;
            }
            self.permits -= front.needed;
            front.outcome = Outcome::Granted;
            self.waiters.notify_front();
        }
    }

    fn release(&mut self, permits: usize) {
        self.permits = self
            .permits
            .checked_add(permits)
            .filter(|&p| p <= MAX_PERMITS)
            .expect("semaphore permits overflow");
        self.grant();
    }
}

/// Semaphore async dengan antrean FIFO: permintaan dilayani sesuai urutan
/// datang, dan permintaan baru tidak boleh menyalip antrean. Karena itu
/// penunggu yang meminta banyak izin (misalnya penulis `RwLock`) tidak bisa
/// kelaparan.
///
/// Semaphore bisa ditutup: semua penunggu dan permintaan berikutnya gagal.
pub struct Semaphore {
    inner: SpinMutex<Inner>,
}

/// Semaphore sudah ditutup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcquireError;

impl fmt::Display for AcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("semaphore closed")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryAcquireError {
    Closed,
    /// Izin tidak cukup, atau ada penunggu lain yang lebih dulu antre.
    NoPermits,
}

impl Semaphore {
    pub const fn new(permits: usize) -> Self {
        assert!(permits <= MAX_PERMITS, "too many permits");
        Self {
            inner: SpinMutex::new(Inner {
                permits,
                closed: false,
                waiters: WaitList::new(),
            }),
        }
    }

    pub fn available_permits(&self) -> usize {
        self.inner.lock().permits
    }

    /// Menunggu satu izin.
    #[track_caller]
    pub fn acquire(&self) -> Acquire<'_> {
        self.acquire_at(1, Location::caller())
    }

    /// Menunggu `permits` izin sekaligus.
    #[track_caller]
    pub fn acquire_many(&self, permits: usize) -> Acquire<'_> {
        self.acquire_at(permits, Location::caller())
    }

    pub(crate) fn acquire_at(
        &self,
        needed: usize,
        location: &'static Location<'static>,
    ) -> Acquire<'_> {
        assert!(needed <= MAX_PERMITS, "too many permits requested");
        Acquire {
            semaphore: self,
            needed,
            key: None,
            location,
        }
    }

    pub fn try_acquire(&self) -> Result<SemaphorePermit<'_>, TryAcquireError> {
        self.try_acquire_many(1)
    }

    pub fn try_acquire_many(&self, permits: usize) -> Result<SemaphorePermit<'_>, TryAcquireError> {
        let mut inner = self.inner.lock();
        if inner.closed {
            return Err(TryAcquireError::Closed);
        }
        if !inner.waiters.is_empty() || inner.permits < permits {
            return Err(TryAcquireError::NoPermits);
        }
        inner.permits -= permits;
        Ok(SemaphorePermit {
            semaphore: self,
            permits,
        })
    }

    /// Menambah izin, lalu melayani penunggu yang kini bisa dilayani.
    pub fn add_permits(&self, permits: usize) {
        self.inner.lock().release(permits);
    }

    /// Menutup semaphore. Semua penunggu bangun dengan [`AcquireError`].
    pub fn close(&self) {
        let mut inner = self.inner.lock();
        inner.closed = true;
        while let Some(front) = inner.waiters.front_mut() {
            front.outcome = Outcome::Closed;
            inner.waiters.notify_front();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner.lock().closed
    }
}

/// Izin dari [`Semaphore`]. Izin dikembalikan saat di-drop.
#[must_use = "dropping a permit releases it immediately"]
pub struct SemaphorePermit<'a> {
    semaphore: &'a Semaphore,
    permits: usize,
}

impl SemaphorePermit<'_> {
    /// Melupakan izin tanpa mengembalikannya ke semaphore.
    pub fn forget(self) {
        core::mem::forget(self);
    }

    pub fn permits(&self) -> usize {
        self.permits
    }
}

impl Drop for SemaphorePermit<'_> {
    fn drop(&mut self) {
        self.semaphore.add_permits(self.permits);
    }
}

/// Future dari [`Semaphore::acquire`].
#[must_use = "futures do nothing unless awaited"]
pub struct Acquire<'a> {
    semaphore: &'a Semaphore,
    needed: usize,
    key: Option<WaitKey>,
    location: &'static Location<'static>,
}

impl<'a> Future for Acquire<'a> {
    type Output = Result<SemaphorePermit<'a>, AcquireError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let mut inner = this.semaphore.inner.lock();
        let result = if let Some(key) = this.key {
            let outcome = inner
                .waiters
                .get(key)
                .expect("waiter stays in the list while its future lives")
                .data
                .outcome;
            match outcome {
                Outcome::Waiting => {
                    inner.waiters.update_waker(key, cx.waker());
                    None
                }
                Outcome::Granted | Outcome::Closed => {
                    inner.waiters.remove(key);
                    this.key = None;
                    Some(if outcome == Outcome::Granted {
                        Ok(())
                    } else {
                        Err(AcquireError)
                    })
                }
            }
        } else if inner.closed {
            Some(Err(AcquireError))
        } else if inner.waiters.is_empty() && inner.permits >= this.needed {
            inner.permits -= this.needed;
            Some(Ok(()))
        } else {
            let request = Request {
                needed: this.needed,
                outcome: Outcome::Waiting,
            };
            this.key = Some(inner.waiters.push_back(cx.waker(), request));
            None
        };
        drop(inner);

        match result {
            Some(result) => Poll::Ready(result.map(|()| SemaphorePermit {
                semaphore: this.semaphore,
                permits: this.needed,
            })),
            None => {
                record_wait(cx, this.location);
                Poll::Pending
            }
        }
    }
}

impl Drop for Acquire<'_> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        let mut inner = self.semaphore.inner.lock();
        let Some(waiter) = inner.waiters.remove(key) else {
            return;
        };
        match waiter.data.outcome {
            // Izin sudah diberikan tetapi tidak pernah diambil: teruskan.
            Outcome::Granted => inner.release(self.needed),
            // Penunggu di depan pergi; penunggu di belakangnya mungkin kini
            // bisa dilayani.
            Outcome::Waiting => inner.grant(),
            Outcome::Closed => {}
        }
    }
}

pub(crate) fn record_wait(cx: &Context<'_>, location: &'static Location<'static>) {
    if let Some(header) = header_of(cx.waker()) {
        header.record_wait(location);
    }
}

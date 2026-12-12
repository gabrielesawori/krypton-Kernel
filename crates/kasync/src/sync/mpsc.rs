//! Channel banyak-pengirim, satu-penerima (MPSC) berkapasitas.
//!
//! Kapasitas dijaga [`Semaphore`]: setiap pesan di antrean memegang satu
//! izin, jadi pengirim menunggu saat channel penuh. Penerima yang di-drop
//! menutup semaphore, sehingga pengirim yang sedang menunggu bangun dengan
//! error alih-alih menunggu selamanya.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::fmt;
use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::task::{Context, Poll};

use super::semaphore::{Acquire, MAX_PERMITS, Semaphore, record_wait};
use crate::AtomicWaker;
use crate::shim::spin::SpinMutex;

struct Shared<T> {
    queue: SpinMutex<VecDeque<T>>,
    /// Slot kosong di antrean.
    slots: Semaphore,
    receiver: AtomicWaker,
    senders: AtomicUsize,
}

impl<T> Shared<T> {
    fn push(&self, value: T) {
        self.queue.lock().push_back(value);
        self.receiver.wake();
    }
}

/// Membuat channel yang menampung paling banyak `capacity` pesan.
pub fn channel<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    assert!(
        capacity > 0 && capacity <= MAX_PERMITS,
        "channel capacity must be between 1 and MAX_PERMITS"
    );
    let shared = Arc::new(Shared {
        // Seluruh kapasitas dialokasikan sekarang, jadi mengirim tidak pernah
        // mengalokasi.
        queue: SpinMutex::new(VecDeque::with_capacity(capacity)),
        slots: Semaphore::new(capacity),
        receiver: AtomicWaker::new(),
        senders: AtomicUsize::new(1),
    });
    (
        Sender {
            shared: shared.clone(),
        },
        Receiver { shared },
    )
}

/// Penerima sudah di-drop; pesan dikembalikan.
pub struct SendError<T>(pub T);

impl<T> fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SendError(..)")
    }
}

pub enum TrySendError<T> {
    /// Channel penuh.
    Full(T),
    /// Penerima sudah di-drop.
    Closed(T),
}

impl<T> fmt::Debug for TrySendError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Full(_) => "Full(..)",
            Self::Closed(_) => "Closed(..)",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    /// Semua pengirim sudah di-drop dan antrean kosong.
    Disconnected,
}

pub struct Sender<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Sender<T> {
    /// Mengirim `value`, menunggu jika channel penuh.
    #[track_caller]
    pub fn send(&self, value: T) -> Sending<'_, T> {
        Sending {
            shared: &self.shared,
            value: Some(value),
            acquire: self.shared.slots.acquire_at(1, Location::caller()),
        }
    }

    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        match self.shared.slots.try_acquire() {
            Ok(permit) => {
                permit.forget();
                self.shared.push(value);
                Ok(())
            }
            Err(super::TryAcquireError::NoPermits) => Err(TrySendError::Full(value)),
            Err(super::TryAcquireError::Closed) => Err(TrySendError::Closed(value)),
        }
    }

    /// Penerima sudah di-drop.
    pub fn is_closed(&self) -> bool {
        self.shared.slots.is_closed()
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.shared.senders.fetch_add(1, Ordering::Relaxed);
        Self {
            shared: self.shared.clone(),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        if self.shared.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Pengirim terakhir: penerima harus tahu bahwa tidak akan ada
            // pesan lagi.
            self.shared.receiver.wake();
        }
    }
}

/// Future dari [`Sender::send`].
#[must_use = "futures do nothing unless awaited"]
pub struct Sending<'a, T> {
    shared: &'a Shared<T>,
    value: Option<T>,
    acquire: Acquire<'a>,
}

// `value` tidak pernah dipin; ia hanya dipindahkan ke antrean.
impl<T> Unpin for Sending<'_, T> {}

impl<T> Future for Sending<'_, T> {
    type Output = Result<(), SendError<T>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let result = core::task::ready!(Pin::new(&mut this.acquire).poll(cx));
        let value = this.value.take().expect("Sending polled after completion");
        Poll::Ready(match result {
            // Izin bisa saja diberikan tepat sebelum penerima di-drop; pesan
            // seperti itu tidak akan pernah dibaca, jadi kembalikan.
            Ok(_) if this.shared.slots.is_closed() => Err(SendError(value)),
            Ok(permit) => {
                // Izin kini dipegang pesan di antrean; penerima yang
                // mengembalikannya.
                permit.forget();
                this.shared.push(value);
                Ok(())
            }
            Err(_) => Err(SendError(value)),
        })
    }
}

pub struct Receiver<T> {
    shared: Arc<Shared<T>>,
}

impl<T> Receiver<T> {
    /// Menunggu pesan berikutnya. `None` jika semua pengirim sudah di-drop
    /// dan antrean kosong.
    #[track_caller]
    pub fn recv(&mut self) -> Recv<'_, T> {
        Recv {
            receiver: self,
            location: Location::caller(),
        }
    }

    pub fn try_recv(&mut self) -> Result<T, TryRecvError> {
        if let Some(value) = self.pop() {
            return Ok(value);
        }
        if self.shared.senders.load(Ordering::Acquire) == 0 {
            // Pengirim terakhir mungkin mengirim tepat sebelum pergi.
            return self.pop().ok_or(TryRecvError::Disconnected);
        }
        Err(TryRecvError::Empty)
    }

    fn pop(&mut self) -> Option<T> {
        let value = self.shared.queue.lock().pop_front()?;
        self.shared.slots.add_permits(1);
        Some(value)
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        self.shared.slots.close();
    }
}

/// Future dari [`Receiver::recv`].
#[must_use = "futures do nothing unless awaited"]
pub struct Recv<'a, T> {
    receiver: &'a mut Receiver<T>,
    location: &'static Location<'static>,
}

impl<T> Future for Recv<'_, T> {
    type Output = Option<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let this = &mut *self;
        match this.receiver.try_recv() {
            Ok(value) => return Poll::Ready(Some(value)),
            Err(TryRecvError::Disconnected) => return Poll::Ready(None),
            Err(TryRecvError::Empty) => {}
        }
        this.receiver.shared.receiver.register(cx.waker());
        // Periksa lagi: pesan bisa masuk di antara pemeriksaan pertama dan
        // pendaftaran waker.
        match this.receiver.try_recv() {
            Ok(value) => Poll::Ready(Some(value)),
            Err(TryRecvError::Disconnected) => Poll::Ready(None),
            Err(TryRecvError::Empty) => {
                record_wait(cx, this.location);
                Poll::Pending
            }
        }
    }
}

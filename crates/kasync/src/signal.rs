//! [`IrqSignal`]: jalur dari handler interrupt ke task.

use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, Ordering};
use core::task::{Context, Poll};

use crate::AtomicWaker;
use crate::task::header_of;

/// Sinyal dari handler interrupt (top-half) ke satu task (bottom-half).
///
/// `raise` aman dipanggil dari interrupt: hanya operasi atomik, tanpa lock
/// dan tanpa alokasi. Beberapa `raise` sebelum task sempat berjalan
/// digabung menjadi satu, seperti interrupt yang tertunda.
///
/// Hanya satu task yang boleh menunggu sinyal pada satu waktu.
pub struct IrqSignal {
    raised: AtomicBool,
    waker: AtomicWaker,
}

impl Default for IrqSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl IrqSignal {
    pub const fn new() -> Self {
        Self {
            raised: AtomicBool::new(false),
            waker: AtomicWaker::new(),
        }
    }

    /// Menyalakan sinyal dan membangunkan task yang menunggu.
    pub fn raise(&self) {
        self.raised.store(true, Ordering::Release);
        self.waker.wake();
    }

    /// Menunggu sinyal menyala, lalu mematikannya kembali.
    #[track_caller]
    pub fn wait(&self) -> Wait<'_> {
        Wait {
            signal: self,
            location: Location::caller(),
        }
    }

    fn try_take(&self) -> bool {
        self.raised.swap(false, Ordering::Acquire)
    }
}

/// Future dari [`IrqSignal::wait`].
#[must_use = "futures do nothing unless awaited"]
pub struct Wait<'a> {
    signal: &'a IrqSignal,
    location: &'static Location<'static>,
}

impl Future for Wait<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.signal.try_take() {
            return Poll::Ready(());
        }
        self.signal.waker.register(cx.waker());
        // Periksa lagi: sinyal bisa menyala di antara pemeriksaan pertama dan
        // pendaftaran waker.
        if self.signal.try_take() {
            return Poll::Ready(());
        }
        if let Some(header) = header_of(cx.waker()) {
            header.record_wait(self.location);
        }
        Poll::Pending
    }
}

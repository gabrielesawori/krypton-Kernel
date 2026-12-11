//! Menunggu waktu: [`sleep`], [`sleep_until`], dan [`timeout`].
//!
//! Waktu dihitung dalam milidetik menurut jam kernel ([`crate::Config`]).
//! Timer disimpan di timer wheel milik executor yang menjalankan task, jadi
//! future di modul ini hanya bisa dipakai di dalam task kasync.

use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;

use crate::executor::Executor;
use crate::task::header_of;
use crate::wheel::TimerKey;

/// Future dari [`sleep`] dan [`sleep_until`].
#[must_use = "futures do nothing unless awaited"]
pub struct Sleep {
    /// Lama tidur, dipakai untuk menghitung tenggat saat pertama di-poll.
    duration_ms: u64,
    deadline: Option<u64>,
    timer: Option<(TimerKey, &'static Executor)>,
    location: &'static Location<'static>,
    /// Mencatat lokasi tunggu di task dump. `timeout` mematikannya supaya
    /// yang tercatat tetap lokasi future di dalamnya.
    record: bool,
}

/// Menunggu paling sedikit `duration`.
///
/// Waktu tidur dihitung sejak future pertama kali di-poll, dibulatkan ke atas
/// ke milidetik, ditambah satu detak supaya tidak pernah lebih pendek dari
/// `duration`.
#[track_caller]
pub fn sleep(duration: Duration) -> Sleep {
    let millis = duration.as_nanos().div_ceil(1_000_000);
    Sleep {
        duration_ms: u64::try_from(millis).unwrap_or(u64::MAX - 1),
        // Tidur nol selesai seketika.
        deadline: (millis == 0).then_some(0),
        timer: None,
        location: Location::caller(),
        record: true,
    }
}

/// Menunggu sampai jam kernel mencapai `deadline_ms`.
#[track_caller]
pub fn sleep_until(deadline_ms: u64) -> Sleep {
    Sleep {
        duration_ms: 0,
        deadline: Some(deadline_ms),
        timer: None,
        location: Location::caller(),
        record: true,
    }
}

impl Sleep {
    fn cancel(&mut self) {
        if let Some((key, executor)) = self.timer.take() {
            executor.timers.lock().remove(key);
        }
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = &mut *self;
        let header =
            header_of(cx.waker()).expect("kasync::sleep must be awaited inside a kasync task");
        let executor = header.executor;
        let now = executor.now_ms();
        let deadline = *this
            .deadline
            .get_or_insert_with(|| now.saturating_add(this.duration_ms).saturating_add(1));
        if now >= deadline {
            this.cancel();
            return Poll::Ready(());
        }

        let mut timers = executor.timers.lock();
        let registered = this
            .timer
            .is_some_and(|(key, _)| timers.update_waker(key, cx.waker()));
        if !registered {
            // Belum terdaftar, atau timer sudah ditembakkan lebih awal karena
            // tenggatnya melebihi jangkauan wheel.
            match timers.insert(deadline, cx.waker().clone()) {
                Ok(key) => this.timer = Some((key, executor)),
                Err(waker) => {
                    drop(timers);
                    waker.wake();
                }
            }
        }
        if this.record {
            header.record_wait(this.location);
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Batas waktu [`timeout`] terlewati.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Elapsed;

/// Future dari [`timeout`].
#[must_use = "futures do nothing unless awaited"]
pub struct Timeout<F> {
    future: F,
    sleep: Sleep,
}

/// Menjalankan `future` paling lama `duration`. Jika waktunya habis, `future`
/// di-drop (dibatalkan) dan hasilnya `Err(Elapsed)`.
#[track_caller]
pub fn timeout<F: Future>(duration: Duration, future: F) -> Timeout<F> {
    let mut sleep = sleep(duration);
    sleep.record = false;
    Timeout { future, sleep }
}

impl<F: Future> Future for Timeout<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: `future` tidak pernah dipindahkan dari `self` (pin
        // struktural); `sleep` bersifat `Unpin`.
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: lihat di atas.
        if let Poll::Ready(output) = unsafe { Pin::new_unchecked(&mut this.future) }.poll(cx) {
            return Poll::Ready(Ok(output));
        }
        Pin::new(&mut this.sleep).poll(cx).map(|()| Err(Elapsed))
    }
}

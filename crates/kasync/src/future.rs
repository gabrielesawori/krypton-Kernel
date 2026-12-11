//! Kombinator dan primitif kecil: [`yield_now`], [`budget`], [`join`], dan
//! [`select`].

use core::future::Future;
use core::panic::Location;
use core::pin::Pin;
use core::task::{Context, Poll};

use crate::task::header_of;

/// Future dari [`yield_now`].
#[must_use = "futures do nothing unless awaited"]
pub struct YieldNow {
    yielded: bool,
    location: &'static Location<'static>,
}

/// Memberi kesempatan task lain berjalan, lalu lanjut.
#[track_caller]
pub fn yield_now() -> YieldNow {
    YieldNow {
        yielded: false,
        location: Location::caller(),
    }
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            return Poll::Ready(());
        }
        self.yielded = true;
        if let Some(header) = header_of(cx.waker()) {
            header.record_wait(self.location);
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Future dari [`budget`].
#[must_use = "futures do nothing unless awaited"]
pub struct Budget {
    location: &'static Location<'static>,
}

/// Titik budget kooperatif (ROADMAP §4.3): setiap poll task mendapat
/// [`crate::BUDGET`] unit. Jika habis, task mengalah dan dilanjutkan pada
/// giliran berikutnya. Loop yang bisa berjalan lama wajib memanggil ini.
#[track_caller]
pub fn budget() -> Budget {
    Budget {
        location: Location::caller(),
    }
}

impl Future for Budget {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let Some(header) = header_of(cx.waker()) else {
            return Poll::Ready(());
        };
        if header.executor.consume_budget() {
            return Poll::Ready(());
        }
        header.record_wait(self.location);
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Future yang mungkin sudah selesai, dengan output disimpan.
enum MaybeDone<F: Future> {
    Pending(F),
    Done(F::Output),
    Taken,
}

impl<F: Future> MaybeDone<F> {
    /// `true` jika future sudah selesai.
    fn poll_done(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> bool {
        // SAFETY: future di varian `Pending` tidak pernah dipindahkan; varian
        // hanya diganti lewat `Pin::set`, yang men-drop nilai lama di tempat.
        let output = match unsafe { self.as_mut().get_unchecked_mut() } {
            // SAFETY: lihat di atas.
            MaybeDone::Pending(future) => match unsafe { Pin::new_unchecked(future) }.poll(cx) {
                Poll::Ready(output) => output,
                Poll::Pending => return false,
            },
            MaybeDone::Done(_) => return true,
            MaybeDone::Taken => panic!("join polled after completion"),
        };
        self.set(MaybeDone::Done(output));
        true
    }

    fn take(self: Pin<&mut Self>) -> F::Output {
        // SAFETY: hanya varian `Done` yang dipindahkan, dan output tidak
        // dipin; future (varian `Pending`) tidak pernah tersentuh di sini.
        let this = unsafe { self.get_unchecked_mut() };
        match core::mem::replace(this, MaybeDone::Taken) {
            MaybeDone::Done(output) => output,
            _ => unreachable!("take before done"),
        }
    }
}

/// Future dari [`join`].
#[must_use = "futures do nothing unless awaited"]
pub struct Join<A: Future, B: Future> {
    a: MaybeDone<A>,
    b: MaybeDone<B>,
}

/// Menjalankan dua future bersamaan dan menunggu keduanya selesai.
pub fn join<A: Future, B: Future>(a: A, b: B) -> Join<A, B> {
    Join {
        a: MaybeDone::Pending(a),
        b: MaybeDone::Pending(b),
    }
}

impl<A: Future, B: Future> Future for Join<A, B> {
    type Output = (A::Output, B::Output);

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: field tidak pernah dipindahkan (pin struktural).
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: lihat di atas.
        let (mut a, mut b) = unsafe {
            (
                Pin::new_unchecked(&mut this.a),
                Pin::new_unchecked(&mut this.b),
            )
        };
        let a_done = a.as_mut().poll_done(cx);
        let b_done = b.as_mut().poll_done(cx);
        if a_done && b_done {
            Poll::Ready((a.take(), b.take()))
        } else {
            Poll::Pending
        }
    }
}

/// Hasil [`select`]: future mana yang selesai lebih dulu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Either<A, B> {
    Left(A),
    Right(B),
}

/// Future dari [`select`].
#[must_use = "futures do nothing unless awaited"]
pub struct Select<A, B> {
    a: A,
    b: B,
}

/// Menunggu salah satu dari dua future selesai. Future yang kalah di-drop
/// (dibatalkan) bersama `Select`. Jika keduanya siap pada poll yang sama,
/// `a` yang menang.
pub fn select<A: Future, B: Future>(a: A, b: B) -> Select<A, B> {
    Select { a, b }
}

impl<A: Future, B: Future> Future for Select<A, B> {
    type Output = Either<A::Output, B::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        // SAFETY: field tidak pernah dipindahkan (pin struktural).
        let this = unsafe { self.get_unchecked_mut() };
        // SAFETY: lihat di atas.
        if let Poll::Ready(a) = unsafe { Pin::new_unchecked(&mut this.a) }.poll(cx) {
            return Poll::Ready(Either::Left(a));
        }
        // SAFETY: lihat di atas.
        unsafe { Pin::new_unchecked(&mut this.b) }
            .poll(cx)
            .map(Either::Right)
    }
}

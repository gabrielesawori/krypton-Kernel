//! Mesin state task.
//!
//! Satu word atomik mencatat di mana task berada:
//!
//! | Bit | Arti |
//! |---|---|
//! | `SCHEDULED` | task ada di run queue dan akan di-poll |
//! | `RUNNING` | task sedang di-poll |
//! | `NOTIFIED` | task dibangunkan saat sedang di-poll; harus di-poll lagi |
//! | `COMPLETE` | future sudah selesai |
//! | `JOIN_INTEREST` | `JoinHandle` masih ada dan akan mengambil output |
//!
//! Invariant terpenting: task berada di run queue **paling banyak sekali**,
//! dan wake tidak pernah hilang. Setiap `wake` terjadi sebelum `start_poll`
//! (poll berikutnya melihatnya), selagi `RUNNING` (menyalakan `NOTIFIED`,
//! sehingga `end_poll` menjadwalkan ulang), atau sesudah `end_poll` (task
//! dijadwalkan lagi). Invariant ini diperiksa dengan loom.

use crate::shim::AtomicUsize;
use crate::shim::Ordering::{AcqRel, Acquire};

pub(crate) const SCHEDULED: usize = 1 << 0;
pub(crate) const RUNNING: usize = 1 << 1;
pub(crate) const NOTIFIED: usize = 1 << 2;
pub(crate) const COMPLETE: usize = 1 << 3;
pub(crate) const JOIN_INTEREST: usize = 1 << 4;

pub(crate) struct State(AtomicUsize);

impl State {
    /// Task baru langsung masuk run queue.
    pub(crate) fn new(join_interest: bool) -> Self {
        let join = if join_interest { JOIN_INTEREST } else { 0 };
        Self(AtomicUsize::new(SCHEDULED | join))
    }

    pub(crate) fn load(&self) -> usize {
        self.0.load(Acquire)
    }

    /// Membangunkan task. `true` berarti pemanggil wajib memasukkan task ke
    /// run queue.
    ///
    /// Selalu berakhir dengan compare-exchange yang berhasil, juga saat state
    /// tidak perlu berubah. Pembacaan biasa bisa melihat `SCHEDULED` yang
    /// sudah basi (executor sudah mengambil task dan sedang mem-poll-nya),
    /// sehingga wake hilang. Operasi read-modify-write selalu membaca nilai
    /// terbaru, dan menyinkronkan data yang ditulis sebelum wake dengan poll
    /// berikutnya. Bug ini ditemukan loom.
    pub(crate) fn wake(&self) -> bool {
        let mut current = self.0.load(Acquire);
        loop {
            let next = if current & (COMPLETE | SCHEDULED | NOTIFIED) != 0 {
                current
            } else if current & RUNNING != 0 {
                current | NOTIFIED
            } else {
                current | SCHEDULED
            };
            match self.0.compare_exchange_weak(current, next, AcqRel, Acquire) {
                Ok(_) => return next & SCHEDULED != 0 && current & SCHEDULED == 0,
                Err(actual) => current = actual,
            }
        }
    }

    /// Task diambil dari run queue untuk di-poll. `false` jika task sudah
    /// selesai dan tidak perlu di-poll.
    pub(crate) fn start_poll(&self) -> bool {
        self.0
            .fetch_update(AcqRel, Acquire, |s| {
                debug_assert!(s & SCHEDULED != 0 && s & RUNNING == 0, "state {s:#b}");
                (s & COMPLETE == 0).then_some((s & !SCHEDULED) | RUNNING)
            })
            .is_ok()
    }

    /// Poll selesai dengan `Pending`. `true` berarti task dibangunkan selama
    /// poll dan sudah dijadwalkan ulang; pemanggil wajib memasukkannya ke run
    /// queue lagi.
    pub(crate) fn end_poll(&self) -> bool {
        let previous = self
            .0
            .fetch_update(AcqRel, Acquire, |s| {
                Some(if s & NOTIFIED != 0 {
                    (s & !(RUNNING | NOTIFIED)) | SCHEDULED
                } else {
                    s & !RUNNING
                })
            })
            .unwrap_or_else(|s| s);
        previous & NOTIFIED != 0
    }

    /// Poll selesai dengan `Ready`. Mengembalikan state sebelumnya.
    pub(crate) fn complete(&self) -> usize {
        self.0
            .fetch_update(AcqRel, Acquire, |s| {
                Some((s & !(RUNNING | NOTIFIED | SCHEDULED)) | COMPLETE)
            })
            .unwrap_or_else(|s| s)
    }

    /// `JoinHandle` dilepas. `true` jika task sudah selesai, sehingga
    /// pemanggil yang harus membuang output.
    pub(crate) fn drop_join_interest(&self) -> bool {
        self.0.fetch_and(!JOIN_INTEREST, AcqRel) & COMPLETE != 0
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn wake_while_idle_schedules_once() {
        let state = State::new(true);
        assert!(state.start_poll());
        assert!(!state.end_poll());
        assert!(state.wake(), "idle task must be scheduled");
        assert!(!state.wake(), "already scheduled");
        assert_eq!(state.load() & (SCHEDULED | RUNNING), SCHEDULED);
    }

    #[test]
    fn wake_while_running_reschedules_after_poll() {
        let state = State::new(false);
        assert!(state.start_poll());
        assert!(!state.wake(), "running task is not queued twice");
        assert!(!state.wake());
        assert!(state.end_poll(), "notified task is rescheduled");
        assert_eq!(state.load(), SCHEDULED);
    }

    #[test]
    fn completed_tasks_ignore_wakes() {
        let state = State::new(true);
        assert!(state.start_poll());
        let previous = state.complete();
        assert_ne!(previous & JOIN_INTEREST, 0);
        assert!(!state.wake());
        assert!(state.drop_join_interest(), "handle sees completion");
        assert_eq!(state.load(), COMPLETE);
    }
}

#[cfg(all(test, loom))]
mod loom_tests {
    use loom::sync::Arc;
    use loom::sync::atomic::AtomicUsize;
    use loom::sync::atomic::Ordering::SeqCst;
    use loom::thread;

    use super::*;

    /// Dua waker berlomba dengan satu putaran poll. Tidak boleh ada wake yang
    /// hilang, dan task tidak boleh masuk run queue dua kali.
    #[test]
    fn concurrent_wakes_are_never_lost() {
        loom::model(|| {
            let state = Arc::new(State::new(false));
            // Setiap waker menaikkan `events` sebelum wake; poll membaca
            // `events` untuk tahu wake mana yang sudah "terlihat".
            let events = Arc::new(AtomicUsize::new(0));
            let queued = Arc::new(AtomicUsize::new(0));

            let wakers: Vec<_> = (0..2)
                .map(|_| {
                    let (state, events, queued) = (state.clone(), events.clone(), queued.clone());
                    thread::spawn(move || {
                        events.fetch_add(1, SeqCst);
                        if state.wake() {
                            queued.fetch_add(1, SeqCst);
                        }
                    })
                })
                .collect();

            assert!(state.start_poll());
            let seen = events.load(SeqCst);
            if state.end_poll() {
                queued.fetch_add(1, SeqCst);
            }
            for waker in wakers {
                waker.join().unwrap();
            }

            let queued = queued.load(SeqCst);
            assert!(queued <= 1, "task queued {queued} times");
            if queued == 0 {
                assert_eq!(seen, 2, "a wake after the poll started was lost");
                assert_eq!(state.load() & SCHEDULED, 0);
            } else {
                assert_eq!(state.load() & SCHEDULED, SCHEDULED);
            }
        });
    }

    /// `JoinHandle` dilepas bersamaan dengan task selesai: tepat satu pihak
    /// yang membuang output.
    #[test]
    fn output_is_dropped_exactly_once() {
        loom::model(|| {
            let state = Arc::new(State::new(true));
            let drops = Arc::new(AtomicUsize::new(0));
            assert!(state.start_poll());

            let handle = {
                let (state, drops) = (state.clone(), drops.clone());
                thread::spawn(move || {
                    if state.drop_join_interest() {
                        drops.fetch_add(1, SeqCst);
                    }
                })
            };
            if state.complete() & JOIN_INTEREST == 0 {
                drops.fetch_add(1, SeqCst);
            }
            handle.join().unwrap();
            assert_eq!(drops.load(SeqCst), 1);
        });
    }
}

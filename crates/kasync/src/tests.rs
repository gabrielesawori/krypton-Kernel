//! Tes runtime secara utuh di host.

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::*;

thread_local! {
    /// Jam palsu. Setiap tes berjalan di thread sendiri, dan executor tes
    /// dijalankan di thread yang sama.
    static NOW: Cell<u64> = const { Cell::new(0) };
}

fn now() -> u64 {
    NOW.with(Cell::get)
}

fn set_now(ms: u64) {
    NOW.with(|now| now.set(ms));
}

fn executor() -> &'static Executor {
    Box::leak(Box::new(Executor::new(Config {
        now_ms: now,
        slow_poll_ms: u64::MAX,
    })))
}

/// Menjalankan executor sampai diam, lalu mengambil hasil `handle`. Panic
/// jika task belum selesai (artinya ada yang macet).
fn finish<T>(executor: &Executor, mut handle: JoinHandle<T>) -> T {
    executor.run_until_idle();
    let mut cx = Context::from_waker(Waker::noop());
    match std::pin::Pin::new(&mut handle).poll_ready(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("task {} did not finish", handle.id()),
    }
}

trait PollReady: std::future::Future {
    fn poll_ready(self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.poll(cx)
    }
}

impl<F: std::future::Future> PollReady for F {}

/// Menghitung berapa kali nilai di-drop.
struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn tasks_run_and_return_their_output() {
    let ex = executor();
    let handle = ex.spawn(async { 40 + 2 });
    assert_eq!(finish(ex, handle), 42);
    assert_eq!(ex.task_count(), 0);
}

#[test]
fn tasks_can_await_other_tasks() {
    let ex = executor();
    let handle = ex.spawn(async move {
        let inner = ex.spawn(async {
            for _ in 0..3 {
                yield_now().await;
            }
            "inner"
        });
        let value = inner.await;
        format!("{value} done")
    });
    assert_eq!(finish(ex, handle), "inner done");
}

#[test]
fn yielding_tasks_take_turns() {
    let ex = executor();
    let log = Arc::new(Mutex::new(Vec::new()));
    for name in ['a', 'b'] {
        let log = log.clone();
        ex.spawn(async move {
            for _ in 0..3 {
                log.lock().unwrap().push(name);
                yield_now().await;
            }
        });
    }
    ex.run_until_idle();
    assert_eq!(*log.lock().unwrap(), ['a', 'b', 'a', 'b', 'a', 'b']);
}

#[test]
fn woken_tasks_are_not_starved_by_yielding_tasks() {
    static SIGNAL: IrqSignal = IrqSignal::new();
    let ex = executor();
    let log = Arc::new(Mutex::new(Vec::new()));
    let yielder = {
        let log = log.clone();
        ex.spawn(async move {
            for i in 0..50 {
                if i == 1 {
                    SIGNAL.raise();
                }
                yield_now().await;
            }
            log.lock().unwrap().push("yielder");
        })
    };
    let waiter = {
        let log = log.clone();
        ex.spawn(async move {
            SIGNAL.wait().await;
            log.lock().unwrap().push("waiter");
        })
    };
    finish(ex, yielder);
    finish(ex, waiter);
    assert_eq!(*log.lock().unwrap(), ["waiter", "yielder"]);
}

#[test]
fn run_until_stops_even_when_tasks_are_always_ready() {
    let ex = executor();
    // Task yang selalu siap: `run_until_idle` tidak akan pernah kembali.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spinner = {
        let stop = stop.clone();
        ex.spawn(async move {
            while !stop.load(Ordering::SeqCst) {
                yield_now().await;
            }
        })
    };
    let target = ex.spawn(async {
        for _ in 0..3 {
            yield_now().await;
        }
    });
    ex.run_until(|| target.is_finished());
    assert!(target.is_finished());
    assert!(!spinner.is_finished());
    stop.store(true, Ordering::SeqCst);
    finish(ex, spinner);
}

#[test]
fn budget_forces_long_loops_to_yield() {
    let ex = executor();
    let log = Arc::new(Mutex::new(Vec::new()));
    let busy = {
        let log = log.clone();
        ex.spawn(async move {
            for _ in 0..(3 * BUDGET) {
                budget().await;
            }
            log.lock().unwrap().push("busy");
        })
    };
    let quick = {
        let log = log.clone();
        ex.spawn(async move { log.lock().unwrap().push("quick") })
    };
    finish(ex, busy);
    finish(ex, quick);
    assert_eq!(*log.lock().unwrap(), ["quick", "busy"]);
}

#[test]
fn awaiting_finished_tasks_consumes_budget() {
    let ex = executor();
    let handles: Vec<_> = (0..1000).map(|i| ex.spawn(async move { i })).collect();
    ex.run_until_idle();

    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let turns = Arc::new(AtomicUsize::new(0));
    let joiner = {
        let done = done.clone();
        ex.spawn(async move {
            let mut sum = 0;
            for handle in handles {
                sum += handle.await;
            }
            done.store(true, Ordering::SeqCst);
            sum
        })
    };
    let ticker = {
        let (done, turns) = (done.clone(), turns.clone());
        ex.spawn(async move {
            while !done.load(Ordering::SeqCst) {
                turns.fetch_add(1, Ordering::SeqCst);
                yield_now().await;
            }
        })
    };
    assert_eq!(finish(ex, joiner), 499_500);
    finish(ex, ticker);
    // Semua handle sudah selesai, jadi tanpa budget penunggu menghabiskan
    // 1000 handle dalam satu poll dan ticker hanya jalan sekali.
    let turns = turns.load(Ordering::SeqCst);
    assert!(
        turns >= 1000 / BUDGET as usize,
        "ticker ran only {turns} times"
    );
}

#[test]
fn wakes_from_another_thread_are_delivered() {
    static SIGNAL: IrqSignal = IrqSignal::new();
    let ex = executor();
    let handle = ex.spawn(async {
        SIGNAL.wait().await;
        "woken"
    });
    ex.run_until_idle();
    assert!(!handle.is_finished());

    std::thread::spawn(|| SIGNAL.raise()).join().unwrap();
    assert!(ex.has_ready_tasks());
    assert_eq!(finish(ex, handle), "woken");
}

#[test]
fn sleep_waits_for_the_clock() {
    let ex = executor();
    set_now(100);
    let handle = ex.spawn(async {
        sleep(Duration::from_millis(10)).await;
        now()
    });
    ex.run_until_idle();
    assert_eq!(ex.next_timer(), Some(111));
    // Dibulatkan ke atas ditambah satu detak: tidak pernah lebih awal.
    set_now(110);
    ex.run_until_idle();
    assert!(!handle.is_finished());
    set_now(111);
    assert_eq!(finish(ex, handle), 111);
    assert_eq!(ex.next_timer(), None);

    let zero = ex.spawn(async { sleep(Duration::ZERO).await });
    finish(ex, zero);
}

#[test]
fn timeout_cancels_the_slow_future_and_its_timer() {
    static NEVER: IrqSignal = IrqSignal::new();
    let ex = executor();
    set_now(0);
    let dropped = Arc::new(AtomicUsize::new(0));
    let handle = {
        let counter = DropCounter(dropped.clone());
        ex.spawn(async move {
            let slow = async move {
                let _counter = counter;
                NEVER.wait().await;
            };
            timeout(Duration::from_millis(5), slow).await
        })
    };
    ex.run_until_idle();
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    set_now(6);
    assert_eq!(finish(ex, handle), Err(Elapsed));
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "inner future dropped");

    let fast = ex.spawn(async { timeout(Duration::from_secs(60), async { 7 }).await });
    assert_eq!(finish(ex, fast), Ok(7));
    assert_eq!(ex.next_timer(), None, "finished timeout removes its timer");
}

#[test]
fn join_and_select_combine_futures() {
    static NEVER: IrqSignal = IrqSignal::new();
    let ex = executor();
    let joined = ex.spawn(async {
        join(
            async {
                yield_now().await;
                1
            },
            async { 2 },
        )
        .await
    });
    assert_eq!(finish(ex, joined), (1, 2));

    let dropped = Arc::new(AtomicUsize::new(0));
    let selected = {
        let counter = DropCounter(dropped.clone());
        ex.spawn(async move {
            let loser = async move {
                let _counter = counter;
                NEVER.wait().await;
            };
            select(loser, async { "winner" }).await
        })
    };
    assert_eq!(finish(ex, selected), Either::Right("winner"));
    assert_eq!(dropped.load(Ordering::SeqCst), 1, "losing future dropped");
}

#[test]
fn outputs_are_dropped_exactly_once() {
    let ex = executor();
    let drops = Arc::new(AtomicUsize::new(0));

    // Detached: executor membuang output.
    let counter = drops.clone();
    drop(ex.spawn(async move { DropCounter(counter) }));
    ex.run_until_idle();
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    // Diambil lewat JoinHandle: pemanggil yang membuang.
    let counter = drops.clone();
    let output = finish(ex, ex.spawn(async move { DropCounter(counter) }));
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    drop(output);
    assert_eq!(drops.load(Ordering::SeqCst), 2);

    // Selesai tetapi tidak pernah diambil: JoinHandle yang membuang.
    let counter = drops.clone();
    let handle = ex.spawn(async move { DropCounter(counter) });
    ex.run_until_idle();
    assert!(handle.is_finished());
    drop(handle);
    assert_eq!(drops.load(Ordering::SeqCst), 3);
}

#[test]
fn task_dump_shows_where_tasks_wait() {
    let ex = executor();
    set_now(0);
    let sleep_line = line!() + 1;
    let handle = ex.spawn(async { sleep(Duration::from_millis(50)).await });
    ex.run_until_idle();

    let mut infos = Vec::new();
    ex.for_each_task(|info| infos.push(*info));
    assert_eq!(infos.len(), 1);
    let info = infos[0];
    assert_eq!(info.id, handle.id());
    assert_eq!(info.state, TaskState::Waiting);
    assert_eq!(info.polls, 1);
    assert_eq!(info.spawned_at.line(), sleep_line);
    let waiting_at = info.waiting_at.expect("sleep records its location");
    assert_eq!(waiting_at.line(), sleep_line);
    assert!(waiting_at.file().ends_with("tests.rs"));

    set_now(100);
    finish(ex, handle);
    assert_eq!(ex.task_count(), 0);
}

#[test]
fn a_hundred_thousand_tasks_sleep_concurrently() {
    let ex = executor();
    set_now(0);
    let done = Arc::new(AtomicUsize::new(0));
    let handles: Vec<_> = (0..100_000u64)
        .map(|i| {
            let done = done.clone();
            ex.spawn(async move {
                sleep(Duration::from_millis(1 + i % 97)).await;
                done.fetch_add(1, Ordering::Relaxed);
            })
        })
        .collect();
    ex.run_until_idle();
    assert_eq!(ex.task_count(), 100_000);
    assert_eq!(done.load(Ordering::Relaxed), 0);

    for ms in 1..=100 {
        set_now(ms);
        ex.run_until_idle();
    }
    assert_eq!(done.load(Ordering::Relaxed), 100_000);
    assert_eq!(ex.task_count(), 0);
    assert!(handles.iter().all(JoinHandle::is_finished));
}

// --- Primitif sinkronisasi ----------------------------------------------------

mod sync_primitives {
    use std::pin::pin;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::sync::mpsc::{self, TryRecvError, TrySendError};
    use crate::sync::{Event, Mutex, RwLock, Semaphore, TryAcquireError, WaitQueue};

    /// Mem-poll `future` sekali dengan waker kosong.
    fn poll_once<F: std::future::Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        std::pin::Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn mutex_guards_survive_awaits_without_lost_updates() {
        let ex = executor();
        let counter = Arc::new(Mutex::new(0));
        let handles: Vec<_> = (0..50)
            .map(|_| {
                let counter = counter.clone();
                ex.spawn(async move {
                    let mut guard = counter.lock().await;
                    let value = *guard;
                    // Task lain berjalan selama kita menunggu di sini, tetapi
                    // tidak bisa masuk ke bagian kritis.
                    yield_now().await;
                    *guard = value + 1;
                })
            })
            .collect();
        ex.run_until_idle();
        assert!(handles.iter().all(JoinHandle::is_finished));
        assert_eq!(*counter.try_lock().unwrap(), 50);
    }

    #[test]
    fn mutex_waiters_are_served_in_fifo_order() {
        static RELEASE: IrqSignal = IrqSignal::new();
        let ex = executor();
        let mutex = Arc::new(Mutex::new(Vec::new()));
        let holder = {
            let mutex = mutex.clone();
            ex.spawn(async move {
                let _guard = mutex.lock().await;
                RELEASE.wait().await;
            })
        };
        ex.run_until_idle();
        for name in ["first", "second", "third"] {
            let mutex = mutex.clone();
            ex.spawn(async move { mutex.lock().await.push(name) });
            ex.run_until_idle();
        }
        assert!(mutex.try_lock().is_none(), "queued waiters block try_lock");
        RELEASE.raise();
        finish(ex, holder);
        assert_eq!(*mutex.try_lock().unwrap(), ["first", "second", "third"]);
    }

    #[test]
    fn cancelled_waiters_pass_their_turn_on() {
        let semaphore = Semaphore::new(1);
        let held = semaphore.try_acquire().unwrap();
        let mut a = semaphore.acquire();
        let mut b = semaphore.acquire();
        assert!(poll_once(&mut a).is_pending());
        assert!(poll_once(&mut b).is_pending());

        // Izin diberikan kepada `a`, tetapi `a` dibatalkan sebelum sempat
        // mengambilnya: izin harus pindah ke `b`.
        drop(held);
        drop(a);
        let permit = match poll_once(&mut b) {
            Poll::Ready(Ok(permit)) => permit,
            _ => panic!("b did not get the permit"),
        };
        assert_eq!(semaphore.available_permits(), 0);
        drop(permit);
        assert_eq!(semaphore.available_permits(), 1);
    }

    #[test]
    fn timed_out_lock_waiter_leaves_the_queue() {
        static RELEASE: IrqSignal = IrqSignal::new();
        let ex = executor();
        set_now(0);
        let mutex = Arc::new(Mutex::new(()));
        let holder = {
            let mutex = mutex.clone();
            ex.spawn(async move {
                let _guard = mutex.lock().await;
                RELEASE.wait().await;
            })
        };
        ex.run_until_idle();
        let impatient = {
            let mutex = mutex.clone();
            ex.spawn(async move {
                timeout(Duration::from_millis(5), mutex.lock())
                    .await
                    .is_ok()
            })
        };
        let patient = {
            let mutex = mutex.clone();
            ex.spawn(async move { drop(mutex.lock().await) })
        };
        ex.run_until_idle();
        set_now(10);
        assert!(!finish(ex, impatient), "impatient waiter timed out");
        RELEASE.raise();
        finish(ex, holder);
        finish(ex, patient);
    }

    #[test]
    fn large_requests_are_not_starved_by_small_ones() {
        let semaphore = Semaphore::new(3);
        let held = semaphore.try_acquire_many(3).unwrap();
        let mut big = semaphore.acquire_many(3);
        let mut small = semaphore.acquire();
        assert!(poll_once(&mut big).is_pending());
        assert!(poll_once(&mut small).is_pending());
        assert_eq!(
            semaphore.try_acquire().err(),
            Some(TryAcquireError::NoPermits),
            "newcomers cannot overtake the queue"
        );
        drop(held);
        let Poll::Ready(Ok(big_permit)) = poll_once(&mut big) else {
            panic!("big request not served first");
        };
        assert!(poll_once(&mut small).is_pending());
        drop(big_permit);
        assert!(matches!(poll_once(&mut small), Poll::Ready(Ok(_))));
    }

    #[test]
    fn closing_a_semaphore_fails_all_waiters() {
        let semaphore = Semaphore::new(0);
        let mut waiter = semaphore.acquire();
        assert!(poll_once(&mut waiter).is_pending());
        semaphore.close();
        assert!(matches!(poll_once(&mut waiter), Poll::Ready(Err(_))));
        assert!(matches!(
            poll_once(&mut semaphore.acquire()),
            Poll::Ready(Err(_))
        ));
        assert_eq!(semaphore.try_acquire().err(), Some(TryAcquireError::Closed));
    }

    #[test]
    fn rwlock_shares_reads_and_queued_writers_block_new_readers() {
        let lock = RwLock::new(1);
        let r1 = lock.try_read().unwrap();
        let r2 = lock.try_read().unwrap();
        assert_eq!(*r1 + *r2, 2);
        let mut writer = pin!(lock.write());
        assert!(poll_once(&mut writer).is_pending());
        assert!(lock.try_read().is_none(), "reader would starve the writer");
        drop((r1, r2));
        let Poll::Ready(mut guard) = poll_once(&mut writer) else {
            panic!("writer not served");
        };
        *guard = 5;
        drop(guard);
        assert_eq!(*lock.try_read().unwrap(), 5);
    }

    #[test]
    fn wait_queue_wakes_tasks_when_the_condition_holds() {
        let ex = executor();
        let queue = Arc::new(WaitQueue::new());
        let level = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (1..=3)
            .map(|needed| {
                let (queue, level) = (queue.clone(), level.clone());
                ex.spawn(async move {
                    queue
                        .wait_until(|| level.load(Ordering::SeqCst) >= needed)
                        .await;
                    needed
                })
            })
            .collect();
        ex.run_until_idle();
        level.store(2, Ordering::SeqCst);
        assert_eq!(queue.notify_all(), 3);
        ex.run_until_idle();
        let finished: Vec<_> = handles.iter().map(JoinHandle::is_finished).collect();
        assert_eq!(finished, [true, true, false], "third waiter re-queued");
        level.store(3, Ordering::SeqCst);
        assert!(queue.notify_one());
        ex.run_until_idle();
        assert!(handles.iter().all(JoinHandle::is_finished));
        assert!(!queue.notify_one(), "queue is empty again");
    }

    #[test]
    fn event_releases_every_waiter_until_reset() {
        let ex = executor();
        let event = Arc::new(Event::new());
        let handles: Vec<_> = (0..10)
            .map(|_| {
                let event = event.clone();
                ex.spawn(async move { event.wait().await })
            })
            .collect();
        ex.run_until_idle();
        assert!(handles.iter().all(|h| !h.is_finished()));
        event.set();
        ex.run_until_idle();
        assert!(handles.iter().all(JoinHandle::is_finished));

        let late = {
            let event = event.clone();
            ex.spawn(async move { event.wait().await })
        };
        finish(ex, late);
        event.reset();
        assert!(!event.is_set());
    }

    #[test]
    fn channels_deliver_in_order_with_backpressure() {
        let ex = executor();
        let (tx, mut rx) = mpsc::channel(2);
        tx.try_send(0).unwrap();
        tx.try_send(1).unwrap();
        assert!(matches!(tx.try_send(2), Err(TrySendError::Full(2))));

        let producer = ex.spawn(async move {
            for value in 2..100 {
                tx.send(value).await.unwrap();
            }
        });
        let consumer = ex.spawn(async move {
            let mut received = Vec::new();
            while let Some(value) = rx.recv().await {
                received.push(value);
            }
            received
        });
        finish(ex, producer);
        assert_eq!(finish(ex, consumer), (0..100).collect::<Vec<_>>());
    }

    #[test]
    fn dropping_the_receiver_fails_blocked_senders() {
        let ex = executor();
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send("queued").unwrap();
        let blocked = ex.spawn(async move { tx.send("blocked").await.map_err(|e| e.0) });
        ex.run_until_idle();
        assert!(!blocked.is_finished());
        assert_eq!(rx.try_recv(), Ok("queued"));
        drop(rx);
        // Penerima sempat mengosongkan satu slot (izinnya sudah diberikan
        // kepada pengirim) sebelum pergi; pesan tetap dikembalikan.
        assert_eq!(finish(ex, blocked), Err("blocked"));

        let (tx, rx) = mpsc::channel::<u8>(1);
        drop(rx);
        assert!(tx.is_closed());
        assert!(matches!(tx.try_send(1), Err(TrySendError::Closed(1))));
    }

    #[test]
    fn receivers_see_disconnection_after_draining() {
        let (tx, mut rx) = mpsc::channel(4);
        let tx2 = tx.clone();
        tx.try_send(1).unwrap();
        drop(tx);
        assert_eq!(rx.try_recv(), Ok(1));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Empty), "tx2 still alive");
        tx2.try_send(2).unwrap();
        drop(tx2);
        assert_eq!(rx.try_recv(), Ok(2));
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    }

    /// Pengirim dan penerima di executor berbeda, di thread OS berbeda:
    /// wake lintas thread dan backpressure diuji bersamaan.
    #[test]
    fn channel_works_across_executors_on_different_threads() {
        const PRODUCERS: u64 = 4;
        const MESSAGES: u64 = 5_000;
        let (tx, mut rx) = mpsc::channel(8);
        let done = Arc::new(AtomicBool::new(false));

        let producer_thread = {
            let done = done.clone();
            std::thread::spawn(move || {
                let ex = executor();
                let handles: Vec<_> = (0..PRODUCERS)
                    .map(|p| {
                        let tx = tx.clone();
                        ex.spawn(async move {
                            for i in 0..MESSAGES {
                                tx.send(p * MESSAGES + i).await.unwrap();
                            }
                        })
                    })
                    .collect();
                drop(tx);
                while !handles.iter().all(JoinHandle::is_finished) {
                    ex.run_until_idle();
                    std::thread::yield_now();
                }
                done.store(true, Ordering::SeqCst);
            })
        };

        let ex = executor();
        let consumer = ex.spawn(async move {
            let (mut count, mut sum) = (0u64, 0u64);
            while let Some(value) = rx.recv().await {
                count += 1;
                sum += value;
            }
            (count, sum)
        });
        while !consumer.is_finished() {
            ex.run_until_idle();
            std::thread::yield_now();
        }
        producer_thread.join().unwrap();
        assert!(done.load(Ordering::SeqCst));
        let total = PRODUCERS * MESSAGES;
        assert_eq!(finish(ex, consumer), (total, total * (total - 1) / 2));
    }
}

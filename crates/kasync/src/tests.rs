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

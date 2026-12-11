//! Executor kasync milik kernel.
//!
//! Semua pekerjaan yang bisa menunggu berjalan sebagai task di [`EXECUTOR`].
//! Setelah boot, kernel masuk [`run`]: menjalankan task sampai semuanya
//! menunggu, lalu menidurkan CPU (`hlt`) sampai interrupt berikutnya
//! membangunkan sesuatu. Timer berdetak 1000 Hz, jadi timer kasync
//! diperiksa paling lambat setiap milidetik.

use core::future::Future;

use arch::cpu;
use kasync::{Config, Executor, JoinHandle, TaskState};

/// Poll yang lebih lama dari ini dilaporkan.
const SLOW_POLL_MS: u64 = 20;

pub static EXECUTOR: Executor = Executor::new(Config {
    now_ms: crate::time::ticks,
    slow_poll_ms: SLOW_POLL_MS,
});

/// Menjalankan `future` sebagai task kernel.
#[track_caller]
pub fn spawn<F>(future: F) -> JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    EXECUTOR.spawn(future)
}

/// Menjalankan task selamanya. Kernel tidak punya pekerjaan lain. Build
/// ktest tidak memakainya: runner tes mematikan QEMU setelah selesai.
#[cfg(not(feature = "ktest"))]
pub fn run() -> ! {
    loop {
        EXECUTOR.run_until_idle();
        idle();
    }
}

/// Menidurkan CPU sampai interrupt berikutnya, kecuali ada task yang baru
/// dibangunkan. Pemeriksaan dilakukan dengan interrupt mati, dan `sti; hlt`
/// tidak punya celah, jadi wake dari interrupt tidak pernah terlewat.
fn idle() {
    cpu::disable_interrupts();
    if EXECUTOR.has_ready_tasks() {
        cpu::enable_interrupts();
    } else {
        cpu::enable_interrupts_and_halt();
    }
}

/// Menjalankan executor sampai `future` selesai, lalu mengembalikan
/// hasilnya. Untuk kode sinkron (boot, tes) yang butuh hasil async.
///
/// Panic jika dipanggil dari dalam task.
#[cfg(feature = "ktest")]
#[track_caller]
pub fn block_on<F>(future: F) -> F::Output
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    use core::task::{Context, Poll, Waker};

    let handle = spawn(future);
    loop {
        EXECUTOR.run_until_idle();
        if handle.is_finished() {
            break;
        }
        idle();
    }
    let mut handle = core::pin::pin!(handle);
    match handle
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => unreachable!("finished task returned Pending"),
    }
}

/// Mencetak semua task yang belum selesai ke log: alat debug untuk melihat
/// task yang macet dan di mana ia menunggu.
#[cfg_attr(
    not(feature = "ktest"),
    expect(dead_code, reason = "first user is the debug console")
)]
pub fn dump() {
    log::info!(
        "tasks: {} live, {} timers",
        EXECUTOR.task_count(),
        EXECUTOR.timer_count()
    );
    EXECUTOR.for_each_task(|task| {
        let state = match task.state {
            TaskState::Waiting => "waiting",
            TaskState::Scheduled => "scheduled",
            TaskState::Running => "running",
        };
        match task.waiting_at {
            Some(site) => log::info!(
                "  task {:>6} {state:<9} polls {:>6}  spawned at {}, last wait at {site}",
                task.id,
                task.polls,
                task.spawned_at
            ),
            None => log::info!(
                "  task {:>6} {state:<9} polls {:>6}  spawned at {}",
                task.id,
                task.polls,
                task.spawned_at
            ),
        }
    });
}

#[cfg(feature = "ktest")]
mod tests {
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use core::time::Duration;

    use arch::x86_64::registers;
    use kasync::{IrqSignal, sleep, yield_now};

    use super::*;
    use crate::{irq, time};

    ktest::ktest! {
        fn tasks_run_on_the_kernel_executor() {
            let value = block_on(async {
                let inner = spawn(async {
                    yield_now().await;
                    20
                });
                inner.await + 22
            });
            assert_eq!(value, 42);
        }

        fn sleep_lasts_at_least_the_requested_time() {
            let start = time::uptime();
            block_on(sleep(Duration::from_millis(20)));
            let elapsed = (time::uptime() - start).as_millis();
            assert!((20..=100).contains(&elapsed), "20 ms sleep took {elapsed} ms");
        }

        fn task_dump_shows_where_a_task_waits() {
            let line = line!() + 1;
            let handle = spawn(async { sleep(Duration::from_millis(30)).await });
            EXECUTOR.run_until_idle();
            let mut found = false;
            EXECUTOR.for_each_task(|task| {
                if task.id == handle.id() {
                    found = true;
                    assert_eq!(task.state, TaskState::Waiting);
                    let site = task.waiting_at.expect("sleep records its location");
                    assert_eq!((site.file(), site.line()), (file!(), line));
                }
            });
            assert!(found, "task missing from the dump");
            dump();
            block_on(handle);
        }

        fn a_hundred_thousand_tasks_run_concurrently() {
            const TASKS: usize = 100_000;
            static LIVE: AtomicUsize = AtomicUsize::new(0);
            static PEAK: AtomicUsize = AtomicUsize::new(0);
            static DONE: AtomicUsize = AtomicUsize::new(0);
            let heap_before = crate::mm::heap::stats();
            let started = time::uptime();

            // Setiap task hidup sejak poll pertama sampai tidurnya selesai.
            // Executor mem-poll satu gelombang penuh sebelum memeriksa timer
            // lagi, jadi semua task mulai sebelum ada yang selesai.
            let handles: Vec<_> = (0..TASKS)
                .map(|i| {
                    spawn(async move {
                        let live = LIVE.fetch_add(1, Ordering::Relaxed) + 1;
                        PEAK.fetch_max(live, Ordering::Relaxed);
                        sleep(Duration::from_millis(5 + (i % 50) as u64)).await;
                        LIVE.fetch_sub(1, Ordering::Relaxed);
                        DONE.fetch_add(1, Ordering::Relaxed);
                    })
                })
                .collect();
            let heap_spawned = crate::mm::heap::stats();

            block_on(async move {
                for handle in handles {
                    handle.await;
                }
            });
            assert_eq!(DONE.load(Ordering::Relaxed), TASKS);
            assert_eq!(PEAK.load(Ordering::Relaxed), TASKS, "not all tasks were alive at once");
            log::info!(
                "{TASKS} concurrent tasks finished in {} ms; {} bytes of heap per task",
                (time::uptime() - started).as_millis(),
                (heap_spawned.allocated_bytes - heap_before.allocated_bytes) / TASKS,
            );
        }

        fn irq_to_task_wake_latency_is_measured() {
            const SAMPLES: usize = 64;
            static IRQ_TSC: AtomicU64 = AtomicU64::new(0);
            static SIGNAL: IrqSignal = IrqSignal::new();

            fn handler() {
                IRQ_TSC.store(registers::rdtsc(), Ordering::Relaxed);
                SIGNAL.raise();
            }

            let Some(hpet) = time::hpet() else {
                log::warn!("no HPET; skipping");
                return;
            };
            let vector = irq::allocate_vector();
            irq::register(vector, handler);
            irq::route_isa_irq(0, vector);

            let mut samples = block_on(async move {
                let mut samples = Vec::with_capacity(SAMPLES);
                for _ in 0..SAMPLES {
                    hpet.fire_legacy_timer0(200_000);
                    SIGNAL.wait().await;
                    let woke = registers::rdtsc();
                    samples.push(time::tsc_to_nanos(woke - IRQ_TSC.load(Ordering::Relaxed)));
                }
                samples
            });
            hpet.stop_legacy_timer0();
            irq::mask_isa_irq(0);
            irq::unregister(vector);

            samples.sort_unstable();
            let micros = |nanos: u64| alloc::format!("{}.{}", nanos / 1000, nanos % 1000 / 100);
            log::info!(
                "IRQ -> task wake latency over {SAMPLES} HPET interrupts: \
                 min {} us, median {} us, p90 {} us, max {} us",
                micros(samples[0]),
                micros(samples[SAMPLES / 2]),
                micros(samples[SAMPLES * 9 / 10]),
                micros(samples[SAMPLES - 1]),
            );
            assert!(samples[SAMPLES / 2] < 5_000_000, "median latency above 5 ms");
        }
    }
}

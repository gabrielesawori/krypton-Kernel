//! kasync: runtime async kernel Krypton.
//!
//! Setiap pekerjaan kernel yang bisa menunggu ditulis sebagai `async fn` dan
//! dijalankan sebagai *task* oleh [`Executor`]. Saat sebuah future menunggu
//! (`Poll::Pending`), CPU langsung mengerjakan task lain; tidak ada stack
//! kernel per task dan tidak ada context switch.
//!
//! Komponen:
//! - [`Executor`]: run queue, timer wheel, dan daftar task (untuk task dump);
//! - [`JoinHandle`]: menunggu hasil task;
//! - waktu: [`sleep`], [`sleep_until`], [`timeout`];
//! - kombinator: [`join`], [`select`], [`yield_now`], [`budget`];
//! - jalur dari interrupt: [`IrqSignal`] dan [`AtomicWaker`];
//! - sinkronisasi: [`sync::Mutex`], [`sync::RwLock`], [`sync::Semaphore`],
//!   [`sync::WaitQueue`], [`sync::Event`], dan channel [`sync::mpsc`].
//!
//! Aturan penting (ROADMAP §4.2):
//! - `wake` aman dari handler interrupt: tanpa lock dan tanpa alokasi;
//! - future task wajib `Send`, sehingga guard spinlock kernel (`!Send`) tidak
//!   bisa dipegang melewati `.await`;
//! - loop panjang wajib memanggil [`budget`].
//!
//! Crate ini tidak tahu soal hardware: waktu datang dari kernel lewat
//! [`Config`], dan kernel yang memutuskan kapan CPU tidur. Semuanya bisa
//! diuji di host, dan bagian yang konkuren diperiksa dengan loom
//! (`RUSTFLAGS="--cfg loom" cargo test -p kasync --release`).

#![cfg_attr(not(any(test, loom)), no_std)]

extern crate alloc;

mod atomic_waker;
mod inbox;
mod shim;
mod state;

#[cfg(not(loom))]
mod executor;
#[cfg(not(loom))]
mod future;
#[cfg(not(loom))]
mod signal;
#[cfg(not(loom))]
mod slab;
#[cfg(not(loom))]
pub mod sync;
#[cfg(not(loom))]
mod task;
#[cfg(all(test, not(loom)))]
mod tests;
#[cfg(not(loom))]
mod time;
#[cfg(not(loom))]
mod wheel;

pub use atomic_waker::AtomicWaker;
#[cfg(not(loom))]
pub use executor::{BUDGET, Config, Executor, TaskInfo, TaskState};
#[cfg(not(loom))]
pub use future::{Budget, Either, Join, Select, YieldNow, budget, join, select, yield_now};
#[cfg(not(loom))]
pub use signal::{IrqSignal, Wait};
#[cfg(not(loom))]
pub use task::JoinHandle;
#[cfg(not(loom))]
pub use time::{Elapsed, Sleep, Timeout, sleep, sleep_until, timeout};

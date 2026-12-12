//! Primitif sinkronisasi async.
//!
//! Semua primitif di sini menunggu dengan `.await`, bukan dengan berputar,
//! dan antreannya FIFO. Penunggu yang dibatalkan (future di-drop, misalnya
//! oleh `timeout` atau `select`) keluar dari antrean; jika ia sudah diberi
//! giliran, giliran itu diteruskan ke penunggu berikutnya.
//!
//! Primitif ini untuk kode task. Lock internalnya tidak mematikan interrupt,
//! jadi jangan dipakai dari handler interrupt; untuk itu ada
//! [`IrqSignal`](crate::IrqSignal).

pub mod mpsc;
mod mutex;
mod rwlock;
mod semaphore;
mod waitlist;
mod waitqueue;

pub use mutex::{Lock, Mutex, MutexGuard};
pub use rwlock::{Read, RwLock, RwLockReadGuard, RwLockWriteGuard, Write};
pub use semaphore::{
    Acquire, AcquireError, MAX_PERMITS, Semaphore, SemaphorePermit, TryAcquireError,
};
pub use waitqueue::{Event, WaitQueue, WaitUntil};

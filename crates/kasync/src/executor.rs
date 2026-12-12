//! Executor: menjalankan task sampai semuanya menunggu.
//!
//! Run queue terdiri dari dua bagian:
//! - **inbox** lock-free ([`crate::inbox`]), tempat `wake` dari mana saja
//!   (task lain, CPU lain, handler interrupt) memasukkan task;
//! - **antrean lokal** intrusif yang hanya disentuh executor itu sendiri.
//!
//! Setiap putaran, executor menembakkan timer yang jatuh tempo, memindahkan
//! isi inbox ke antrean lokal, lalu mem-poll task satu per satu. Jika tidak
//! ada lagi yang siap, [`Executor::run_until_idle`] kembali dan kernel boleh
//! menidurkan CPU sampai interrupt berikutnya.

use core::cell::UnsafeCell;
use core::future::Future;
use core::panic::Location;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::inbox::Inbox;
use crate::shim::spin::SpinMutex;
use crate::state::{NOTIFIED, RUNNING, SCHEDULED};
use crate::task::{self, Header, JoinHandle};
use crate::wheel::TimerWheel;

/// Jumlah operasi yang boleh dilakukan task dalam satu poll sebelum
/// [`crate::budget`] memaksanya mengalah.
pub const BUDGET: u32 = 128;

/// Pengaturan executor dari kernel.
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// Waktu sekarang dalam milidetik, monoton.
    pub now_ms: fn() -> u64,
    /// Poll yang lebih lama dari ini dilaporkan sebagai peringatan (versi
    /// sederhana dari soft-lockup detector Linux).
    pub slow_poll_ms: u64,
}

/// Keadaan task untuk task dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    /// Menunggu sesuatu membangunkannya.
    Waiting,
    /// Ada di run queue.
    Scheduled,
    /// Sedang di-poll.
    Running,
}

/// Satu baris task dump.
#[derive(Clone, Copy, Debug)]
pub struct TaskInfo {
    pub id: u64,
    pub state: TaskState,
    pub spawned_at: &'static Location<'static>,
    /// Primitif kasync terakhir tempat task menunggu, jika ada.
    pub waiting_at: Option<&'static Location<'static>>,
    pub polls: u64,
}

/// Antrean FIFO intrusif lewat `Header::link`, hanya untuk executor.
struct LocalQueue {
    head: *mut Header,
    tail: *mut Header,
    len: usize,
}

impl LocalQueue {
    fn push_back(&mut self, task: NonNull<Header>) {
        // SAFETY: task di antrean dipegang referensi run queue.
        unsafe { task.as_ref() }
            .link
            .store(ptr::null_mut(), Ordering::Relaxed);
        match NonNull::new(self.tail) {
            // SAFETY: `tail` adalah task hidup di antrean ini.
            Some(tail) => unsafe { tail.as_ref() }
                .link
                .store(task.as_ptr(), Ordering::Relaxed),
            None => self.head = task.as_ptr(),
        }
        self.tail = task.as_ptr();
        self.len += 1;
    }

    fn pop_front(&mut self) -> Option<NonNull<Header>> {
        let head = NonNull::new(self.head)?;
        // SAFETY: `head` adalah task hidup di antrean ini.
        self.head = unsafe { head.as_ref() }.link.load(Ordering::Relaxed);
        if self.head.is_null() {
            self.tail = ptr::null_mut();
        }
        self.len -= 1;
        Some(head)
    }
}

/// Daftar semua task yang belum selesai (list ganda intrusif).
struct Registry {
    head: *mut Header,
    len: usize,
}

// SAFETY: pointer di daftar menunjuk task hidup yang referensinya dipegang
// daftar ini, dan hanya diakses lewat lock.
unsafe impl Send for Registry {}

impl Registry {
    fn insert(&mut self, task: NonNull<Header>) {
        // SAFETY: tautan daftar hanya diakses dengan lock daftar, yang kita
        // pegang; `head` (jika ada) adalah task hidup di daftar.
        unsafe {
            *task.as_ref().registry.get() = [ptr::null_mut(), self.head];
            if let Some(head) = NonNull::new(self.head) {
                (*head.as_ref().registry.get())[0] = task.as_ptr();
            }
        }
        self.head = task.as_ptr();
        self.len += 1;
    }

    fn remove(&mut self, task: NonNull<Header>) {
        // SAFETY: seperti `insert`; tetangga di daftar juga task hidup.
        unsafe {
            let [prev, next] = *task.as_ref().registry.get();
            match NonNull::new(prev) {
                Some(prev) => (*prev.as_ref().registry.get())[1] = next,
                None => self.head = next,
            }
            if let Some(next) = NonNull::new(next) {
                (*next.as_ref().registry.get())[0] = prev;
            }
        }
        self.len -= 1;
    }
}

pub struct Executor {
    config: Config,
    inbox: Inbox<Header>,
    /// Hanya disentuh oleh pemegang `running`.
    local: UnsafeCell<LocalQueue>,
    running: AtomicBool,
    registry: SpinMutex<Registry>,
    pub(crate) timers: SpinMutex<TimerWheel>,
    next_id: AtomicU64,
    /// Sisa budget task yang sedang di-poll.
    budget: AtomicU32,
}

// SAFETY: `local` hanya diakses oleh satu pemanggil `run_until_idle` pada
// satu waktu (dijaga `running`); bagian lain atomik atau dijaga lock.
unsafe impl Sync for Executor {}

impl Executor {
    pub const fn new(config: Config) -> Self {
        Self {
            config,
            inbox: Inbox::new(),
            local: UnsafeCell::new(LocalQueue {
                head: ptr::null_mut(),
                tail: ptr::null_mut(),
                len: 0,
            }),
            running: AtomicBool::new(false),
            registry: SpinMutex::new(Registry {
                head: ptr::null_mut(),
                len: 0,
            }),
            timers: SpinMutex::new(TimerWheel::new()),
            next_id: AtomicU64::new(1),
            budget: AtomicU32::new(BUDGET),
        }
    }

    /// Waktu sekarang menurut kernel, dalam milidetik.
    pub fn now_ms(&self) -> u64 {
        (self.config.now_ms)()
    }

    /// Menjalankan `future` sebagai task baru. Task mulai berjalan pada
    /// putaran executor berikutnya.
    ///
    /// Future wajib `Send`: dengan begitu guard spinlock kernel (yang `!Send`)
    /// tidak bisa dipegang melewati `.await`.
    #[track_caller]
    pub fn spawn<F>(&'static self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let task = task::allocate(self, future, id, Location::caller());
        self.registry.lock().insert(task);
        self.schedule(task);
        JoinHandle::new(task)
    }

    /// Memasukkan task ke inbox. Referensi pemanggil berpindah ke run queue.
    pub(crate) fn schedule(&self, task: NonNull<Header>) {
        // SAFETY: task yang dijadwalkan dipegang referensi run queue dan
        // tidak berada di antrean lain (dijamin state `SCHEDULED`).
        unsafe { self.inbox.push(task) };
    }

    /// Ada task yang menunggu di-poll. Dipakai kernel sebelum menidurkan CPU.
    pub fn has_ready_tasks(&self) -> bool {
        !self.inbox.is_empty()
    }

    /// Waktu paling awal (milidetik) timer perlu diproses, jika ada timer.
    pub fn next_timer(&self) -> Option<u64> {
        self.timers.lock().next_deadline()
    }

    /// Jumlah task yang belum selesai.
    pub fn task_count(&self) -> usize {
        self.registry.lock().len
    }

    /// Jumlah timer yang sedang menunggu.
    pub fn timer_count(&self) -> usize {
        self.timers.lock().len()
    }

    /// Menjalankan task sampai tidak ada lagi yang siap. Mengembalikan jumlah
    /// poll.
    ///
    /// Panic jika dipanggil dari dalam task (executor tidak bisa bersarang).
    pub fn run_until_idle(&self) -> usize {
        self.run_until(|| false)
    }

    /// Seperti [`run_until_idle`](Self::run_until_idle), tetapi juga berhenti
    /// begitu `done` bernilai `true`. Kondisi diperiksa setelah setiap
    /// gelombang, jadi berguna saat ada task yang selalu siap (misalnya thread
    /// user yang terus berputar dan mengalah di setiap detak timer).
    pub fn run_until(&self, mut done: impl FnMut() -> bool) -> usize {
        assert!(
            !self.running.swap(true, Ordering::Acquire),
            "executor re-entered (block_on inside a task?)"
        );
        let mut polls = 0;
        loop {
            self.fire_timers();
            // SAFETY: `running` menjamin hanya kita yang menyentuh `local`.
            let local = unsafe { &mut *self.local.get() };
            for task in self.inbox.take_all() {
                local.push_back(task);
            }
            // Satu gelombang: hanya task yang sudah antre sekarang. Task yang
            // mengalah masuk lagi di belakang dan menunggu gelombang
            // berikutnya, setelah timer dan inbox diperiksa lagi. Tanpa ini,
            // dua task yang terus mengalah bisa membuat task lain kelaparan.
            let wave = local.len;
            if wave == 0 {
                break;
            }
            for _ in 0..wave {
                let task = local.pop_front().expect("wave counted");
                self.run_task(task, local);
                polls += 1;
            }
            if done() {
                break;
            }
        }
        self.running.store(false, Ordering::Release);
        polls
    }

    fn fire_timers(&self) {
        let now = self.now_ms();
        self.timers.lock().advance(now, |waker| waker.wake());
    }

    /// Mem-poll satu task. `task` membawa referensi milik run queue.
    fn run_task(&self, task: NonNull<Header>, local: &mut LocalQueue) {
        // SAFETY: referensi run queue menjaga task tetap hidup.
        let header = unsafe { task.as_ref() };
        if !header.state.start_poll() {
            // SAFETY: referensi run queue tidak dipakai lagi.
            unsafe { task::drop_ref(task) };
            return;
        }
        self.budget.store(BUDGET, Ordering::Relaxed);
        let started = self.now_ms();
        // SAFETY: kita memegang bit `RUNNING`.
        let finished = unsafe { task::poll(task) };
        header.polls.fetch_add(1, Ordering::Relaxed);
        let took = self.now_ms().saturating_sub(started);
        if took >= self.config.slow_poll_ms {
            log::warn!(
                "task {} (spawned at {}) ran for {took} ms without yielding",
                header.id,
                header.spawned_at
            );
        }

        if finished {
            let previous = header.state.complete();
            if task::output_unclaimed(previous) {
                // SAFETY: task selesai dan `JoinHandle` sudah dilepas.
                unsafe { task::drop_output(task) };
            }
            header.join_waker.wake();
            self.registry.lock().remove(task);
            // SAFETY: referensi daftar task dan run queue dilepas; keduanya
            // milik kita dan tidak dipakai lagi.
            unsafe {
                task::drop_ref(task);
                task::drop_ref(task);
            }
        } else if header.state.end_poll() {
            // Dibangunkan selama poll: referensi run queue dipakai lagi.
            local.push_back(task);
        } else {
            // SAFETY: referensi run queue tidak dipakai lagi.
            unsafe { task::drop_ref(task) };
        }
    }

    /// Memakai satu unit budget task yang sedang berjalan. `false` jika
    /// budget habis dan task harus mengalah.
    pub(crate) fn consume_budget(&self) -> bool {
        self.budget
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |b| b.checked_sub(1))
            .is_ok()
    }

    /// Memanggil `f` untuk setiap task yang belum selesai (task dump).
    ///
    /// Daftar task dikunci selama itu, jadi `f` tidak boleh men-spawn task.
    pub fn for_each_task(&self, mut f: impl FnMut(&TaskInfo)) {
        let registry = self.registry.lock();
        let mut current = registry.head;
        while let Some(task) = NonNull::new(current) {
            // SAFETY: task di daftar hidup selama kita memegang lock daftar.
            let header = unsafe { task.as_ref() };
            let state = header.state.load();
            let state = if state & RUNNING != 0 {
                TaskState::Running
            } else if state & (SCHEDULED | NOTIFIED) != 0 {
                TaskState::Scheduled
            } else {
                TaskState::Waiting
            };
            f(&TaskInfo {
                id: header.id,
                state,
                spawned_at: header.spawned_at,
                waiting_at: header.waiting_at(),
                polls: header.polls.load(Ordering::Relaxed),
            });
            // SAFETY: tautan daftar diakses dengan lock daftar dipegang.
            current = unsafe { (*header.registry.get())[1] };
        }
    }
}

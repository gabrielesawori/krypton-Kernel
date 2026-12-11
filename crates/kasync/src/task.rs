//! Representasi task: satu alokasi berisi header dan future.
//!
//! Header bertipe tetap (tidak generik), sehingga run queue, waker, dan
//! daftar task bisa menyimpan pointer tipis ke header. Operasi yang
//! bergantung pada tipe future (poll, mengambil output, dealokasi) lewat
//! vtable yang dibuat per tipe future.
//!
//! Referensi ke task dihitung manual di `refs`. Pemegangnya:
//! - daftar task executor, sampai task selesai;
//! - run queue, selama task dijadwalkan;
//! - setiap [`Waker`] yang menunjuk ke task;
//! - [`JoinHandle`], jika belum dilepas.
//!
//! Karena daftar task memegang referensi sampai future selesai, future tidak
//! pernah di-drop dari handler interrupt: referensi terakhir yang dilepas di
//! interrupt hanya membebaskan memori.

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::future::Future;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::panic::Location;
use core::pin::Pin;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering, fence};
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use crate::AtomicWaker;
use crate::executor::Executor;
use crate::inbox::Linked;
use crate::state::{COMPLETE, JOIN_INTEREST, State};

/// Operasi yang bergantung pada tipe future.
pub(crate) struct TaskVTable {
    /// Mem-poll future. `true` jika future selesai (output tersimpan).
    poll: unsafe fn(NonNull<Header>) -> bool,
    /// Memindahkan output ke `*mut Option<Output>`.
    take_output: unsafe fn(NonNull<Header>, *mut ()),
    /// Membuang output yang tidak diambil siapa pun.
    drop_output: unsafe fn(NonNull<Header>),
    dealloc: unsafe fn(NonNull<Header>),
}

/// Bagian task yang tidak bergantung pada tipe future.
#[repr(C)]
pub(crate) struct Header {
    pub(crate) state: State,
    refs: AtomicUsize,
    /// Tautan di run queue.
    pub(crate) link: AtomicPtr<Header>,
    vtable: &'static TaskVTable,
    pub(crate) executor: &'static Executor,
    pub(crate) join_waker: AtomicWaker,
    /// Tautan `[prev, next]` di daftar task executor; hanya diakses dengan
    /// lock daftar itu.
    pub(crate) registry: UnsafeCell<[*mut Header; 2]>,
    pub(crate) id: u64,
    pub(crate) spawned_at: &'static Location<'static>,
    /// Primitif terakhir tempat task menunggu.
    pub(crate) waiting_at: AtomicPtr<Location<'static>>,
    pub(crate) polls: AtomicU64,
}

impl Linked for Header {
    fn link(&self) -> &AtomicPtr<Self> {
        &self.link
    }
}

impl Header {
    pub(crate) fn inc_ref(&self) {
        // `Relaxed` cukup: referensi baru selalu dibuat dari referensi yang
        // sudah ada (seperti `Arc::clone`).
        self.refs.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_wait(&self, location: &'static Location<'static>) {
        self.waiting_at
            .store(ptr::from_ref(location).cast_mut(), Ordering::Relaxed);
    }

    pub(crate) fn waiting_at(&self) -> Option<&'static Location<'static>> {
        let location = self.waiting_at.load(Ordering::Relaxed);
        // SAFETY: pointer hanya berasal dari `record_wait`, yang menyimpan
        // referensi `'static`.
        unsafe { location.as_ref() }
    }
}

/// Melepas satu referensi; membebaskan task jika itu yang terakhir.
///
/// # Safety
///
/// Pemanggil memiliki referensi itu dan tidak memakai `task` lagi.
pub(crate) unsafe fn drop_ref(task: NonNull<Header>) {
    // SAFETY: referensi pemanggil menjaga task tetap hidup sampai di sini.
    let header = unsafe { task.as_ref() };
    if header.refs.fetch_sub(1, Ordering::Release) == 1 {
        // Berpasangan dengan `Release` di atas dari semua pelepas lain,
        // sehingga semua akses mereka selesai sebelum memori dibebaskan.
        fence(Ordering::Acquire);
        // SAFETY: ini referensi terakhir.
        unsafe { (header.vtable.dealloc)(task) };
    }
}

/// Mem-poll task. `true` jika future selesai.
///
/// # Safety
///
/// Hanya executor pemilik task yang memanggil, setelah `start_poll` berhasil.
pub(crate) unsafe fn poll(task: NonNull<Header>) -> bool {
    // SAFETY: dijamin pemanggil.
    unsafe { (task.as_ref().vtable.poll)(task) }
}

/// Membuang output yang tidak akan diambil siapa pun.
///
/// # Safety
///
/// Task sudah selesai, dan tidak ada `JoinHandle` yang akan mengambil output.
pub(crate) unsafe fn drop_output(task: NonNull<Header>) {
    // SAFETY: dijamin pemanggil.
    unsafe { (task.as_ref().vtable.drop_output)(task) }
}

enum Stage<F: Future> {
    Running(F),
    Finished(F::Output),
    Consumed,
}

#[repr(C)]
struct Cell<F: Future> {
    header: Header,
    stage: UnsafeCell<Stage<F>>,
}

struct VTableFor<F>(PhantomData<F>);

impl<F: Future + Send + 'static> VTableFor<F> {
    const VTABLE: TaskVTable = TaskVTable {
        poll: poll_future::<F>,
        take_output: take_output::<F>,
        drop_output: drop_output_of::<F>,
        dealloc: dealloc::<F>,
    };
}

/// Membuat task baru dengan tiga referensi: untuk daftar task, run queue, dan
/// `JoinHandle`.
pub(crate) fn allocate<F>(
    executor: &'static Executor,
    future: F,
    id: u64,
    spawned_at: &'static Location<'static>,
) -> NonNull<Header>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let cell = Box::new(Cell {
        header: Header {
            state: State::new(true),
            refs: AtomicUsize::new(3),
            link: AtomicPtr::new(ptr::null_mut()),
            vtable: &VTableFor::<F>::VTABLE,
            executor,
            join_waker: AtomicWaker::new(),
            registry: UnsafeCell::new([ptr::null_mut(); 2]),
            id,
            spawned_at,
            waiting_at: AtomicPtr::new(ptr::null_mut()),
            polls: AtomicU64::new(0),
        },
        stage: UnsafeCell::new(Stage::Running(future)),
    });
    // `Cell` adalah `repr(C)` dengan header di awal, jadi pointer ke cell
    // juga pointer ke header.
    NonNull::from(Box::leak(cell)).cast()
}

/// # Safety
///
/// `task` adalah `Cell<F>`; hanya executor yang mem-poll, satu kali dalam
/// satu waktu.
unsafe fn poll_future<F: Future>(task: NonNull<Header>) -> bool {
    let cell = task.cast::<Cell<F>>();
    // SAFETY: executor memegang bit `RUNNING`, jadi tidak ada akses lain ke
    // `stage`. Future tidak pernah dipindahkan dari dalam cell.
    let stage = unsafe { &mut *cell.as_ref().stage.get() };
    let Stage::Running(future) = stage else {
        unreachable!("polled a finished task");
    };
    // Waker pinjaman: tidak menambah referensi, karena tidak pernah di-drop.
    // SAFETY: `task` hidup selama poll; vtable waker memperlakukan data
    // sebagai pointer header.
    let waker = ManuallyDrop::new(unsafe { Waker::from_raw(raw_waker(task)) });
    let mut cx = Context::from_waker(&waker);
    // SAFETY: future tinggal di heap dan tidak pernah dipindahkan sampai
    // di-drop di tempat.
    match unsafe { Pin::new_unchecked(future) }.poll(&mut cx) {
        Poll::Ready(output) => {
            *stage = Stage::Finished(output);
            true
        }
        Poll::Pending => false,
    }
}

/// # Safety
///
/// `task` adalah `Cell<F>` yang sudah selesai, dan `out` menunjuk
/// `Option<F::Output>`.
unsafe fn take_output<F: Future>(task: NonNull<Header>, out: *mut ()) {
    let cell = task.cast::<Cell<F>>();
    // SAFETY: task selesai, jadi executor tidak lagi menyentuh `stage`; hanya
    // `JoinHandle` yang mengakses, dan ia unik.
    let stage = unsafe { &mut *cell.as_ref().stage.get() };
    match core::mem::replace(stage, Stage::Consumed) {
        // SAFETY: dijamin pemanggil.
        Stage::Finished(output) => unsafe { *out.cast::<Option<F::Output>>() = Some(output) },
        _ => panic!("JoinHandle polled after its output was taken"),
    }
}

/// # Safety
///
/// `task` adalah `Cell<F>` yang sudah selesai, dan tidak ada pihak lain yang
/// mengakses output.
unsafe fn drop_output_of<F: Future>(task: NonNull<Header>) {
    let cell = task.cast::<Cell<F>>();
    // SAFETY: dijamin pemanggil.
    unsafe { *cell.as_ref().stage.get() = Stage::Consumed };
}

/// # Safety
///
/// `task` adalah `Cell<F>` tanpa referensi tersisa.
unsafe fn dealloc<F: Future>(task: NonNull<Header>) {
    // SAFETY: cell dibuat dari `Box` di `allocate`.
    drop(unsafe { Box::from_raw(task.cast::<Cell<F>>().as_ptr()) });
}

// --- Waker -----------------------------------------------------------------

static WAKER_VTABLE: RawWakerVTable =
    RawWakerVTable::new(waker_clone, waker_wake, waker_wake_by_ref, waker_drop);

fn raw_waker(task: NonNull<Header>) -> RawWaker {
    RawWaker::new(task.as_ptr().cast_const().cast(), &WAKER_VTABLE)
}

/// Header task milik kasync di balik `waker`, jika waker itu buatan kasync.
pub(crate) fn header_of(waker: &Waker) -> Option<&Header> {
    if !ptr::eq(waker.vtable(), &WAKER_VTABLE) {
        return None;
    }
    // SAFETY: waker dengan vtable ini selalu menunjuk header task yang hidup
    // selama waker itu ada.
    Some(unsafe { &*waker.data().cast::<Header>() })
}

fn task_of(data: *const ()) -> NonNull<Header> {
    // SAFETY: data waker kasync tidak pernah null.
    unsafe { NonNull::new_unchecked(data.cast_mut().cast()) }
}

unsafe fn waker_clone(data: *const ()) -> RawWaker {
    let task = task_of(data);
    // SAFETY: waker yang dikloning memegang referensi, jadi task hidup.
    unsafe { task.as_ref() }.inc_ref();
    raw_waker(task)
}

unsafe fn waker_wake(data: *const ()) {
    let task = task_of(data);
    // SAFETY: waker ini memegang referensi.
    let header = unsafe { task.as_ref() };
    if header.state.wake() {
        // Referensi milik waker berpindah ke run queue.
        header.executor.schedule(task);
    } else {
        // SAFETY: referensi milik waker ini, dan waker sudah habis.
        unsafe { drop_ref(task) };
    }
}

unsafe fn waker_wake_by_ref(data: *const ()) {
    let task = task_of(data);
    // SAFETY: waker ini memegang referensi.
    let header = unsafe { task.as_ref() };
    if header.state.wake() {
        header.inc_ref();
        header.executor.schedule(task);
    }
}

unsafe fn waker_drop(data: *const ()) {
    // SAFETY: referensi milik waker yang di-drop.
    unsafe { drop_ref(task_of(data)) };
}

// --- JoinHandle ------------------------------------------------------------

/// Menunggu task selesai dan mengambil hasilnya. Melepas `JoinHandle` tidak
/// menghentikan task (task menjadi *detached*).
pub struct JoinHandle<T> {
    task: NonNull<Header>,
    _output: PhantomData<T>,
}

// SAFETY: `JoinHandle` hanya memindahkan `T` antar thread (lewat output
// task), jadi aman dikirim jika `T: Send`.
unsafe impl<T: Send> Send for JoinHandle<T> {}
// SAFETY: semua method yang menerima `&self` hanya membaca state atomik.
unsafe impl<T: Send> Sync for JoinHandle<T> {}

impl<T> Unpin for JoinHandle<T> {}

impl<T> JoinHandle<T> {
    pub(crate) fn new(task: NonNull<Header>) -> Self {
        Self {
            task,
            _output: PhantomData,
        }
    }

    fn header(&self) -> &Header {
        // SAFETY: `JoinHandle` memegang referensi.
        unsafe { self.task.as_ref() }
    }

    /// Task sudah selesai.
    pub fn is_finished(&self) -> bool {
        self.header().state.load() & COMPLETE != 0
    }

    /// Nomor task, sama dengan yang tampil di task dump.
    pub fn id(&self) -> u64 {
        self.header().id
    }
}

impl<T> Future for JoinHandle<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        // Menunggu banyak task yang sudah selesai bisa berlangsung lama
        // tanpa pernah `Pending`, jadi setiap poll memakai budget.
        if let Some(current) = header_of(cx.waker())
            && !current.executor.consume_budget()
        {
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let header = self.header();
        if !self.is_finished() {
            header.join_waker.register(cx.waker());
            // Periksa lagi: task bisa selesai di antara pemeriksaan pertama
            // dan pendaftaran waker.
            if !self.is_finished() {
                return Poll::Pending;
            }
        }
        let mut output: Option<T> = None;
        // SAFETY: task selesai dan output bertipe `T` (dijamin `spawn`).
        unsafe { (header.vtable.take_output)(self.task, (&raw mut output).cast()) };
        Poll::Ready(output.expect("output taken"))
    }
}

impl<T> Drop for JoinHandle<T> {
    fn drop(&mut self) {
        if self.header().state.drop_join_interest() {
            // Task sudah selesai dan executor menyerahkan output kepada kita.
            // SAFETY: tidak ada pihak lain yang mengakses output.
            unsafe { drop_output(self.task) };
        }
        // SAFETY: referensi milik `JoinHandle`, yang tidak dipakai lagi.
        unsafe { drop_ref(self.task) };
    }
}

/// Apakah executor harus membuang output task yang baru selesai, karena
/// tidak ada `JoinHandle` yang akan mengambilnya.
pub(crate) fn output_unclaimed(previous_state: usize) -> bool {
    previous_state & JOIN_INTEREST == 0
}

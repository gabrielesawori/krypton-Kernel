# Model async Krypton

Dokumen ini menjelaskan cara kerja `kasync`, runtime async kernel Krypton,
dan aturan yang harus dipatuhi kode kernel yang memakainya. Rencana dan
alasan di balik pendekatan ini ada di [ROADMAP §2 dan §4](../../ROADMAP.md).

## Gambaran besar

Setiap pekerjaan kernel yang bisa menunggu ditulis sebagai `async fn` dan
dijalankan sebagai **task**. Task bukan thread: tidak ada stack kernel per
task dan tidak ada context switch. Task hanyalah future di heap yang di-poll
oleh **executor**. Saat future mengembalikan `Pending`, CPU langsung
mengerjakan task lain.

```
interrupt ──► top-half (sinkron, pendek) ──► wake() ──► inbox ──┐
                                                                ▼
task lain ───────────────────────────────────► wake() ──► executor ──► poll task
timer wheel ─────────────────────────────────► wake() ──┘     │
                                                              └─► tidak ada yang siap: hlt
```

Saat ini ada satu executor (`tasks::EXECUTOR`) di BSP. Executor per CPU
dengan work stealing menyusul di v0.5.

## Task

Satu task adalah **satu alokasi**: header bertipe tetap diikuti future-nya.
Header berisi:

| Field | Isi |
|---|---|
| `state` | word atomik dengan bit `SCHEDULED`, `RUNNING`, `NOTIFIED`, `COMPLETE`, `JOIN_INTEREST` |
| `refs` | jumlah referensi (lihat di bawah) |
| `link` | tautan di run queue (intrusif, jadi wake tidak perlu alokasi) |
| `vtable` | poll, ambil output, dealokasi; dibuat per tipe future |
| `join_waker` | `AtomicWaker` untuk `JoinHandle` |
| `id`, `spawned_at`, `waiting_at`, `polls` | untuk task dump |

Referensi ke task dipegang oleh daftar task executor (sampai task selesai),
run queue (selama dijadwalkan), setiap `Waker`, dan `JoinHandle`. Karena
daftar task memegang referensi sampai future selesai, future tidak pernah
di-drop dari handler interrupt: referensi terakhir yang dilepas di interrupt
hanya membebaskan memori.

Di tes 100.000 task, setiap task memakai rata-rata **266 byte** heap saat
di-spawn, termasuk bagiannya di vektor `JoinHandle` tes itu. Entri timer
ditambahkan saat task pertama kali tidur.

## Jalur wake

`wake()` adalah satu-satunya bagian runtime yang boleh dipanggil dari
interrupt. Ia tidak mengalokasi dan tidak mengambil lock:

1. Ubah state dengan compare-exchange. Task yang menganggur menjadi
   `SCHEDULED`. Task yang sedang di-poll diberi `NOTIFIED`, lalu executor
   menjadwalkannya ulang setelah poll. Task yang sudah dijadwalkan dibiarkan.
2. Jika task baru saja menjadi `SCHEDULED`, dorong ke **inbox**: list
   intrusif lock-free seperti `llist` di Linux. Produsen menambah di kepala
   dengan compare-exchange, dan executor mengambil seluruh list dengan `swap`
   lalu membaliknya menjadi FIFO.

`wake` selalu berakhir dengan compare-exchange yang berhasil, juga saat state
tidak berubah. Pembacaan biasa bisa melihat `SCHEDULED` yang sudah basi,
padahal executor sudah mengambil task dan sedang mem-poll-nya. Wake yang
hilang seperti ini membuat task macet selamanya. Bug ini ditemukan loom saat
pengembangan (lihat [Verifikasi](#verifikasi)).

## Executor

Satu putaran `run_until_idle`:

1. Tembakkan timer yang jatuh tempo.
2. Pindahkan isi inbox ke antrean lokal.
3. Poll satu **gelombang**: hanya task yang sudah antre di awal putaran.
   Task yang mengalah masuk lagi di belakang. Tanpa gelombang, dua task yang
   terus mengalah bisa membuat task yang dibangunkan interrupt kelaparan.
4. Ulangi sampai tidak ada yang siap, lalu kembali ke kernel.

Kernel lalu mematikan interrupt dan memeriksa inbox sekali lagi. Jika
kosong, kernel menjalankan `sti; hlt`. Kedua instruksi itu tidak punya celah,
jadi wake dari interrupt yang datang sesudah pemeriksaan tetap membangunkan
CPU.

**Budget kooperatif.** Setiap poll mendapat 128 unit. `kasync::budget()`
dan `JoinHandle` memakai satu unit; jika habis, task mengalah. Loop yang
bisa berjalan lama wajib memanggil `budget().await`.

**Watchdog.** Poll yang berjalan lebih dari 20 ms dilaporkan dengan lokasi
spawn task-nya, mirip soft-lockup detector di Linux.

## Timer

Timer disimpan di **timer wheel hierarkis**: 6 level × 64 slot dengan
resolusi 1 ms, menjangkau sekitar 2,2 tahun. Timer yang lebih jauh dipotong,
lalu didaftarkan ulang oleh `Sleep` saat ditembakkan. Entri disimpan di slab
berpotongan 1024 entri, sehingga ratusan ribu timer tidak butuh satu alokasi
besar. Menyisipkan dan membatalkan timer O(1); slot kosong dilewati dengan
bitmap.

`sleep(d)` tidak pernah lebih pendek dari `d`: durasinya dibulatkan ke atas
ke milidetik, ditambah satu detak. `timeout(d, f)` membatalkan `f` (drop)
jika waktunya habis, dan timer-nya ikut dihapus saat future selesai lebih
dulu.

## Dari interrupt ke task

Handler interrupt (top-half) harus pendek: baca status perangkat, catat yang
perlu, lalu bangunkan task. Pekerjaan lanjutan (bottom-half) berjalan di
task:

```rust
static RX: IrqSignal = IrqSignal::new();

fn irq_handler() {           // top-half, interrupt mati
    ack_device();
    RX.raise();              // tanpa lock, tanpa alokasi
}

async fn rx_task() {         // bottom-half
    loop {
        RX.wait().await;
        process_packets().await;
    }
}
```

`IrqSignal` menggabungkan beberapa `raise` sebelum task sempat berjalan,
seperti interrupt yang tertunda, dan hanya boleh ditunggu satu task.

## Primitif sinkronisasi

`kasync::sync` berisi primitif untuk koordinasi antar task. Semuanya
menunggu dengan `.await`, bukan dengan berputar:

| Primitif | Kegunaan |
|---|---|
| `Mutex<T>` | akses eksklusif; guard boleh dipegang melewati `.await` |
| `RwLock<T>` | banyak pembaca atau satu penulis |
| `Semaphore` | membatasi jumlah pemegang; bisa ditutup |
| `WaitQueue` | menunggu kondisi (`wait_until`), seperti `wait_queue_head_t` di Linux |
| `Event` | sinyal manual-reset untuk banyak penunggu |
| `mpsc::channel` | antrean pesan berkapasitas, dengan backpressure |

Prinsip yang sama berlaku untuk semuanya:

- **FIFO dan adil.** `Mutex` dan `RwLock` dibangun di atas `Semaphore` yang
  melayani permintaan sesuai urutan datang. Permintaan baru tidak boleh
  menyalip antrean, jadi penulis `RwLock` yang sedang antre menahan pembaca
  sesudahnya dan tidak bisa kelaparan.
- **Aman dibatalkan.** Future yang di-drop (misalnya oleh `timeout` atau
  `select`) keluar dari antrean. Jika ia sudah diberi giliran tetapi belum
  sempat memakainya, giliran itu diteruskan ke penunggu berikutnya.
- **Tanpa alokasi per penantian.** Penunggu disimpan di slab berpotongan
  milik primitifnya; slab hanya mengalokasi saat tumbuh. Channel
  mengalokasikan seluruh kapasitasnya saat dibuat.
- **Hanya untuk kode task.** Lock internalnya tidak mematikan interrupt.
  Handler interrupt memakai `IrqSignal`, lalu task meneruskan ke primitif
  lain (misalnya channel).

`Mutex` async lebih mahal daripada `SpinLock` kernel. Untuk bagian kritis
pendek yang tidak pernah menunggu, `SpinLock` tetap pilihan yang tepat.

## Task dump

`tasks::dump()` mencetak semua task yang belum selesai beserta lokasi spawn
dan lokasi primitif terakhir tempat ia menunggu:

```
tasks: 1 live, 1 timers
  task      3 waiting   polls      1  spawned at kernel/src/tasks.rs:153:26, last wait at kernel/src/tasks.rs:153:40
```

Primitif kasync (`sleep`, `yield_now`, `budget`, `IrqSignal::wait`, dan
semua primitif di `kasync::sync`) memakai `#[track_caller]` dan mencatat
lokasi pemanggilnya ke header task setiap kali mengembalikan `Pending`.

## Aturan untuk kode kernel

1. Semua penantian memakai `.await`. Penantian sinkron hanya di entry trap
   dan di dalam spinlock yang pendek.
2. Future task wajib `Send`. Guard `SpinLock` kernel bertipe `!Send`, jadi
   memegang spinlock melewati `.await` gagal dikompilasi.
3. Loop panjang wajib memanggil `budget().await`.
4. `IrqSignal::raise` dan `Waker::wake` adalah satu-satunya operasi runtime
   yang boleh dipanggil dari handler interrupt.
5. Spinlock internal kasync (daftar task, timer wheel) tidak mematikan
   interrupt. Karena itu `spawn` dan semua future kasync tidak boleh dipakai
   dari handler interrupt.

## Verifikasi

- **Tes host** (`cargo test -p kasync`): runtime utuh dengan jam palsu,
  termasuk 100.000 task, pembatalan, budget, dan task dump. Primitif
  sinkronisasi diuji untuk mutual exclusion melewati `.await`, urutan FIFO,
  penerusan giliran saat dibatalkan, penulis yang tidak kelaparan, dan
  channel antar executor di thread OS berbeda. Timer wheel diuji
  dengan 20.000 operasi acak yang dibandingkan dengan model `BTreeMap`.
- **Loom** (`cargo xtask test`, atau
  `LOOM_MAX_PREEMPTIONS=3 RUSTFLAGS="--cfg loom" cargo test -p kasync --release --lib`):
  menjelajahi semua urutan eksekusi untuk state task (wake tidak pernah
  hilang, task tidak masuk run queue dua kali, output dibuang tepat sekali),
  inbox, dan `AtomicWaker`. Preemption dibatasi tiga; dengan batas ini loom
  tetap menemukan bug wake yang dijelaskan di atas.
- **Tes in-kernel**: 100.000 task bersamaan, ketepatan `sleep`, task dump,
  dan latensi wake dari interrupt sungguhan.

## Baseline (v0.2)

Diukur dengan tes in-kernel di QEMU, mesin pengembang dengan TSC 2,1 GHz,
2 vCPU, RAM 512 MiB. Latensi diukur dari awal handler interrupt HPET (lewat
I/O APIC) sampai task yang menunggu `IrqSignal` berjalan lagi, untuk 64
interrupt.

| Build | Akselerasi | 100.000 task bersamaan | Latensi IRQ → task (median / p90 / maks) |
|---|---|---|---|
| release | KVM | 134–148 ms | 3,8–4,4 / 4,1–11,9 / ~23 µs |
| debug | KVM | 795–866 ms | 7,0–8,1 / 10–14 / 44–73 µs |
| debug | TCG (emulasi) | ~9,3 s | ~46 / 57–67 / 253–282 µs |

Angka ini menjadi pembanding untuk perubahan runtime berikutnya. Tes
in-kernel mencetaknya ke log setiap kali dijalankan.

## Belum ada

- Executor per CPU, work stealing, dan wake lintas CPU dengan IPI (v0.5).
- Idle tanpa detak (tickless) dan `kvm-clock` sebagai sumber jam di VM.

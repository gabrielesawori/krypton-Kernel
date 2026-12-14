# Krypton Kernel: Rencana Menuju v1.0

> Status: draf 1 (Desember 2026) · Bahasa: Rust · Lisensi: MIT

## 1. Visi

Krypton adalah kernel monolitik bergaya Unix yang ditulis dari nol dengan Rust.
Kernel ini kompatibel dengan ABI syscall Linux, jadi program Linux bisa berjalan
di atasnya tanpa diubah. Pembedanya: **semua jalur yang menunggu (blocking) di
dalam kernel ditulis dengan `async`/`await`**. Setiap thread pengguna dijalankan
sebagai sebuah *future*, bukan sebagai thread kernel yang punya stack sendiri.

Untuk v1.0, "bukan kernel mainan" berarti:

- menjalankan userland sungguhan (busybox, bash, curl, Python) tanpa modifikasi,
- boot di perangkat keras fisik, tidak hanya di QEMU,
- mendukung SMP, memori virtual penuh, filesystem persisten, dan TCP/IP,
- diuji secara otomatis (CI, test suite, fuzzing, stress test),
- punya dokumen desain dan proses rilis yang jelas.

## 2. Apakah async/await di kernel masuk akal?

Ya, dan sudah ada contohnya. zCore (rcore-os) memakai async/await untuk
syscall-nya, dan executor `no_std` sudah matang di ekosistem Rust (misalnya
Embassy untuk embedded). Yang belum banyak ada adalah kernel serbaguna yang
menjadikan async sebagai model utamanya dan dirancang serius untuk dipakai.
Krypton mengisi celah itu.

| | Linux (stackful) | Krypton (async, stackless) |
|---|---|---|
| Thread yang sedang menunggu | memegang stack kernel 16 KiB | memegang state future (ukurannya diketahui saat kompilasi) |
| Cara menunggu | `schedule()` + wait queue | `.await` + `Waker` |
| `fork` | menyiapkan stack kernel anak (`ret_from_fork`) | membuat future baru dari salinan register user |
| Stack kernel | satu per thread | satu per CPU (+ stack khusus untuk exception kritis) |
| I/O paralel di dalam kernel | thread kernel / workqueue | `join`/`select` antar future |

Biaya yang harus diterima dan dikelola (lihat §4.3 dan §10):

- Kode kernel bersifat kooperatif: perpindahan task hanya terjadi di titik `.await`.
- Ukuran future bisa membengkak, dan rekursi async butuh `Box`.
- Backtrace biasa tidak menembus `.await`, jadi debugging lebih sulit.
- Pembatalan (syscall diinterupsi sinyal, lalu `EINTR`) harus aman.
- Trait `dyn` dengan metode async butuh future yang di-box.

## 3. Keputusan arsitektur (usulan, bisa ditinjau ulang)

Setiap keputusan di bawah dicatat sebagai ADR di `docs/adr/`.

| Topik | Pilihan | Alasan |
|---|---|---|
| Bentuk kernel | Monolitik, modular di level source (Cargo workspace) | Sama seperti Linux: cepat dan lebih sederhana daripada microkernel. Modul yang dimuat saat runtime ditunda sampai setelah 1.0. |
| Arsitektur CPU | x86_64 dulu, dengan lapisan HAL sejak hari pertama | Hardware dan tooling paling mudah didapat. aarch64 dan riscv64 masuk di 1.x. |
| Bootloader | Limine (UEFI + BIOS), protokol base revision 6, dengan binding protokol yang ditulis sendiri | Bootloader bukan pembeda. Limine sudah menyediakan memory map, direct map (HHDM), framebuffer, info SMP, RSDP, dan modul initramfs. Binding ditulis sendiri karena crate `limine` versi terbaru butuh nightly, sedangkan revisi di bawah 6 sudah mulai dicabut oleh Limine. |
| ABI user | ABI syscall Linux x86_64, subset ±150–200 syscall di 1.0 | Langsung dapat userland (musl, busybox, bash), perilaku bisa dibandingkan dengan Linux, dan LTP bisa dipakai untuk pengujian. |
| Toolchain | Rust **stable**, edition 2024, target `x86_64-unknown-none` | Target ini sudah menyertakan `core`/`alloc`, jadi tidak perlu `build-std` atau nightly. Entry trap ditulis dengan `global_asm!`/naked function (stabil sejak 1.88), bukan `abi_x86_interrupt`. |
| Executor | Ditulis sendiri (`kasync`) | Executor ini harus sadar interrupt, berjalan per CPU, dan sekaligus menjadi scheduler kernel. Executor umum seperti tokio tidak cocok. |
| Jaringan | smoltcp yang dibungkus async (untuk 1.0) | Stack TCP/IP `no_std` yang matang (lisensi 0BSD). Stack sendiri bisa dibuat setelah 1.0. |
| Dependensi | Boleh, asal lisensinya kompatibel dengan MIT (MIT, Apache-2.0, BSD, 0BSD, ISC, Zlib), dicek otomatis dengan `cargo-deny` | Tidak boleh ada kode GPL di dalam kernel. |

## 4. Model async Krypton

### 4.1 Thread pengguna adalah future

```rust
/// Satu future untuk setiap thread pengguna. Executor per CPU mem-poll future ini.
async fn run_user_thread(thread: Arc<Thread>) {
    loop {
        // Sinkron: lompat ke user mode, lalu kembali ke sini saat terjadi trap.
        let trap = thread.ctx().enter_user();

        match trap {
            Trap::Syscall => {
                let ret = syscall::dispatch(&thread).await;
                thread.ctx().set_syscall_return(ret);
            }
            Trap::PageFault { addr, access } => {
                // Boleh menunggu I/O disk (mmap berbasis file) tanpa menahan CPU.
                if thread.vm().handle_fault(addr, access).await.is_err() {
                    thread.post_signal(Signal::SIGSEGV);
                }
            }
            Trap::Timer => yield_now().await, // preemption kode user
            Trap::Interrupt => {}             // top-half sudah menanganinya
        }

        if signal::deliver_pending(&thread).await.is_exit() {
            break;
        }
    }
}
```

Syscall yang perlu menunggu cukup memakai `.await`:

```rust
async fn sys_read(fd: Fd, buf: UserPtr<u8>, len: usize) -> SysResult<usize> {
    let file = current().files().get(fd)?;
    // Pipe kosong? Future ini menjadi Pending dan CPU melayani task lain.
    file.read_to_user(buf, len).await
}
```

### 4.2 Komponen

- **Executor per CPU**: run queue lokal ditambah antrean wake lock-free (MPSC)
  untuk wake dari CPU lain dan dari interrupt. Ada work stealing antar CPU.
  Jika run queue kosong, CPU menjalankan `hlt`.
- **Scheduler adalah kebijakan run queue**: kelas prioritas (kritis, normal,
  idle), time slice untuk kode user, dan keadilan berbasis virtual runtime.
  Untuk 1.0 cukup sederhana tapi adil; penjadwal bergaya EEVDF menyusul.
- **Waker**: state task disimpan secara atomik. `wake()` aman dipanggil dari
  interrupt karena tidak mengalokasi memori dan tidak mengambil lock yang bisa
  dipegang kode di luar interrupt.
- **Interrupt**: top-half sinkron dan pendek (ack ke device, catat status,
  panggil `wake()`). Pekerjaan lanjutan dikerjakan di future (bottom-half).
  Interrupt timer yang datang saat kode kernel berjalan hanya menandai
  `need_resched`, dan perpindahan terjadi di `.await` atau titik budget berikutnya.
- **Timer**: timer wheel hierarkis per CPU, dengan `sleep(d).await` dan
  `timeout(d, fut).await`.
- **Primitif sinkronisasi**:
  - `SpinLock<T>` mematikan IRQ dan guard-nya bertipe `!Send`. Karena semua
    future task wajib `Send`, memegang spinlock melewati `.await` akan
    **gagal dikompilasi**.
  - Versi async dari `Mutex`, `RwLock`, `Semaphore`, `WaitQueue`, `Event`, dan channel.
- **Stack**: satu stack kernel per CPU untuk executor, ditambah stack IST
  terpisah untuk NMI, double fault, dan machine check.

### 4.3 Aturan yang menjadi kontrak kode kernel

1. Semua penantian memakai `.await`. Penantian sinkron hanya boleh terjadi di
   entry trap dan di dalam spinlock yang pendek.
2. `SpinLock` tidak boleh dipegang melewati `.await`. Aturan ini ditegakkan oleh
   syarat `Send` dan lint clippy `await_holding_invalid_type`.
3. Loop yang bisa berjalan lama wajib memanggil `coop::budget().await`.
   Watchdog melaporkan task yang di-poll lebih dari N ms (setara soft-lockup
   detector di Linux).
4. Future yang bisa dibatalkan harus *cancellation-safe*, dan titik pembatalan
   (sinyal yang menghasilkan `EINTR`) didokumentasikan untuk setiap syscall.
5. Ukuran future dipantau. CI gagal jika future syscall melewati batas (misalnya
   4 KiB). Future yang besar dan jarang dipakai di-`Box::pin`.
6. Rekursi async (misalnya resolusi path yang melewati symlink) memakai
   `Box::pin` dengan batas kedalaman.

### 4.4 Kasus sulit yang harus dirancang sejak awal

- **Page fault saat kernel menyalin dari atau ke memori user (`copy_from_user`).**
  Di Linux, fault ini boleh tidur menunggu disk. Di Krypton, penyalinan berjalan
  sinkron sehingga tidak bisa `.await` di tengah fault. Solusinya:
  `copy_from_user` mengembalikan `NeedsFault(addr)` jika halaman belum ada di
  memori, lalu pemanggil async menjalankan `vm.handle_fault(addr).await` dan
  mengulang penyalinan. API `UserPtr` dirancang di sekitar pola ini.
- **Sinyal dan `EINTR`.** Future syscall dijalankan dalam `select` bersama
  future "ada sinyal pending". Jika sinyal menang, future syscall di-drop
  (dibatalkan), lalu syscall mengembalikan `EINTR` atau diulang (`SA_RESTART`).
- **`fork`/`clone`.** Anak adalah future baru dengan salinan `UserContext`
  (rax = 0), tanpa perlu trik stack kernel.
- **Kode yang memang harus sinkron dalam waktu lama** (misalnya inisialisasi
  hardware tertentu). Untuk ini disediakan thread kernel stackful sebagai jalan
  keluar (`spawn_blocking`), dalam jumlah sedikit dan dipantau.

## 5. Struktur repositori

```
krypton/
├── Cargo.toml              # workspace
├── rust-toolchain.toml     # versi Rust stable yang dipin
├── LICENSE                 # MIT
├── kernel/                 # crate biner: entry, init, perakitan subsistem
├── crates/
│   ├── acpi/               # parser tabel ACPI (RSDP, XSDT, MADT, HPET; bisa diuji di host)
│   ├── kasync/             # executor, waker, timer, primitif sync (bisa diuji di host)
│   ├── arch/               # HAL; x86_64 dulu (GDT/IDT, APIC, trap, paging, entry syscall)
│   ├── console/            # konsol teks di atas framebuffer (bisa diuji di host)
│   ├── mm/                 # frame allocator, page table, VMA, heap, COW
│   ├── task/               # proses, thread, sinyal, kredensial
│   ├── syscall/            # ABI Linux: tabel dan implementasi syscall
│   ├── vfs/                # inode, dentry, file, mount, tabel fd
│   ├── fs/                 # tmpfs, ext2, procfs, devfs, initramfs
│   ├── block/              # lapisan block async, page cache
│   ├── net/                # socket, smoltcp, unix socket
│   ├── drivers/            # pci, serial, virtio, nvme, ahci, e1000, ps2, fb
│   └── ktest/              # framework tes di dalam kernel
├── userland/               # program uji, init, pembuat initramfs
├── xtask/                  # cargo xtask build | run | test | image | gdb
└── docs/
    ├── design/             # dokumen desain
    └── adr/                # catatan keputusan arsitektur
```

Prinsip: crate yang berisi logika murni (kasync, algoritma mm, parser
ELF/ext2/cpio) harus bisa dikompilasi dengan `std` di host, supaya bisa diuji
dengan `cargo test`, Miri, dan loom.

## 6. Milestone

Setiap milestone dirilis sebagai tag `v0.x.0`. Sebuah milestone baru dianggap
selesai jika kriteria selesainya lulus secara otomatis di CI.

### M0: Fondasi (v0.0.x)

**Cakupan:** workspace; `xtask` (membuat image ISO/disk, menjalankan QEMU,
menyambungkan GDB); boot lewat Limine ke `kmain`; log lewat serial; panic
handler; CI (fmt, clippy `-D warnings`, tes host, boot test di QEMU,
cargo-deny); LICENSE, README, CONTRIBUTING.

**Selesai jika:** `cargo xtask run` menampilkan log boot di QEMU (UEFI dan
BIOS), CI hijau, dan tes QEMU keluar dengan kode sukses lewat `isa-debug-exit`.

### v0.1: CPU dan memori

**Progres:** GDT, TSS (dengan stack IST untuk double fault, NMI, dan machine
check), IDT, stub trap, dan handler exception dengan dump register sudah
selesai dan diuji. Frame allocator buddy dan paging 4 level juga selesai:
kernel memakai page table sendiri dengan direct map untuk RAM, izin terpisah
per section (text tidak bisa ditulis, data tidak bisa dieksekusi), dan guard
page di bawah setiap stack sehingga stack overflow dilaporkan dengan jelas.
Kernel heap (slab di atas buddy) sudah aktif untuk `Box`, `Vec`, dan
`String`, dengan deteksi free ganda dan use-after-free; tes stres allocator
lulus di host dan di kernel. Tabel ACPI (MADT, HPET) dibaca oleh crate
`acpi` yang diuji di host; PIC dimatikan, local APIC (x2APIC atau xAPIC) dan
I/O APIC aktif, dan IRQ perangkat terbukti sampai ke CPU lewat I/O APIC.
Timer local APIC dan TSC dikalibrasi terhadap HPET (cadangan: PIT), lalu
timer berdetak 1000 Hz dan menjadi dasar jam monoton serta cap waktu log.
`SpinLock` kini mematikan interrupt selama dipegang. Konsol framebuffer
(font Spleen 8x16, memori layar dipetakan write-combining lewat PAT)
menampilkan log berwarna dan pesan panic di layar. **Semua cakupan dan
kriteria v0.1 sudah terpenuhi.** Berikutnya: v0.2.

**Cakupan:** GDT, TSS, IDT, dan stub trap (asm); exception handler dengan dump
register; physical frame allocator (buddy); paging 4 level dengan higher-half
dan direct map; kernel heap (slab di atas buddy); ACPI (MADT, HPET); Local APIC
dan IOAPIC; kalibrasi timer (TSC/HPET); konsol framebuffer sederhana.

**Selesai jika:** tes stres allocator lulus (di host dan di kernel), page fault
kernel menghasilkan laporan yang jelas, dan interrupt timer berjalan stabil.

### v0.2: Inti async ⭐

**Progres:** crate `kasync` sudah berisi task (satu alokasi per task),
executor dengan inbox lock-free dan antrean lokal per gelombang, timer wheel
hierarkis, `sleep`/`sleep_until`/`timeout`, `yield_now`, `join`/`select`,
budget kooperatif, watchdog poll lambat, `IrqSignal` dari interrupt ke task,
dan task dump. Kernel menjalankan semua pekerjaan di executor dan tidur
dengan `hlt` saat tidak ada yang siap. Ketiga kriteria selesai sudah
terpenuhi: 100.000 task berjalan bersamaan, tes loom untuk state task, run
queue, dan `AtomicWaker` lulus di host (loom sempat menemukan bug wake yang
hilang), dan latensi wake dari IRQ tercatat sebagai baseline di
[`docs/design/async-model.md`](docs/design/async-model.md). Primitif sync
async (`Mutex`, `RwLock`, `Semaphore`, `WaitQueue`, `Event`, channel MPSC)
sudah ada: FIFO, aman dibatalkan, dan tanpa alokasi per penantian. **Semua
cakupan dan kriteria v0.2 sudah terpenuhi.** Berikutnya: v0.3.

**Cakupan:** `kasync` (task, waker, executor single-core, timer wheel, `sleep`,
`yield_now`, `select`/`join`, budget kooperatif); primitif sync async; jalur
dari IRQ ke `wake()`; alat debug "task dump" (daftar task beserta lokasi
`.await` terakhirnya); dokumen `docs/design/async-model.md`.

**Selesai jika:** 100.000 task kernel bisa berjalan bersamaan, tes loom untuk
waker dan run queue lulus di host, dan latensi wake dari IRQ sudah diukur serta
dicatat sebagai baseline.

### v0.3: User mode dan proses

**Progres:** fondasi user mode sudah jalan
([`docs/design/user-mode.md`](docs/design/user-mode.md)):
- entry `syscall`/`sysret` dengan fallback `iretq`, data per CPU lewat GS,
  dan state SSE per thread;
- `UserContext::enter_user()`, sehingga thread user menjadi task kasync;
- address space per proses yang berbagi separuh atas dengan kernel, dengan
  `copy_from_user`/`copy_to_user` lewat page table proses;
- SMEP dan SMAP aktif;
- parser ELF64 dan cpio newc yang diuji di host, dan initramfs dari modul
  Limine;
- syscall `write`, `getpid`, `sched_yield`, `exit`, dan `exit_group`.

Program yang fault dibunuh tanpa menjatuhkan kernel, dan program yang
berputar tanpa henti di-preempt oleh timer.

Loader kini mendukung static-pie dan stack awal lengkap (argv, envp, auxv),
address space mencatat VMA (`brk`, `mmap` anonim, `munmap`, `mprotect`,
`madvise`), dan syscall untuk TLS, sinyal (pengaturan), `poll`, `writev`,
`clock_gettime`, serta `getrandom` sudah ada. **Kriteria pertama v0.3
tercapai:** hello world Rust std yang di-link statis dengan musl berjalan
tanpa modifikasi.

Sesudahnya: `fork` dengan copy-on-write (refcount per frame), demand paging
(stack 8 MiB, heap, dan `mmap` diberi frame saat pertama disentuh),
`execve`, `wait4` dengan pohon proses (zombie, anak yatim pindah ke init),
`kill`, process group dan session. Sebagian TTY dari v0.6 dimajukan karena
shell butuh input: konsol serial dengan line discipline (mode kanonik dan
raw, echo, `termios`), foreground process group, dan `^C`.

Terakhir, sebagian v0.4 dimajukan dalam bentuk minimal: pohon file
hanya-baca yang dibangun dari initramfs (crate `vfs`: direktori, file,
symlink, dan perangkat karakter `/dev/console`, `/dev/tty`, `/dev/null`,
`/dev/zero`), tabel fd per proses, cwd, dan syscall `openat`, keluarga
`stat`, `getdents64`, `lseek`, `dup*`, `chdir`/`getcwd`, `readlink`, serta
`access`. Busybox 1.38 dibangun dari source (statis, musl) oleh `xtask`, dan
`sh` miliknya menjadi init. **Kriteria kedua v0.3 tercapai:** `sh` dari
busybox statis menampilkan prompt dari initramfs dan menjalankan applet
serta program lain di `/bin`. **Semua kriteria v0.3 sudah terpenuhi.**
Berikutnya: v0.4.

**Cakupan:** entry `syscall`/`sysret` (dengan fallback ke `iretq` untuk RIP
non-kanonik); `UserContext::enter_user()`; address space per proses; ELF loader
statis beserta auxv (`AT_PHDR`, `AT_ENTRY`, `AT_RANDOM`, dan lainnya);
initramfs (cpio newc); syscall awal: `read`, `write`, `writev`, `exit`,
`exit_group`, `brk`, `mmap`/`munmap` anonim, `arch_prctl`, `set_tid_address`,
`getpid`, `clone` (fork), `execve`, `wait4`; copy-on-write; page fault user
ditangani secara async.

**Selesai jika:** binary musl statis "hello world" berjalan tanpa modifikasi,
dan `sh` dari busybox statis menampilkan prompt dari initramfs.

### v0.4: VFS dan file

**Cakupan:** VFS (inode, dentry cache, tabel mount, file, tabel fd) dengan trait
async; tmpfs; devfs (`/dev/null`, `/dev/zero`, `/dev/console`, `/dev/urandom`);
procfs dasar; pipe; `openat`, `close`, `getdents64`, `stat`/`fstat`/`newfstatat`,
`lseek`, `dup`/`dup3`, `fcntl`, `ioctl` dasar, `chdir`/`getcwd`, `pipe2`,
`poll`/`ppoll`.

**Selesai jika:** shell busybox interaktif lewat serial bisa menjalankan `ls`,
`cat`, `echo`, `mkdir`, redirect, dan pipeline (`ls | grep x`).

**Progres:** sebelum v0.4, sebagian TTY dari v0.6 dimajukan lagi supaya
Krypton bisa dicoba di komputer sungguhan: keyboard PS/2 (i8042, terjemahan
seperti konsol Linux, lampu lock), konsol framebuffer sebagai terminal
ANSI/VT100 dengan kursor, dan ukuran terminal (`TIOCGWINSZ`/`TIOCSWINSZ`).
Mesin tanpa port serial kini cukup memakai layar dan keyboard.

**Titik awal:** v0.3 sudah punya tabel fd, cwd, dan syscall file di atas
pohon hanya-baca dari initramfs. Pohon itu akan diganti VFS sungguhan
(inode, dentry, mount) dengan initramfs yang diekstrak ke tmpfs, sehingga
file bisa dibuat dan ditulis.

### v0.5: SMP dan scheduler

**Cakupan:** menyalakan AP (lewat fitur MP dari Limine); mengambil kembali
memori bootloader-reclaimable setelah semua AP pindah ke GDT, IDT, stack, dan
page table milik kernel (sebelum itu AP masih diparkir Limine di memori
tersebut); executor per CPU dengan
work stealing; IPI; TLB shootdown; preemption user lewat timer; time slice dan
prioritas (`nice`); afinitas CPU dasar; `sched_yield`, `nanosleep`,
`clock_gettime`; pemeriksa urutan lock (mirip lockdep) di build debug.

**Selesai jika:** tes stres 24 jam di QEMU `-smp 8` berjalan tanpa deadlock atau
panic, dan throughput terukur naik saat jumlah CPU bertambah dari 1 ke 4.

### v0.6: Thread, sinyal, dan TTY

**Cakupan:** thread (`clone` dengan `CLONE_VM | CLONE_THREAD | ...`); TLS;
`futex` (wait/wake dengan timeout); sinyal lengkap (`rt_sigaction`,
`rt_sigprocmask`, `rt_sigreturn`, `kill`, `tgkill`, `sigaltstack`);
`EINTR`/`SA_RESTART` lewat pembatalan future; process group dan session; TTY
dengan line discipline; pty (`/dev/ptmx`); `setsid`, `setpgid`, dan ioctl termios.

**Selesai jika:** bash berjalan dengan job control (Ctrl-C, Ctrl-Z, `fg`/`bg`),
dan program multithread musl (pthread) lulus tes.

### v0.7: Storage

**Cakupan:** enumerasi PCI/PCIe (ECAM lewat MCFG); MSI/MSI-X; virtio-blk, NVMe,
AHCI; lapisan block async (antrean request, penggabungan sederhana); page cache
dan writeback; GPT/MBR; ext2 baca-tulis; `mmap` berbasis file; `fsync`/`sync`;
`mount`/`umount`, `rename`, `link`/`unlink`, `symlink`, `truncate`.

**Selesai jika:** root filesystem ext2 di-mount dari disk, `e2fsck` di host
melaporkan bersih setelah tes stres tulis, dan data tetap ada setelah reboot.

### v0.8: Jaringan

**Cakupan:** virtio-net, e1000/e1000e; integrasi smoltcp secara async; socket
(`socket`, `bind`, `listen`, `accept4`, `connect`, `sendto`/`recvfrom`,
`sendmsg`/`recvmsg`, `setsockopt`, `shutdown`); TCP, UDP, loopback; `AF_UNIX`
(stream dan datagram, termasuk pengiriman fd); `epoll`, `eventfd`, `timerfd`;
DHCP (klien di userland).

**Selesai jika:** `curl` statis bisa mengunduh dari internet lewat jaringan user
QEMU, server HTTP yang berjalan di Krypton bisa diakses dari host, dan
throughput jaringan sudah diukur.

### v0.9: Userland lengkap dan hardening

**Cakupan:** ELF dinamis (`PT_INTERP`, ld-musl; glibc sebagai target sekunder);
vDSO (`clock_gettime` cepat); uid/gid dan izin file; `rlimit`; OOM killer
sederhana; ASLR, NX, SMEP/SMAP, guard page; `/proc` yang lebih lengkap
(`/proc/self`, `maps`, `meminfo`, `cpuinfo`); `/sys` minimal; init (busybox init
atau `kinit`); boot di minimal 2 mesin fisik referensi.

**Selesai jika:** rootfs Alpine minimal boot sampai prompt login, dan subset LTP
yang sudah ditetapkan lulus minimal 90%.

### v1.0: Stabilisasi dan rilis

**Cakupan:** feature freeze; fuzzing syscall (mengadaptasi syzkaller atau
fuzzer sendiri) dan fuzzing parser di host (`cargo fuzz`); stress test 72 jam;
benchmark melawan Linux di konfigurasi QEMU yang sama (latensi syscall, context
switch, throughput pipe, memori per thread yang sedang menunggu); audit
`unsafe`; dokumentasi lengkap (arsitektur, panduan porting, daftar syscall yang
didukung); proses rilis dan SECURITY.md.

## 7. Kriteria rilis 1.0

- [ ] Boot di QEMU (q35, UEFI dan BIOS) dan di minimal 2 mesin fisik x86_64
      referensi (satu Intel, satu AMD).
- [ ] SMP diuji sampai 16 CPU.
- [ ] Menjalankan tanpa modifikasi: busybox, bash, vim, curl, tcc, dan Python 3
      (build musl).
- [ ] Alpine minirootfs boot sampai login, dan `apk add` berhasil memasang paket.
- [ ] Root filesystem ext2 yang persisten di virtio-blk dan NVMe.
- [ ] TCP/IP dengan DHCP, bisa menjadi klien maupun server.
- [ ] Subset LTP yang ditetapkan lulus minimal 95%.
- [ ] Fuzzing berjalan terus, dan tidak ada crash prioritas tinggi yang masih terbuka.
- [ ] Stress test 72 jam tanpa panic dan tanpa kebocoran memori.
- [ ] Benchmark dipublikasikan, termasuk perbandingan memori per thread yang
      sedang menunggu antara Krypton dan Linux.
- [ ] Setiap blok `unsafe` punya komentar `// SAFETY:`, dan dokumentasi
      arsitektur lengkap.

## 8. Di luar cakupan 1.0

- GUI dan akselerasi GPU (yang ada hanya konsol framebuffer), audio, Wi-Fi, Bluetooth.
- USB. xHCI dan keyboard HID menjadi *stretch goal*; jika tidak sempat, masuk 1.1.
- Port aarch64 dan riscv64 (1.x). Lapisan HAL sudah disiapkan sejak awal.
- Modul kernel yang dimuat saat runtime.
- Namespace dan cgroup (kontainer), swap, penulisan ext4, KVM.
- Kompatibilitas dengan driver Linux. Ini tidak akan pernah menjadi tujuan,
  karena bahasa dan lisensinya berbeda.

## 9. Praktik engineering

### Kode

- `#![deny(unsafe_op_in_unsafe_fn)]` dan clippy `undocumented_unsafe_blocks`,
  sehingga setiap blok `unsafe` wajib punya komentar `// SAFETY:`.
- `unsafe` dikumpulkan di `arch`, `mm`, dan driver. Subsistem lain (vfs, fs,
  net, syscall) sebisa mungkin memakai `#![forbid(unsafe_code)]`.
- Batas user/kernel punya tipe sendiri (`UserPtr<T>`, `UserSlice`), dan memori
  user tidak pernah di-dereference langsung.
- Error memakai `Errno` Linux sejak awal.

### Pengujian (berlapis)

1. Unit test di host (`cargo test`) untuk crate logika murni, Miri untuk
   struktur data `unsafe`, dan loom untuk konkurensi di `kasync`.
2. Tes di dalam kernel (`ktest`) yang dijalankan di QEMU. Hasilnya dikirim lewat
   serial, dan QEMU keluar lewat `isa-debug-exit`.
3. Tes userland: suite sendiri ditambah subset LTP. LTP dijalankan sebagai
   program eksternal, sehingga kode GPL tidak masuk ke repo kernel.
4. Fuzzing: `cargo fuzz` untuk parser (ELF, ext2, cpio, paket jaringan) dan
   fuzzing syscall di QEMU.
5. Stres dan benchmark terjadwal (CI nightly).

### Proses

- Setiap milestone dirilis sebagai tag, lengkap dengan changelog.
- Keputusan besar dicatat sebagai ADR.
- Perubahan pada `kasync` atau jalur trap wajib menyertakan benchmark sebelum
  dan sesudah.
- CONTRIBUTING dan CODE_OF_CONDUCT ada sejak M0, dan SECURITY.md ada sebelum 1.0.

## 10. Risiko utama

| Risiko | Dampak | Mitigasi |
|---|---|---|
| Cakupan membengkak dan burnout (risiko terbesar proyek kernel) | Proyek berhenti | Milestone kecil dengan kriteria selesai yang jelas, non-goal yang tertulis, rilis rutin |
| Kode kernel kooperatif menyebabkan latensi atau task kelaparan | Sistem terasa macet | Budget kooperatif, watchdog, metrik waktu poll per task |
| Future membengkak | Boros memori, dan keunggulan async hilang | Batas ukuran di CI, `Box` selektif, benchmark sejak v0.2 |
| Spinlock dipegang melewati `.await` | Hang | Guard `!Send`, lint clippy, pemeriksa urutan lock |
| Bug pembatalan (`EINTR`) | State kernel rusak | Aturan cancellation-safety, tes khusus sinyal |
| Semantik ABI Linux penuh keanehan | Program gagal dengan cara yang halus | Tes diferensial terhadap Linux, LTP |
| Dukungan hardware nyata | Tidak boot di mesin pengguna | Daftar mesin referensi yang kecil, virtio lebih dulu |
| Debugging async | Bug sulit dilacak | Task dump, async backtrace, skrip GDB, log terstruktur |

## 11. Langkah pertama

1. `git init`, workspace, `rust-toolchain.toml`, LICENSE MIT, README.
2. `xtask` yang membangun kernel, membuat image ISO Limine, dan menjalankan QEMU
   (dengan opsi `--gdb`).
3. Boot ke `kmain`, serial 16550, backend untuk crate `log`, panic handler.
4. CI di GitHub Actions: fmt, clippy, tes host, boot test di QEMU, cargo-deny.
5. Draf `docs/design/async-model.md` (versi lengkap dari §4), ditulis sebelum
   mulai mengerjakan `kasync`.

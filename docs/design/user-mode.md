# User mode di Krypton

Dokumen ini menjelaskan bagaimana kernel menjalankan program di ring 3 dan
kembali saat program melakukan trap. Konteksnya ada di
[model async](async-model.md): thread pengguna adalah future, dan kernel
tidak punya stack per thread.

## `enter_user`: fungsi yang kembali saat trap

Inti mekanismenya satu fungsi di `crates/arch` (`x86_64/user.rs`):

```rust
let trap = ctx.enter_user();   // jalan di ring 3 sampai ada trap
match trap {
    Trap::Syscall => { /* nomor dan argumen ada di ctx */ }
    Trap::PageFault { address, error } => { /* ... */ }
    Trap::Interrupt(vector) => { /* handler interrupt sudah berjalan */ }
    Trap::Exception { vector, .. } => { /* #GP, #UD, ... */ }
}
```

Dari sisi Rust, `enter_user` hanyalah pemanggilan fungsi yang lama. Di
baliknya:

1. `arch_enter_user` menyimpan register callee-saved kernel di stack, lalu
   mencatat RSP itu di data per CPU (`kernel_rsp`) dan di `TSS.rsp0`.
   Setelah itu register user dimuat dan CPU masuk ring 3 dengan `sysretq`
   atau `iretq`.
2. **Syscall** masuk ke `arch_syscall_entry`. Stub itu pindah ke
   `kernel_rsp`, menyimpan register user ke `UserContext`, lalu kembali ke
   kernel lewat `arch_return_to_kernel`.
3. **Interrupt dan exception** dari ring 3 memakai stack di `TSS.rsp0`, tepat
   di bawah frame yang disimpan. Stub trap biasa menyimpan register,
   `save_trap` menyalinnya ke `UserContext`, handler kernel dijalankan
   (hanya untuk interrupt), lalu kembali ke kernel dengan cara yang sama.
4. `arch_return_to_kernel` memulihkan register callee-saved, sehingga
   `enter_user` "kembali" dengan `Trap` yang sesuai.

Karena itu satu stack kernel per CPU cukup. Selama program user berjalan,
kernel tidak punya state di stack selain frame `enter_user` itu.

### `sysret` atau `iretq`

`sysret` lebih cepat, tetapi menimpa RCX dan R11. Ia hanya dipakai jika state
user datang dari `syscall` (register itu memang sudah dikorbankan ABI
syscall). State dari interrupt atau exception selalu kembali lewat `iretq`.
RIP atau RSP di luar ruang user tidak pernah dimuat: `sysret`/`iretq` ke
alamat seperti itu memicu #GP di ring 0, jadi `enter_user` langsung
melaporkannya sebagai #GP milik program.

### GS dan data per CPU

Saat kernel berjalan, GS base menunjuk ke `CpuLocal`. Setiap peralihan ring
diapit `swapgs`, sehingga program user melihat GS base miliknya sendiri. Stub
trap memeriksa RPL di CS yang disimpan CPU untuk tahu apakah perlu `swapgs`.

### Register segmen

`iretq` ke ring 3 mengosongkan DS/ES, dan interrupt dari ring 3 memuat SS
kosong. `arch_return_to_kernel` memuat ulang DS, ES, dan SS dengan segmen data
kernel. Tanpa itu, `sysret` berikutnya di CPU AMD meninggalkan atribut SS yang
tidak sah.

### SSE

Program user memakai SSE (musl memakainya untuk `memcpy` dan floating
point). Kernel dikompilasi soft-float dan tidak pernah menyentuh register
SSE, jadi `enter_user` cukup menjalankan `fxrstor64` sebelum masuk dan
`fxsave64` setelah kembali. Tes `fpu` menjalankan dua proses yang mengisi
`xmm0` dengan pola berbeda lalu terus mengalah, untuk membuktikan state SSE
tidak bocor antar proses.

## Thread user sebagai task

Setiap thread user adalah task kasync (`process::run_user_thread`):

```rust
loop {
    if let Some(signal) = process.killed_by() { break; }
    space.activate();
    match ctx.enter_user() {
        Trap::Syscall => syscall::dispatch(&process, &mut space, &mut ctx).await,
        Trap::Interrupt(_) => resched = true,
        Trap::PageFault { address, .. } => space.resolve_fault(address, access)?, // gagal: SIGSEGV
        Trap::Exception { .. } => break, // dibunuh
    }
    if resched || time::ticks() != slice_start {
        yield_now().await;   // need_resched
    }
}
```

Syscall yang perlu menunggu cukup `.await`, dan task lain berjalan selama
itu. Preemption datang dari interrupt timer. Interrupt saat program berjalan
mengembalikan `Trap::Interrupt`. Detak timer yang datang saat kernel sedang
menangani syscall terlihat lewat `time::ticks()`. Keduanya membuat thread
mengalah paling lambat setiap milidetik.

## Address space

Setiap proses punya PML4 sendiri. Separuh bawah (0 sampai
`0x0000_7fff_ffff_ffff`) milik proses. Separuh atas berbagi tabel dengan page
table kernel: semua entri PML4 kernel dialokasikan saat boot, jadi pemetaan
kernel yang dibuat kemudian otomatis terlihat di semua proses.

Kernel **tidak pernah** mengakses memori user lewat alamat virtual user.
`copy_from_user` dan `copy_to_user` menerjemahkan alamat lewat page table
proses itu, lalu menyalin lewat direct map. Akibatnya:

- akses tetap benar walaupun CR3 sedang memuat address space proses lain
  (task proses lain bisa berjalan di antara dua `.await`);
- pointer yang tidak sah menghasilkan `EFAULT`, bukan page fault di kernel;
- SMEP dan SMAP bisa dinyalakan tanpa biaya.

Saat proses selesai, `AddressSpace` membebaskan semua halaman dan page table
separuh bawah. Tes `hello`, `musl-hello`, `fork`, `stack`, dan shell
memeriksa tidak ada frame yang bocor.

### Wilayah memori

Address space mencatat wilayah (VMA) yang dipakai program: image, stack,
heap `brk`, dan pemetaan `mmap` anonim. Tata letaknya:

| Alamat | Isi |
|---|---|
| `0x40_0000` | executable biasa (`ET_EXEC`) |
| `0x5555_5540_0000` | executable static-pie (`ET_DYN`), seperti `ELF_ET_DYN_BASE` di Linux |
| setelah image | heap `brk`, tumbuh ke atas |
| di bawah stack | `mmap`, dicari dari atas ke bawah, dengan jarak 1 MiB dari stack |
| `0x7fff_ffff_f000` | ujung atas stack (8 MiB) |

### Demand paging dan copy-on-write

Membuat wilayah tidak memberi frame apa pun. Halaman diberi frame berisi nol
saat pertama kali disentuh (`AddressSpace::resolve_fault`), jadi stack 8 MiB,
heap, dan reservasi `mmap` yang besar hanya memakan memori sebanyak yang
dipakai. Akses di luar wilayah, atau yang tidak diizinkan wilayahnya,
menghasilkan SIGSEGV. `copy_from_user` dan `copy_to_user` menyelesaikan fault
dengan cara yang sama, seolah program sendiri yang menyentuh halaman itu.

Setiap frame halaman user punya refcount atomik (tabelnya disimpan di samping
metadata buddy allocator). `fork` tidak menyalin isi memori: kedua proses
memetakan frame yang sama tanpa izin tulis, dan refcount naik. Tulisan
pertama memicu fault: jika frame masih dipakai proses lain, isinya disalin ke
frame baru; jika proses ini pemilik terakhir, izin tulis cukup dikembalikan.

Halaman yang di-`mprotect` menjadi `PROT_NONE` tetap dipetakan tanpa bit
USER: isinya terjaga, dan user maupun `copy_*_user` tidak bisa
menyentuhnya. `MADV_DONTNEED` membuang halaman anonim, jadi akses berikutnya
melihat nol, seperti yang dijanjikan Linux.

Page fault diselesaikan langsung, tanpa `.await`, karena belum ada yang
perlu ditunggu: semua halaman anonim. Begitu ada pemetaan file (v0.4),
fault yang perlu membaca dari disk menjadi `.await` di loop yang sama.

## Proses

Setiap proses punya pid, induk, daftar anak, process group, dan session.
`fork` membuat proses dan task baru dengan address space copy-on-write dan
`UserContext` yang sama, kecuali RAX = 0. Tabel fd dan cwd ikut disalin.
`execve` mencari program lewat sistem file (path relatif dihitung dari cwd)
dan membangun address space baru dari ELF-nya; jika berhasil, address space
dan register lama diganti, fd dengan `FD_CLOEXEC` ditutup, dan pengaturan
sinyal kembali ke bawaan kecuali yang diabaikan.

Proses yang selesai menjadi zombie sampai induknya memanggil `wait4`, yang
mengembalikan status dengan encoding Linux (`WIFEXITED`, `WIFSIGNALED`).
Memori proses sudah dibebaskan sebelum induk diberi tahu. Anak dari proses
yang selesai pindah ke init (pid 1). Penantian `wait4` dibatalkan dengan
`EINTR` jika prosesnya dihentikan sinyal, lewat `select` antara penantian
dan event `killed` milik proses.

Sinyal baru dikirim dalam bentuk sederhana: aksi bawaan (menghentikan
proses, atau diabaikan untuk SIGCHLD, SIGCONT, sinyal stop, SIGURG, dan
SIGWINCH) dan `SIG_IGN` dihormati, sedangkan handler buatan program menunggu
v0.6. Sinyal yang menghentikan proses membatalkan penantiannya dan berlaku
paling lambat pada detak timer berikutnya.

## Terminal

Konsol adalah satu terminal dengan dua pasang ujung: layar (konsol
framebuffer) dengan keyboard PS/2, dan port serial COM1. Input dari keduanya
digabung, dan output tampil di keduanya. Mesin tanpa port serial (banyak PC
modern) cukup memakai layar dan keyboard; di QEMU, serial adalah terminal
tempat `cargo xtask run` dijalankan.

Input mengikuti model top-half/bottom-half. Handler IRQ 4 (serial) hanya
menyalin byte dari UART ke ring buffer berukuran tetap lalu menyalakan
`IrqSignal`; task input memproses byte itu lewat line discipline (crate
`tty`), menampilkan gema, mengirim sinyal, dan membangunkan pembaca.
Keyboard punya jalur yang sama dengan langkah tambahan: handler IRQ 1
menyalin scancode dari controller i8042, lalu task keyboard
menerjemahkannya (crate `keyboard`) dan menyerahkan hasilnya ke task input.

Terjemahan keyboard mengikuti keymap US bawaan konsol Linux, sehingga
program melihat byte yang sama seperti di Linux: Enter mengirim `\r`,
Backspace mengirim DEL, Ctrl membentuk kode kontrol (`^C` = 0x03), Alt
memberi awalan ESC, dan panah, Home/End, Insert/Delete, Page Up/Down, serta
F1–F12 mengirim escape VT. Caps Lock, Num Lock (keypad), dan Scroll Lock
menyalakan lampu keyboard; protokol lampunya (`0xED`, dijawab `0xFA`)
berjalan di task keyboard tanpa menunggu. Firmware PC biasanya
mengemulasikan keyboard USB sebagai PS/2, dan keyboard internal laptop
umumnya tersambung lewat i8042, jadi jalur ini mencakup sebagian besar
mesin.

Konsol framebuffer juga berperan sebagai terminal: ia mengurai escape
ANSI/VT100 yang dipakai program seperti `ash`, `ls --color`, dan `clear`
(gerak kursor, hapus layar dan baris, sisip dan hapus karakter atau baris,
wilayah scroll, warna SGR 16, 256, dan 24 bit), menampilkan kursor garis
bawah, dan menampilkan karakter UTF-8 di luar ASCII sebagai karakter
pengganti. Log kernel memakai warnanya sendiri tanpa mengubah warna milik
program.

Ukuran terminal (`TIOCGWINSZ`) diambil dari ukuran konsol layar, atau 80x25
tanpa layar. `TIOCSWINSZ` (misalnya `stty cols 100 rows 30`) mengubahnya dan
mengirim SIGWINCH ke foreground process group. Terminal di ujung serial bisa
berbeda ukuran dengan layar; `stty` dipakai untuk menyesuaikannya.

Line discipline meniru `n_tty` Linux: mode kanonik (satu baris per `read`,
penyuntingan dengan `ERASE`, `WERASE`, `KILL`, akhir file dengan `^D`) dan
mode raw (`VMIN`), gema dengan `ECHOCTL`, konversi `ICRNL` dan `ONLCR`, serta
`^C`, `^\`, `^Z` yang dikirim sebagai SIGINT, SIGQUIT, dan SIGTSTP ke
foreground process group. Program mengaturnya dengan `ioctl` termios
(`TCGETS`, `TCSETS*`) dan memindah foreground dengan `TIOCSPGRP`, jadi shell
bisa menjalankan perintah di process group sendiri dan `^C` hanya
menghentikan perintah itu.

## Sistem file

Untuk v0.3 sistem filenya sengaja minimal: pohon hanya-baca di memori yang
dibangun sekali saat boot dari arsip initramfs (crate `vfs`). Node-nya
berupa direktori, file biasa (isinya menunjuk langsung ke data arsip, tanpa
salinan), symlink, dan perangkat karakter. VFS sungguhan dengan inode,
dentry, mount, dan tmpfs menyusul di v0.4.

Resolusi path mengikuti Unix: `.` dan `..`, symlink di tengah path selalu
diikuti (target relatif dihitung dari direktori symlink itu), paling banyak
40 symlink (`ELOOP`), garis miring di akhir memaksa direktori (`ENOTDIR`),
serta batas `PATH_MAX` dan `NAME_MAX` (`ENAMETOOLONG`). Hasilnya selalu path
kanonik, jadi cwd cukup disimpan sebagai string: setelah `chdir /usr/bin`
(symlink ke `/bin`), `getcwd` mengembalikan `/bin`.

Setiap proses punya tabel fd. Slotnya menunjuk *open file description*
bersama (`Arc<File>`) yang memegang offset dan flag status, jadi offset
dibagi oleh `dup` dan `fork`, seperti di Linux; `FD_CLOEXEC` milik slotnya
sendiri. Proses dari kernel mendapat `/dev/console` di fd 0–2.

Perangkat karakter dipetakan ke driver menurut nomor major/minor Linux:

| Node | Nomor | Driver |
|---|---|---|
| `/dev/console` | 5,1 | terminal serial |
| `/dev/tty` | 5,0 | terminal serial (belum per proses) |
| `/dev/null` | 1,3 | membuang tulisan, `read` mengembalikan 0 |
| `/dev/zero` | 1,5 | `read` mengisi nol |

Karena semua proses berjalan sebagai root, hanya sifat sistem file yang
diperiksa: membuat atau membuka file untuk ditulis menghasilkan `EROFS`, dan
`execve` serta `access(X_OK)` butuh salah satu bit eksekusi.

## Syscall

ABI syscall Linux x86_64: nomor di RAX, argumen di RDI, RSI, RDX, R10, R8,
R9, hasil di RAX (-1 sampai -4095 berarti `-errno`). Syscall lain
mengembalikan `ENOSYS`.

| Kelompok | Syscall |
|---|---|
| I/O | `read`, `write`, `readv`, `writev`, `pread64`, `pwrite64`, `lseek`, `close`, `dup`, `dup2`, `dup3`, `fcntl` (`F_DUPFD*`, `F_GETFD`/`F_SETFD`, `F_GETFL`/`F_SETFL`), `poll`, `ppoll`, `ioctl` terminal (`TCGETS`, `TCSETS*`, `TIOCGWINSZ`, `TIOCGPGRP`, `TIOCSPGRP`, `TIOCSCTTY`, `FIONREAD`) |
| Sistem file | `open`, `openat`, `stat`, `fstat`, `lstat`, `newfstatat`, `getdents64`, `getcwd`, `chdir`, `fchdir`, `readlink`, `readlinkat`, `access`, `faccessat`, `faccessat2`, `umask` |
| Memori | `brk`, `mmap` (anonim), `munmap`, `mprotect`, `madvise` |
| Sinyal | `rt_sigaction`, `rt_sigprocmask`, `sigaltstack`: pengaturan disimpan; `kill`, `tkill`, `tgkill` dengan aksi bawaan dan `SIG_IGN` |
| Proses | `fork`, `vfork` (dijalankan sebagai `fork`), `clone` (hanya bentuk `fork`), `execve`, `wait4`, `exit`, `exit_group`, `getpid`, `getppid`, `setpgid`, `getpgid`, `getpgrp`, `setsid`, `getsid` |
| Thread | `arch_prctl` (FS/GS untuk TLS), `set_tid_address`, `gettid`, `getuid` dan kawan-kawan, `sched_yield` |
| Waktu | `clock_gettime`, `nanosleep`, `clock_nanosleep` (relatif dan `TIMER_ABSTIME`) |
| Lain-lain | `uname`, `getrandom` |

Daftar ini dipilih dari jalur startup musl dan std Rust. musl menyiapkan TLS
dengan `arch_prctl` dan `set_tid_address`; std Rust memeriksa fd standar
dengan `poll`, memasang handler SIGPIPE dan SIGSEGV dengan `rt_sigaction`, dan
menyiapkan stack alternatif dengan `mmap`, `mprotect`, dan `sigaltstack`.
Sebagian jalur itu berakhir dengan `abort()` jika syscall gagal, jadi
"`ENOSYS` lalu lanjut" tidak cukup. Kelompok sistem file dan waktu dipilih
dari kebutuhan busybox: `ls` dan `stat` (keluarga `stat`, `getdents64`),
`ash` (`dup2` dan `fcntl` untuk fd terminal, `ppoll` saat menunggu input,
`tkill` saat meneruskan `^C` ke dirinya), dan `sleep`.

`uname` melaporkan `sysname` "Krypton" dan versi kernel sebagai `release`,
bukan menyamar sebagai Linux. musl dan busybox tidak memeriksa nilai itu;
jika kelak ada program yang menuntut versi Linux tertentu, keputusan ini
ditinjau ulang.

## Program dan initramfs

Ada dua workspace program user:

- `userland/`: program uji kecil tanpa libc (`no_std`), dimuat di
  `0x40_0000`, untuk menguji kernel langsung lewat syscall mentah;
- `userland/musl/`: program Linux biasa (Rust std, di-link statis dengan
  musl) yang dibangun tanpa modifikasi apa pun untuk Krypton. Target musl
  Rust menghasilkan static-pie.

Selain itu, busybox 1.38 dibangun dari source: `xtask` mengunduh tarball
yang hash SHA-256-nya dipin, menerapkan konfigurasi di
`userland/busybox/config` di atas `allnoconfig` (lalu memeriksa setiap
opsinya benar-benar aktif), dan mengompilasinya statis dengan `musl-gcc`.

`cargo xtask` mengemas semuanya menjadi initramfs cpio newc (crate `cpio`):
`/bin` berisi program, `busybox`, dan symlink applet (`/bin/sh`, `/bin/ls`,
dan seterusnya, ke `busybox`); `/usr/bin` adalah symlink ke `../bin`; dan
`/dev` berisi node perangkat karakter. Arsip itu dipasang sebagai modul
Limine. Kernel memuat ELF statis dari sistem file dengan crate `elf`. Executable static-pie dimuat di
`0x5555_5540_0000` dan memperbaiki relokasinya sendiri saat mulai, jadi
kernel tidak perlu memproses relokasi.

Stack awal mengikuti ABI System V: `argc`, `argv`, `envp`, lalu auxv berisi
`AT_PHDR`, `AT_PHENT`, `AT_PHNUM`, `AT_PAGESZ`, `AT_BASE`, `AT_ENTRY`,
`AT_UID`/`AT_GID`, `AT_SECURE`, `AT_HWCAP`, `AT_CLKTCK`, `AT_RANDOM` (16 byte
acak), `AT_EXECFN`, dan `AT_PLATFORM`.

Proses pertama (pid 1) dipilih seperti di Linux: kernel mencoba `/init`,
`/sbin/init`, `/etc/init`, `/bin/init`, lalu `/bin/sh`, dan memakai yang
pertama ada. Dengan initramfs bawaan, yang terpilih adalah `sh` dari busybox
(`ash`, dengan penyuntingan baris dan job control).

`minish`, shell mini berbasis Rust std dan musl dari tahap sebelumnya, tetap
ada di `/bin` dan dipakai tes. Ia menjalankan program dengan `fork`,
`execve`, dan `wait4` lewat fungsi musl; `std::process::Command` belum bisa
dipakai karena musl menjalankannya lewat `posix_spawn`, yang membutuhkan
`clone(CLONE_VM | CLONE_VFORK)`.

## Belum ada

- sistem file yang bisa ditulis: membuat file atau direktori, redirect ke
  file, tmpfs, dan mount (v0.4);
- pipe, jadi pipeline shell (`ls | wc`) belum jalan; `ash` melaporkan
  "can't create pipe" (v0.4);
- pemetaan file (`mmap` dengan fd), procfs, dan `/dev/urandom` (v0.4);
- uid/gid dan pemeriksaan izin baca/tulis; semua proses adalah root;
- keyboard USB tanpa emulasi PS/2 dari firmware (xHCI dan HID), layout
  selain US, mouse, beberapa konsol virtual (`Alt+F1`, ...), scrollback, dan
  laporan terminal ke program (misalnya posisi kursor);
- thread (`clone` dengan `CLONE_VM`) dan `posix_spawn` (v0.6);
- handler sinyal buatan program, SIGTTIN/SIGTTOU, dan stop/continue (v0.6).

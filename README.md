# Krypton Kernel

Kernel bergaya Unix yang ditulis dari nol dengan Rust. Krypton menargetkan
kompatibilitas dengan ABI syscall Linux, dan semua jalur yang menunggu di dalam
kernel ditulis dengan `async`/`await`: setiap thread pengguna dijalankan sebagai
sebuah *future*.

> **Status: v0.2 selesai (inti async).** Kernel boot di QEMU lewat
> Limine (BIOS dan UEFI), memuat GDT, TSS, dan IDT sendiri, menangani
> exception dengan dump register, mengelola memori fisik dengan buddy
> allocator, memakai page table sendiri (direct map, izin per section, guard
> page untuk stack), menyediakan heap kernel (slab) untuk `Box`/`Vec`/`String`,
> membaca tabel ACPI, menyalakan APIC, menjalankan timer 1000 Hz yang
> dikalibrasi terhadap HPET, dan menampilkan log di layar lewat konsol
> framebuffer. Sejak v0.2, pekerjaan kernel berjalan sebagai task async di
> executor `kasync` (lihat [model async](docs/design/async-model.md)), dan
> CPU tidur dengan `hlt` saat tidak ada yang siap. Menuju v0.3, kernel sudah
> menjalankan binary Linux biasa (Rust std yang di-link statis dengan musl,
> tanpa modifikasi) dari initramfs di user mode, lengkap dengan `fork`
> copy-on-write, `execve`, `wait4`, dan terminal serial. Setelah boot, shell
> mini (`minish`) menunggu perintah di konsol serial (lihat
> [user mode](docs/design/user-mode.md)). Rencana lengkap menuju v1.0 ada di
> [ROADMAP.md](ROADMAP.md).

## Kebutuhan

- [rustup](https://rustup.rs). Versi Rust dipin di `rust-toolchain.toml` dan
  diunduh otomatis oleh rustup. Krypton memakai Rust **stable**.
- QEMU (`qemu-system-x86_64`), `xorriso`, `git`, `make`, dan compiler C (untuk
  membangun utilitas `limine`).
- OVMF, untuk boot UEFI di QEMU.
- `gdb` (opsional).

```sh
# Fedora
sudo dnf install qemu-system-x86 xorriso edk2-ovmf git make gcc gdb
# Debian / Ubuntu
sudo apt install qemu-system-x86 xorriso ovmf git make gcc gdb
```

Saat pertama kali membuat image, `xtask` mengunduh Limine ke `build/` dan
memverifikasi hash commit-nya.

## Perintah

```sh
cargo xtask run              # boot di QEMU (UEFI)
cargo xtask run --bios       # boot lewat BIOS
cargo xtask run --headless   # tanpa jendela QEMU, hanya output serial
cargo xtask test             # tes host + tes in-kernel di QEMU (BIOS dan UEFI)
cargo xtask check            # rustfmt + clippy untuk host dan kernel
cargo xtask run --gdb        # QEMU menunggu debugger; lalu di terminal lain:
cargo xtask gdb
```

Jalankan `cargo xtask help` untuk semua opsi.

Pada `cargo xtask run`, terminal tempat perintah itu dijalankan menjadi
konsol serial: ketik perintah untuk shell di sana (misalnya `help`, `hello`,
atau `musl-hello a b`). `Ctrl-C` diteruskan ke program yang sedang berjalan;
keluar dari QEMU dengan `Ctrl-A X`.

## Struktur

| Path | Isi |
|---|---|
| `kernel/` | Crate biner kernel: entry point, info boot, logger, driver awal |
| `crates/acpi/` | Parser tabel ACPI (RSDP, XSDT, MADT, HPET); diuji di host |
| `crates/elf/`, `crates/cpio/` | Parser ELF64 dan arsip cpio newc (initramfs); diuji di host |
| `crates/arch/` | Lapisan abstraksi hardware; satu-satunya tempat kode khusus arsitektur |
| `crates/mm/` | Tipe alamat, buddy frame allocator, heap slab, dan stack dengan guard page; diuji di host |
| `crates/console/` | Konsol teks di atas framebuffer, dengan font Spleen 8x16; diuji di host |
| `crates/tty/` | Line discipline terminal (mode kanonik dan raw, echo, `termios` Linux, `^C`); diuji di host |
| `crates/kasync/` | Runtime async kernel: task, executor, timer wheel, `sleep`/`timeout`, primitif sync (`Mutex`, `RwLock`, `Semaphore`, channel, ...), task dump; diuji di host dan dengan loom |
| `crates/ktest/` | Registri tes in-kernel (makro `ktest!`) |
| `userland/` | Program user (ring 3) yang dimasukkan ke initramfs: program uji tanpa libc, dan `userland/musl/` berisi program Linux biasa (Rust std + musl), termasuk shell mini `minish` |
| `xtask/` | Alat build: kernel, image ISO, QEMU, tes |
| `ROADMAP.md` | Visi, desain async, dan milestone menuju v1.0 |

## Lisensi

MIT. Lihat [LICENSE](LICENSE).

Komponen pihak ketiga yang disertakan:

| Komponen | Lokasi | Lisensi |
|---|---|---|
| Font [Spleen](https://github.com/fcambus/spleen) 8x16, versi 2.3.0, oleh Frederic Cambus | `crates/console/src/font.rs` | BSD 2-Clause, lihat [LICENSE-spleen](crates/console/LICENSE-spleen) |

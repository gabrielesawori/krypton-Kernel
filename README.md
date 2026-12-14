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
> CPU tidur dengan `hlt` saat tidak ada yang siap. Sejak v0.3, kernel
> menjalankan binary Linux biasa (Rust std yang di-link statis dengan musl,
> tanpa modifikasi) dari initramfs di user mode, lengkap dengan `fork`
> copy-on-write, `execve`, `wait4`, terminal, dan sistem file hanya-baca di
> atas initramfs. Setelah boot, `sh` dari busybox (dibangun statis dengan
> musl) menunggu perintah di layar (keyboard PS/2) dan di konsol serial,
> jadi Krypton juga bisa dicoba di komputer sungguhan (lihat
> [user mode](docs/design/user-mode.md)). Rencana lengkap menuju v1.0 ada di
> [ROADMAP.md](ROADMAP.md).

## Kebutuhan

- [rustup](https://rustup.rs). Versi Rust dipin di `rust-toolchain.toml` dan
  diunduh otomatis oleh rustup. Krypton memakai Rust **stable**.
- QEMU (`qemu-system-x86_64`), `xorriso`, `git`, `make`, dan compiler C (untuk
  membangun utilitas `limine`).
- `musl-gcc` dengan libc statisnya, `curl`, `tar`, dan `bzip2`, untuk
  membangun busybox. Compiler lain bisa dipilih dengan variabel lingkungan
  `KRYPTON_MUSL_CC`.
- OVMF, untuk boot UEFI di QEMU.
- `gdb` (opsional).

```sh
# Fedora
sudo dnf install qemu-system-x86 xorriso edk2-ovmf git make gcc gdb \
    musl-gcc musl-libc-static curl bzip2
# Debian / Ubuntu
sudo apt install qemu-system-x86 xorriso ovmf git make gcc gdb \
    musl-tools curl bzip2
```

Saat pertama kali membuat image, `xtask` mengunduh Limine dan source busybox
ke `build/` lalu memverifikasi hash keduanya. Konfigurasi busybox ada di
`userland/busybox/config`.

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

Pada `cargo xtask run`, shell bisa diketik di dua tempat: di jendela QEMU
(layar dan keyboard, seperti komputer sungguhan) atau di terminal tempat
perintah itu dijalankan (konsol serial). Contoh perintah: `ls -l /bin`,
`uname -a`, `stty size`, `hello`, atau `musl-hello a b`. `Ctrl-C`
diteruskan ke program yang sedang berjalan; keluar dari QEMU dengan
`Ctrl-A X` di terminal. Firmware bisa menelan ketikan sebelum kernel selesai
boot, jadi tunggu sampai prompt muncul.

## Menjalankan di komputer sungguhan

`build/krypton.iso` (dibuat oleh `cargo xtask image`) adalah image hybrid
yang bisa di-boot dari flashdisk di PC x86_64, baik lewat UEFI maupun BIOS
lama:

```sh
cargo xtask image
lsblk                       # pastikan nama perangkat flashdisk, misalnya /dev/sdX
sudo dd if=build/krypton.iso of=/dev/sdX bs=4M conv=fsync status=progress
```

`dd` menghapus seluruh isi perangkat tujuan, jadi periksa namanya dua kali.
Di Windows, gunakan Rufus (mode DD) atau balenaEtcher.

Lalu boot dari flashdisk itu lewat menu boot firmware:

- **Secure Boot harus dimatikan**, karena bootloader Limine tidak
  ditandatangani.
- Krypton berjalan sepenuhnya dari RAM (initramfs) dan belum punya driver
  disk, jadi disk komputer tidak dibaca atau ditulis.
- Shell muncul di layar dan diketik dengan keyboard internal laptop atau
  keyboard PS/2. Keyboard USB bekerja lewat emulasi PS/2 dari firmware; jika
  tidak merespons, nyalakan "USB Legacy Support" di pengaturan firmware.
- Matikan komputer dengan tombol power; `exit` di shell menghentikan pid 1
  dan kernel berhenti.

Dukungan hardware asli masih awal dan belum banyak diuji. Jika boot gagal,
catat baris terakhir di layar; laporannya sangat membantu.

## Struktur

| Path | Isi |
|---|---|
| `kernel/` | Crate biner kernel: entry point, info boot, logger, driver awal |
| `crates/acpi/` | Parser tabel ACPI (RSDP, XSDT, MADT, HPET); diuji di host |
| `crates/elf/`, `crates/cpio/` | Parser ELF64 dan arsip cpio newc (initramfs); diuji di host |
| `crates/vfs/` | Pohon file hanya-baca dari initramfs, resolusi path Unix, `struct stat` dan `dirent64` Linux; diuji di host |
| `crates/arch/` | Lapisan abstraksi hardware; satu-satunya tempat kode khusus arsitektur |
| `crates/mm/` | Tipe alamat, buddy frame allocator, heap slab, dan stack dengan guard page; diuji di host |
| `crates/console/` | Konsol teks dan terminal ANSI/VT100 di atas framebuffer, dengan font Spleen 8x16; diuji di host |
| `crates/keyboard/` | Scancode keyboard PC (set 1) menjadi byte terminal seperti konsol Linux, dan protokol lampu keyboard; diuji di host |
| `crates/tty/` | Line discipline terminal (mode kanonik dan raw, echo, `termios` Linux, `^C`); diuji di host |
| `crates/kasync/` | Runtime async kernel: task, executor, timer wheel, `sleep`/`timeout`, primitif sync (`Mutex`, `RwLock`, `Semaphore`, channel, ...), task dump; diuji di host dan dengan loom |
| `crates/ktest/` | Registri tes in-kernel (makro `ktest!`) |
| `userland/` | Program user (ring 3) yang dimasukkan ke initramfs: program uji tanpa libc, `userland/musl/` berisi program Linux biasa (Rust std + musl) termasuk shell mini `minish`, dan `userland/busybox/` berisi konfigurasi busybox |
| `xtask/` | Alat build: kernel, image ISO, QEMU, tes |
| `ROADMAP.md` | Visi, desain async, dan milestone menuju v1.0 |

## Lisensi

MIT. Lihat [LICENSE](LICENSE).

Komponen pihak ketiga yang disertakan:

| Komponen | Lokasi | Lisensi |
|---|---|---|
| Font [Spleen](https://github.com/fcambus/spleen) 8x16, versi 2.3.0, oleh Frederic Cambus | `crates/console/src/font.rs` | BSD 2-Clause, lihat [LICENSE-spleen](crates/console/LICENSE-spleen) |

[Busybox](https://busybox.net) (GPL-2.0) tidak disertakan di repositori:
`xtask` mengunduh source-nya dan membangunnya di `build/`, lalu
memasukkannya ke initramfs sebagai program terpisah. Image yang dibagikan ke
orang lain harus disertai source busybox (atau tawaran untuk menyediakannya)
sesuai GPL-2.0.

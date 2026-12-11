# Krypton Kernel

Kernel bergaya Unix yang ditulis dari nol dengan Rust. Krypton menargetkan
kompatibilitas dengan ABI syscall Linux, dan semua jalur yang menunggu di dalam
kernel ditulis dengan `async`/`await`: setiap thread pengguna dijalankan sebagai
sebuah *future*.

> **Status: menuju v0.1.** Kernel boot di QEMU lewat Limine (BIOS dan UEFI),
> memuat GDT, TSS, dan IDT sendiri, menangani exception dengan dump register,
> mengelola memori fisik dengan buddy allocator, memakai page table sendiri
> (direct map, izin per section, guard page untuk stack), menyediakan heap
> kernel (slab) untuk `Box`/`Vec`/`String`, membaca tabel ACPI, menyalakan
> APIC, dan menjalankan timer 1000 Hz yang dikalibrasi terhadap HPET, lalu
> menunggu interrupt (belum ada yang dijalankan). Rencana lengkap menuju v1.0 ada di [ROADMAP.md](ROADMAP.md).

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

## Struktur

| Path | Isi |
|---|---|
| `kernel/` | Crate biner kernel: entry point, info boot, logger, driver awal |
| `crates/acpi/` | Parser tabel ACPI (RSDP, XSDT, MADT, HPET); diuji di host |
| `crates/arch/` | Lapisan abstraksi hardware; satu-satunya tempat kode khusus arsitektur |
| `crates/mm/` | Tipe alamat, buddy frame allocator, heap slab, dan stack dengan guard page; diuji di host |
| `crates/ktest/` | Registri tes in-kernel (makro `ktest!`) |
| `xtask/` | Alat build: kernel, image ISO, QEMU, tes |
| `ROADMAP.md` | Visi, desain async, dan milestone menuju v1.0 |

## Lisensi

MIT. Lihat [LICENSE](LICENSE).

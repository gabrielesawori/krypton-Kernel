# Berkontribusi ke Krypton

Terima kasih sudah tertarik! Baca [ROADMAP.md](ROADMAP.md) dulu, terutama §4
(model async) dan §9 (praktik engineering).

## Sebelum mengirim perubahan

```sh
cargo xtask check   # rustfmt + clippy, semua peringatan dianggap error
cargo xtask test    # tes host + tes in-kernel di QEMU (BIOS dan UEFI)
```

CI menjalankan perintah yang sama, ditambah `cargo deny check` untuk lisensi
dan advisory keamanan dependensi.

## Aturan kode

- **`unsafe`**: setiap blok `unsafe` wajib diawali komentar `// SAFETY:` yang
  menjelaskan kenapa blok itu aman, dan setiap `unsafe fn` publik wajib punya
  bagian `# Safety` di dokumentasinya. Clippy menegakkan aturan ini.
- **Kode khusus arsitektur** (inline assembly, register CPU, port I/O) hanya
  boleh ada di `crates/arch`.
- **Dependensi baru** harus berlisensi kompatibel dengan MIT (lihat
  `deny.toml`), dan alasannya ditulis di deskripsi perubahan. Kode GPL tidak
  boleh masuk ke kernel.
- **Bahasa**: komentar dan dokumen ditulis dalam bahasa Indonesia. Nama di
  kode, pesan log, dan teks yang tampil di program ditulis dalam bahasa
  Inggris.

## Menulis tes

- Logika murni (parser, algoritma, struktur data) ditaruh di crate yang bisa
  dikompilasi di host, lalu diuji dengan `#[test]` biasa.
- Kode konkuren di `crates/kasync` (atomik, struktur lock-free) juga diuji
  dengan [loom](https://github.com/tokio-rs/loom), yang menjelajahi semua
  urutan eksekusi antar thread. Tes loom ditaruh di modul
  `#[cfg(all(test, loom))]`, dan modul yang diuji memakai atomik dari
  `crate::sync`. `cargo xtask test` menjalankannya; untuk menjalankan
  sendiri:
  `LOOM_MAX_PREEMPTIONS=3 RUSTFLAGS="--cfg loom" cargo test -p kasync --release --lib`.
- Kode yang butuh hardware atau lingkungan kernel diuji dengan makro
  `ktest!`. Di crate selain `kernel`, taruh tes di balik fitur `ktest` milik
  crate itu, lalu aktifkan dari fitur `ktest` di `kernel/Cargo.toml` (contoh:
  `crates/arch`).

```rust
#[cfg(feature = "ktest")]
mod tests {
    ktest::ktest! {
        fn something_works() {
            assert_eq!(1 + 1, 2);
        }

        fn something_else_works() {
            assert_eq!(2 - 1, 1);
        }
    }
}
```

Satu pemanggilan `ktest!` boleh berisi beberapa tes. Tes dianggap gagal jika
ia panic.

## Lisensi

Dengan mengirim kontribusi, kamu setuju kontribusi itu dirilis di bawah lisensi
MIT proyek ini.

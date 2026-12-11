//! Registri tes in-kernel.
//!
//! Tes didaftarkan dengan makro [`ktest!`]. Setiap tes menjadi satu entri di
//! section linker `.ktest`, dan linker script kernel mengumpulkan semuanya di
//! antara simbol `__ktest_start` dan `__ktest_end`. Kernel yang dibangun dengan
//! fitur `ktest` menjalankan semua tes itu saat boot.
//!
//! Sebuah tes dianggap gagal jika ia panic.

#![no_std]

/// Satu tes in-kernel.
#[derive(Debug)]
pub struct Test {
    /// Nama fungsi tes.
    pub name: &'static str,
    /// Path modul tempat tes didefinisikan.
    pub module: &'static str,
    /// Fungsi tes.
    pub func: fn(),
}

/// Mendefinisikan fungsi dan mendaftarkannya sebagai tes in-kernel. Satu
/// pemanggilan boleh berisi beberapa fungsi.
///
/// ```ignore
/// ktest::ktest! {
///     fn addition_works() {
///         assert_eq!(1 + 1, 2);
///     }
///
///     fn subtraction_works() {
///         assert_eq!(2 - 1, 1);
///     }
/// }
/// ```
///
/// Crate selain kernel mendaftarkan tesnya di balik fitur `ktest` miliknya
/// sendiri, yang diaktifkan oleh fitur `ktest` crate kernel. rustc menjaga
/// statik `#[used]` dari rlib tetap ikut ditautkan.
#[macro_export]
macro_rules! ktest {
    ($($(#[$meta:meta])* fn $name:ident() $body:block)+) => {
        $(
            $(#[$meta])*
            fn $name() $body

            const _: () = {
                #[used]
                #[unsafe(link_section = ".ktest")]
                static TEST: $crate::Test = $crate::Test {
                    name: stringify!($name),
                    module: module_path!(),
                    func: $name,
                };
            };
        )+
    };
}

/// Semua tes yang terdaftar di image kernel ini.
///
/// Linker script harus mendefinisikan `__ktest_start` dan `__ktest_end` di
/// sekeliling section `.ktest`, dengan perataan sesuai [`Test`].
#[cfg(target_os = "none")]
pub fn registered() -> &'static [Test] {
    // Simbol linker hanya penanda alamat, bukan objek sungguhan.
    unsafe extern "C" {
        static __ktest_start: u8;
        static __ktest_end: u8;
    }

    let start = (&raw const __ktest_start).cast::<Test>();
    let end = (&raw const __ktest_end).cast::<Test>();
    let len = (end as usize - start as usize) / size_of::<Test>();
    // SAFETY: linker script menempatkan semua entri `.ktest` secara berurutan
    // di antara kedua simbol. Setiap entri adalah `static Test` yang valid
    // selama kernel berjalan, dan ukuran `Test` adalah kelipatan perataannya,
    // jadi tidak ada celah di antara entri.
    unsafe { core::slice::from_raw_parts(start, len) }
}

//! Memeriksa semantik `brk`, `mmap`, `munmap`, `mprotect`, dan `madvise`.
//! Kode exit 0 berarti semua pemeriksaan lulus; kode lain menunjuk
//! pemeriksaan yang gagal.

#![no_std]
#![no_main]

use testprogs::*;

testprogs::entry!(main);

const PAGE: u64 = 4096;
const RW: u64 = PROT_READ | PROT_WRITE;
const ANON: u64 = MAP_PRIVATE | MAP_ANONYMOUS;

fn main() -> i32 {
    // SAFETY: setiap alamat yang dibaca atau ditulis baru saja dipetakan
    // dengan izin yang sesuai oleh pemeriksaan sebelumnya.
    unsafe { checks() }
}

unsafe fn checks() -> i32 {
    // Heap `brk` tumbuh dan menyusut; isinya nol.
    let start = brk(0) as u64;
    if start == 0 || !start.is_multiple_of(PAGE) {
        return 1;
    }
    let end = start + 3 * PAGE + 100;
    if brk(end) as u64 != end {
        return 2;
    }
    // SAFETY: heap baru saja tumbuh sampai `end`.
    unsafe {
        if peek(end - 1) != 0 {
            return 3;
        }
        poke(start, 0x5a);
        poke(end - 1, 0xa5);
        if peek(start) != 0x5a || peek(end - 1) != 0xa5 {
            return 4;
        }
    }
    if brk(start) as u64 != start {
        return 5;
    }

    // Pemetaan anonim berisi nol dan rata halaman.
    let p = mmap(0, 2 * PAGE, RW, ANON);
    if p < 0 || !(p as u64).is_multiple_of(PAGE) {
        return 6;
    }
    let p = p as u64;
    // SAFETY: `p` baru dipetakan baca-tulis sepanjang dua halaman.
    unsafe {
        if peek(p) != 0 || peek(p + PAGE) != 0 {
            return 7;
        }
        poke(p, 1);
        poke(p + PAGE, 2);
    }
    if mmap(p, PAGE, RW, ANON | MAP_FIXED_NOREPLACE) != -EEXIST {
        return 8;
    }

    // Baca-saja tetap bisa dibaca.
    if mprotect(p, 2 * PAGE, PROT_READ) != 0 {
        return 9;
    }
    // SAFETY: masih terpetakan, kini baca-saja.
    if unsafe { peek(p + PAGE) } != 2 {
        return 10;
    }
    if mprotect(0x1000_0000, PAGE, PROT_READ) != -ENOMEM {
        return 11;
    }

    // `munmap` sebagian; sisanya utuh.
    if munmap(p + PAGE, PAGE) != 0 {
        return 12;
    }
    // SAFETY: halaman pertama masih terpetakan.
    if unsafe { peek(p) } != 1 {
        return 13;
    }
    // `MAP_FIXED` menggantikan pemetaan lama dengan halaman nol.
    if mmap(p, PAGE, RW, ANON | MAP_FIXED) != p as i64 {
        return 14;
    }
    // SAFETY: baru dipetakan ulang.
    if unsafe { peek(p) } != 0 {
        return 15;
    }

    // Argumen yang salah.
    if mmap(0, 0, RW, ANON) != -EINVAL {
        return 16;
    }
    if mmap(0, PAGE, RW, MAP_ANONYMOUS) != -EINVAL {
        return 17;
    }
    if mmap(0, PAGE, RW, MAP_PRIVATE) != -EBADF {
        return 18;
    }

    // Reservasi `PROT_NONE` lalu dibuka sebagian.
    let r = mmap(0, 4 * PAGE, PROT_NONE, ANON);
    if r < 0 {
        return 19;
    }
    let r = r as u64;
    if mprotect(r + PAGE, PAGE, RW) != 0 {
        return 20;
    }
    // SAFETY: halaman kedua reservasi kini baca-tulis.
    unsafe {
        if peek(r + PAGE) != 0 {
            return 21;
        }
        poke(r + PAGE, 9);
    }
    // `MADV_DONTNEED` membuat halaman anonim terbaca nol lagi.
    if madvise(r + PAGE, PAGE, MADV_DONTNEED) != 0 {
        return 22;
    }
    // SAFETY: masih terpetakan baca-tulis.
    if unsafe { peek(r + PAGE) } != 0 {
        return 23;
    }
    if munmap(r, 4 * PAGE) != 0 || munmap(p, PAGE) != 0 {
        return 24;
    }

    println!("memory ok");
    0
}

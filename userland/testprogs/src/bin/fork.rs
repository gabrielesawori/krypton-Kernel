//! Memeriksa `fork`, copy-on-write, `wait4`, `kill`, dan `execve`. Kode exit
//! 0 berarti semua pemeriksaan lulus; kode lain menunjuk pemeriksaan yang
//! gagal.

#![no_std]
#![no_main]

use core::ptr::null;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

use testprogs::*;

testprogs::entry!(main);

const PAGE: u64 = 4096;
const RW: u64 = PROT_READ | PROT_WRITE;
const ANON: u64 = MAP_PRIVATE | MAP_ANONYMOUS;

/// Ada di `.data`: halaman program, bukan pemetaan anonim.
static DATA: AtomicU64 = AtomicU64::new(1);

/// Status `wait4` untuk anak yang keluar dengan `code`.
const fn exited(code: i32) -> i32 {
    (code & 0xff) << 8
}

/// Menjalankan `child` di proses anak, yang keluar dengan hasilnya.
fn spawn(child: impl FnOnce() -> i32) -> i64 {
    let pid = fork();
    if pid == 0 {
        exit(child());
    }
    pid
}

/// Menunggu anak `pid` dan mengembalikan statusnya.
fn wait(pid: i64) -> Option<i32> {
    let mut status = -1;
    (wait4(pid, &mut status, 0) == pid).then_some(status)
}

fn main() -> i32 {
    let page = mmap(0, PAGE, RW, ANON);
    if page < 0 {
        return 1;
    }
    let page = page as u64;
    // SAFETY: `page` baru dipetakan baca-tulis; setiap akses di bawah ini
    // memakai halaman itu, yang tetap terpetakan di induk dan anak.
    unsafe { poke(page, 10) };
    // SAFETY: lihat di atas.
    let read_page = || unsafe { peek(page) };
    // SAFETY: lihat di atas.
    let write_page = |value| unsafe { poke(page, value) };

    // Anak melihat memori induk saat `fork`; tulisannya tidak terlihat induk.
    let parent = getpid();
    let pid = spawn(|| {
        if getppid() != parent {
            return 50;
        }
        if DATA.load(Relaxed) != 1 || read_page() != 10 {
            return 51;
        }
        DATA.store(2, Relaxed);
        write_page(20);
        if DATA.load(Relaxed) != 2 || read_page() != 20 {
            return 52;
        }
        42
    });
    if pid <= 0 {
        return 2;
    }
    if wait(pid) != Some(exited(42)) {
        return 3;
    }
    if DATA.load(Relaxed) != 1 || read_page() != 10 {
        return 4;
    }

    // Tulisan induk sesudah `fork` tidak terlihat anak, siapa pun yang
    // berjalan lebih dulu.
    let pid = spawn(|| {
        for _ in 0..10 {
            sched_yield();
        }
        if DATA.load(Relaxed) == 1 && read_page() == 10 {
            0
        } else {
            53
        }
    });
    DATA.store(3, Relaxed);
    write_page(30);
    if wait(pid) != Some(exited(0)) {
        return 5;
    }

    // Tidak ada anak lagi.
    let mut status = 0;
    if wait4(-1, &mut status, 0) != -ECHILD {
        return 6;
    }

    // Banyak anak sekaligus, diambil dengan pid -1 dalam urutan apa pun.
    let mut expected = 0;
    for code in 1..=8 {
        if spawn(move || code) <= 0 {
            return 7;
        }
        expected += code;
    }
    let mut sum = 0;
    for _ in 0..8 {
        if wait4(-1, &mut status, 0) <= 0 || status & 0x7f != 0 {
            return 8;
        }
        sum += status >> 8;
    }
    if sum != expected {
        return 9;
    }

    // `WNOHANG` pada anak yang masih berjalan, lalu anak itu dihentikan
    // sinyal. Setelah diambil, pid-nya tidak ada lagi.
    let pid = spawn(|| {
        loop {
            sched_yield();
        }
    });
    if wait4(pid, &mut status, WNOHANG) != 0 {
        return 10;
    }
    if kill(pid, SIGTERM) != 0 {
        return 11;
    }
    if wait(pid) != Some(SIGTERM as i32) {
        return 12;
    }
    if kill(pid, 0) != -ESRCH {
        return 13;
    }

    // Anak yang segfault: statusnya SIGSEGV.
    // SAFETY: sengaja membaca alamat yang tidak terpetakan.
    let pid = spawn(|| i32::from(unsafe { peek(0x10) }));
    if wait(pid) != Some(SIGSEGV as i32) {
        return 14;
    }

    // `execve` program yang tidak ada gagal tanpa mengganti proses ini.
    let argv = [c"/bin/nope".as_ptr().cast(), null()];
    // SAFETY: path, argv, dan envp berakhiran NUL.
    if unsafe { execve(b"/bin/nope\0", &argv, &[null()]) } != -ENOENT {
        return 15;
    }

    // `execve` mengganti program anak; outputnya ikut ke stdout yang sama.
    let pid = spawn(|| {
        let argv = [c"/bin/hello".as_ptr().cast(), null()];
        // SAFETY: path, argv, dan envp berakhiran NUL.
        unsafe { execve(b"/bin/hello\0", &argv, &[null()]) };
        60
    });
    if wait(pid) != Some(exited(0)) {
        return 16;
    }

    println!("fork ok");
    0
}

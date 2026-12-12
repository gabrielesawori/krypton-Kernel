//! Memeriksa hasil syscall dan penolakan kernel. Kode exit 0 berarti semua
//! pemeriksaan lulus; kode lain menunjuk pemeriksaan yang gagal.

#![no_std]
#![no_main]

use testprogs::{EBADF, EFAULT, ENOSYS, getpid, sched_yield, syscall3, write};

testprogs::entry!(main);

fn main() -> i32 {
    if getpid() <= 0 {
        return 1;
    }
    // SAFETY: syscall yang tidak ada tidak memakai argumennya.
    if unsafe { syscall3(9999, 0, 0, 0) } != -ENOSYS {
        return 2;
    }
    // Pointer yang tidak dipetakan dan pointer ke kernel harus ditolak,
    // bukan membuat kernel fault.
    // SAFETY: sengaja menguji penolakan kernel.
    if unsafe { syscall3(testprogs::SYS_WRITE, 1, 0x10, 4) } != -EFAULT {
        return 3;
    }
    // SAFETY: sengaja menguji penolakan kernel.
    if unsafe { syscall3(testprogs::SYS_WRITE, 1, 0xffff_ffff_8000_0000, 4) } != -EFAULT {
        return 4;
    }
    if write(99, b"x") != -EBADF {
        return 5;
    }
    if write(1, b"") != 0 {
        return 6;
    }
    if sched_yield() != 0 {
        return 7;
    }
    let message = b"syscalls ok\n";
    if write(1, message) != message.len() as i64 {
        return 8;
    }
    0
}

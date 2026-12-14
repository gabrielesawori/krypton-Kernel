//! TLS, jam, tidur, identitas sistem, dan bilangan acak.

use core::time::Duration;

use arch::x86_64::user::{USER_END, UserContext};
use kasync::{Either, select};

use super::{Errno, SysResult, read_user, write_user};
use crate::process::Process;
use crate::process::address_space::AddressSpace;
use crate::{random, time};

const ARCH_SET_GS: u64 = 0x1001;
const ARCH_SET_FS: u64 = 0x1002;
const ARCH_GET_FS: u64 = 0x1003;
const ARCH_GET_GS: u64 = 0x1004;
/// Batas satu panggilan `getrandom`, sama dengan Linux.
const GETRANDOM_MAX: u64 = 0x01ff_ffff;

/// `arch_prctl`: basis segmen FS/GS, dipakai libc untuk thread-local storage.
pub fn arch_prctl(
    space: &mut AddressSpace,
    ctx: &mut UserContext,
    code: u64,
    addr: u64,
) -> SysResult {
    match code {
        ARCH_SET_FS | ARCH_SET_GS => {
            if addr >= USER_END {
                return Err(Errno::Perm);
            }
            if code == ARCH_SET_FS {
                ctx.fs_base = addr;
            } else {
                ctx.gs_base = addr;
            }
            Ok(0)
        }
        ARCH_GET_FS => write_user(space, addr, &ctx.fs_base.to_le_bytes()).map(|()| 0),
        ARCH_GET_GS => write_user(space, addr, &ctx.gs_base.to_le_bytes()).map(|()| 0),
        _ => Err(Errno::Inval),
    }
}

/// `clock_gettime`. Belum ada RTC, jadi `CLOCK_REALTIME` dihitung dari
/// saat boot (seolah boot terjadi di epoch 1970). Jam monoton memakai
/// waktu sejak boot.
pub fn clock_gettime(space: &mut AddressSpace, clock: u64, timespec: u64) -> SysResult {
    // REALTIME, MONOTONIC, PROCESS/THREAD_CPUTIME, MONOTONIC_RAW,
    // REALTIME/MONOTONIC_COARSE, BOOTTIME.
    if clock > 7 {
        return Err(Errno::Inval);
    }
    let now = time::uptime();
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&now.as_secs().to_le_bytes());
    bytes[8..16].copy_from_slice(&u64::from(now.subsec_nanos()).to_le_bytes());
    write_user(space, timespec, &bytes)?;
    Ok(0)
}

pub fn getrandom(space: &mut AddressSpace, buffer: u64, len: u64) -> SysResult {
    let len = len.min(GETRANDOM_MAX);
    let mut chunk = [0u8; 256];
    let mut done = 0;
    while done < len {
        let n = (len - done).min(chunk.len() as u64) as usize;
        random::fill(&mut chunk[..n]);
        if write_user(space, buffer + done, &chunk[..n]).is_err() {
            return if done == 0 {
                Err(Errno::Fault)
            } else {
                Ok(done)
            };
        }
        done += n as u64;
    }
    Ok(len)
}

/// Membaca `struct timespec { tv_sec, tv_nsec }` yang sah sebagai durasi.
fn read_timespec(space: &mut AddressSpace, addr: u64) -> Result<Duration, Errno> {
    let bytes: [u8; 16] = read_user(space, addr)?;
    let seconds = i64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let nanos = i64::from_le_bytes(bytes[8..16].try_into().unwrap());
    if seconds < 0 || !(0..1_000_000_000).contains(&nanos) {
        return Err(Errno::Inval);
    }
    Ok(Duration::new(seconds as u64, nanos as u32))
}

/// Tidur selama `duration`; `EINTR` jika proses dihentikan lebih dulu.
async fn sleep(process: &Process, duration: Duration) -> SysResult {
    match select(kasync::sleep(duration), process.killed.wait()).await {
        Either::Left(()) => Ok(0),
        Either::Right(()) => Err(Errno::Intr),
    }
}

/// `nanosleep(req, rem)`. Tidur adalah `.await` biasa: task lain berjalan
/// selama itu.
pub async fn nanosleep(process: &Process, space: &mut AddressSpace, request: u64) -> SysResult {
    let duration = read_timespec(space, request)?;
    sleep(process, duration).await
}

/// `clock_nanosleep(clock, flags, req, rem)`. Semua jam dihitung dari saat
/// boot (lihat [`clock_gettime`]), jadi waktu absolut cukup dibandingkan
/// dengan `uptime`.
pub async fn clock_nanosleep(
    process: &Process,
    space: &mut AddressSpace,
    clock: u64,
    flags: u64,
    request: u64,
) -> SysResult {
    const CLOCK_REALTIME: u64 = 0;
    const CLOCK_MONOTONIC: u64 = 1;
    const CLOCK_BOOTTIME: u64 = 7;
    const TIMER_ABSTIME: u64 = 1;
    if !matches!(clock, CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_BOOTTIME) {
        return Err(Errno::Inval);
    }
    let time = read_timespec(space, request)?;
    let duration = if flags & TIMER_ABSTIME != 0 {
        time.saturating_sub(time::uptime())
    } else {
        time
    };
    sleep(process, duration).await
}

/// `uname`: `struct utsname` berisi enam string berukuran 65 byte.
pub fn uname(space: &mut AddressSpace, buffer: u64) -> SysResult {
    const FIELD: usize = 65;
    let fields = [
        "Krypton",                 // sysname
        "krypton",                 // nodename
        env!("CARGO_PKG_VERSION"), // release
        "#1",                      // version
        "x86_64",                  // machine
        "(none)",                  // domainname
    ];
    let mut bytes = [0u8; FIELD * 6];
    for (index, field) in fields.iter().enumerate() {
        bytes[index * FIELD..index * FIELD + field.len()].copy_from_slice(field.as_bytes());
    }
    write_user(space, buffer, &bytes)?;
    Ok(0)
}

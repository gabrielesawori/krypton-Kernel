//! TLS, jam, dan bilangan acak.

use arch::x86_64::user::{USER_END, UserContext};

use super::{Errno, SysResult, write_user};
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

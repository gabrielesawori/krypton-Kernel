//! Pengaturan sinyal. Pengiriman sinyal belum ada (v0.6), tetapi pengaturan
//! handler, mask, dan stack alternatif sudah disimpan dan dilaporkan kembali
//! dengan benar. Program seperti std Rust memeriksa hasil syscall ini saat
//! mulai dan berhenti (abort) jika gagal.

use super::{Errno, SysResult, read_user, u64_at, write_user};
use crate::process::address_space::AddressSpace;
use crate::process::{AltStack, Process, SS_DISABLE, SigAction};

const SIGKILL: u64 = 9;
const SIGSTOP: u64 = 19;
/// Sinyal yang tidak bisa diblokir atau ditangkap.
const UNBLOCKABLE: u64 = (1 << (SIGKILL - 1)) | (1 << (SIGSTOP - 1));
const SIGSET_SIZE: u64 = 8;
const SIG_BLOCK: u64 = 0;
const SIG_UNBLOCK: u64 = 1;
const SIG_SETMASK: u64 = 2;
const SS_ONSTACK: u32 = 1;
const MINSIGSTKSZ: u64 = 2048;

pub fn rt_sigaction(
    process: &Process,
    space: &mut AddressSpace,
    signal: u64,
    action: u64,
    old_action: u64,
    sigset_size: u64,
) -> SysResult {
    if sigset_size != SIGSET_SIZE || !(1..=64).contains(&signal) {
        return Err(Errno::Inval);
    }
    let new = if action != 0 {
        if signal == SIGKILL || signal == SIGSTOP {
            return Err(Errno::Inval);
        }
        let bytes: [u8; 32] = read_user(space, action)?;
        Some(SigAction {
            handler: u64_at(&bytes, 0),
            flags: u64_at(&bytes, 8),
            restorer: u64_at(&bytes, 16),
            mask: u64_at(&bytes, 24) & !UNBLOCKABLE,
        })
    } else {
        None
    };
    let index = (signal - 1) as usize;
    let old = process.signals.lock().actions[index];
    if old_action != 0 {
        let mut bytes = [0u8; 32];
        for (i, value) in [old.handler, old.flags, old.restorer, old.mask]
            .into_iter()
            .enumerate()
        {
            bytes[i * 8..i * 8 + 8].copy_from_slice(&value.to_le_bytes());
        }
        write_user(space, old_action, &bytes)?;
    }
    if let Some(new) = new {
        process.signals.lock().actions[index] = new;
    }
    Ok(0)
}

pub fn rt_sigprocmask(
    process: &Process,
    space: &mut AddressSpace,
    how: u64,
    set: u64,
    old_set: u64,
    sigset_size: u64,
) -> SysResult {
    if sigset_size != SIGSET_SIZE {
        return Err(Errno::Inval);
    }
    let new = if set != 0 {
        Some(u64::from_le_bytes(read_user(space, set)?))
    } else {
        None
    };
    let old = process.signals.lock().mask;
    if old_set != 0 {
        write_user(space, old_set, &old.to_le_bytes())?;
    }
    if let Some(new) = new {
        let mask = match how {
            SIG_BLOCK => old | new,
            SIG_UNBLOCK => old & !new,
            SIG_SETMASK => new,
            _ => return Err(Errno::Inval),
        };
        process.signals.lock().mask = mask & !UNBLOCKABLE;
    }
    Ok(0)
}

/// `sigaltstack(ss, old_ss)` dengan `stack_t { ss_sp, ss_flags, ss_size }`.
pub fn sigaltstack(
    process: &Process,
    space: &mut AddressSpace,
    stack: u64,
    old_stack: u64,
) -> SysResult {
    let new = if stack != 0 {
        let bytes: [u8; 24] = read_user(space, stack)?;
        let flags = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let new = AltStack {
            base: u64_at(&bytes, 0),
            flags,
            size: u64_at(&bytes, 16),
        };
        if flags & !SS_DISABLE != 0 {
            return Err(Errno::Inval);
        }
        if flags & SS_DISABLE == 0 && new.size < MINSIGSTKSZ {
            return Err(Errno::Nomem);
        }
        Some(new)
    } else {
        None
    };
    let old = process.signals.lock().alt_stack;
    if old_stack != 0 {
        let mut bytes = [0u8; 24];
        bytes[0..8].copy_from_slice(&old.base.to_le_bytes());
        // Belum ada handler yang berjalan, jadi tidak pernah `SS_ONSTACK`.
        bytes[8..12].copy_from_slice(&(old.flags & !SS_ONSTACK).to_le_bytes());
        bytes[16..24].copy_from_slice(&old.size.to_le_bytes());
        write_user(space, old_stack, &bytes)?;
    }
    if let Some(new) = new {
        process.signals.lock().alt_stack = new;
    }
    Ok(0)
}

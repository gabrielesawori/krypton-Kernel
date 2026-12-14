//! `fork`, `execve`, `wait4`, `kill`, dan process group.

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

use arch::x86_64::user::UserContext;
use kasync::{Either, select};

use super::{Errno, SysResult, read_user, write_user};
use crate::process::address_space::AddressSpace;
use crate::process::{Process, find_process, find_program, loader, processes_where};

const SIGCHLD: u64 = 17;
const WNOHANG: u64 = 1;
/// Panjang path terpanjang, seperti `PATH_MAX`.
const PATH_MAX: usize = 4096;
/// Total panjang argv dan envp untuk `execve`, seperti `ARG_MAX` lama.
const ARG_MAX: usize = 128 * 1024;
const MAX_ARGS: usize = 4096;

/// `fork()` dan `vfork()`. `vfork` dijalankan sebagai `fork`: semantiknya
/// sama untuk program yang benar (anak langsung `execve` atau `_exit`).
pub fn fork(process: &Arc<Process>, space: &mut AddressSpace, ctx: &UserContext) -> SysResult {
    crate::process::fork(process, space, ctx)
        .map(u64::from)
        .ok_or(Errno::Nomem)
}

/// `clone(flags, ...)`: hanya bentuk yang sama dengan `fork` (tanpa
/// `CLONE_VM`, sinyal akhir SIGCHLD). Thread menyusul di v0.6.
pub fn clone(
    process: &Arc<Process>,
    space: &mut AddressSpace,
    ctx: &UserContext,
    flags: u64,
) -> SysResult {
    if flags != SIGCHLD {
        log::debug!(
            "pid {}: clone flags {flags:#x} not supported yet",
            process.pid
        );
        return Err(Errno::Nosys);
    }
    fork(process, space, ctx)
}

/// Membaca string C dari memori user (paling panjang `max` byte).
fn read_c_string(space: &mut AddressSpace, addr: u64, max: usize) -> Result<String, Errno> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64];
    loop {
        // Membaca per potongan, tetapi berhenti di batas halaman supaya string
        // di ujung wilayah tidak membuat pembacaan melewati wilayah itu.
        let at = addr + bytes.len() as u64;
        let to_page_end = (4096 - (at % 4096)) as usize;
        let len = chunk.len().min(to_page_end);
        space
            .copy_from_user(at, &mut chunk[..len])
            .map_err(|_| Errno::Fault)?;
        if let Some(nul) = chunk[..len].iter().position(|&b| b == 0) {
            bytes.extend_from_slice(&chunk[..nul]);
            break;
        }
        bytes.extend_from_slice(&chunk[..len]);
        if bytes.len() > max {
            return Err(Errno::Toobig);
        }
    }
    String::from_utf8(bytes).map_err(|_| Errno::Noent)
}

/// Membaca array pointer string (argv atau envp) yang diakhiri NULL.
fn read_string_array(
    space: &mut AddressSpace,
    addr: u64,
    budget: &mut usize,
) -> Result<Vec<String>, Errno> {
    let mut strings = Vec::new();
    if addr == 0 {
        return Ok(strings);
    }
    for index in 0..=MAX_ARGS {
        let pointer = u64::from_le_bytes(read_user(space, addr + index as u64 * 8)?);
        if pointer == 0 {
            return Ok(strings);
        }
        let string = read_c_string(space, pointer, *budget)?;
        *budget = budget.checked_sub(string.len() + 1).ok_or(Errno::Toobig)?;
        strings.push(string);
    }
    Err(Errno::Toobig)
}

/// `execve(path, argv, envp)`: mengganti program proses ini. Jika berhasil,
/// address space dan register diganti dan syscall "kembali" di awal program
/// baru.
pub fn execve(
    process: &Process,
    space: &mut AddressSpace,
    ctx: &mut UserContext,
    path: u64,
    argv: u64,
    envp: u64,
) -> SysResult {
    let path = read_c_string(space, path, PATH_MAX)?;
    let mut budget = ARG_MAX;
    let args = read_string_array(space, argv, &mut budget)?;
    let env = read_string_array(space, envp, &mut budget)?;
    let image = find_program(&path).ok_or(Errno::Noent)?;

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env_refs: Vec<&str> = env.iter().map(String::as_str).collect();
    let mut new_space = AddressSpace::new().map_err(|_| Errno::Nomem)?;
    let new_ctx = loader::load(&mut new_space, image, &arg_refs, &env_refs).map_err(|error| {
        log::debug!("pid {}: execve {path}: {error}", process.pid);
        match error {
            loader::LoadError::ArgumentsTooLong => Errno::Toobig,
            _ => Errno::Noexec,
        }
    })?;

    // Titik tanpa kembali: program lama diganti.
    *space = new_space;
    *ctx = new_ctx;
    *process.name.lock() = String::from(path.rsplit('/').next().unwrap_or(&path));
    process.signals.lock().reset_for_exec();
    log::debug!("process {} exec {path}", process.pid);
    Ok(0)
}

/// Apakah anak `child` cocok dengan argumen `pid` milik `wait4`.
fn matches(child: &Process, pid: i64, caller: &Process) -> bool {
    match pid {
        -1 => true,
        0 => child.pgid() == caller.pgid(),
        pid if pid < -1 => i64::from(child.pgid()) == -pid,
        pid => i64::from(child.pid) == pid,
    }
}

/// `wait4(pid, wstatus, options, rusage)`: menunggu anak selesai lalu
/// mengambil statusnya.
pub async fn wait4(
    process: &Arc<Process>,
    space: &mut AddressSpace,
    pid: u64,
    status: u64,
    options: u64,
) -> SysResult {
    let pid = pid as i64;
    loop {
        let reaped = {
            let mut children = process.children.lock();
            if !children.iter().any(|c| matches(c, pid, process)) {
                return Err(Errno::Child);
            }
            children
                .iter()
                .position(|c| matches(c, pid, process) && c.exit_status.lock().is_some())
                .map(|index| children.remove(index))
        };
        if let Some(child) = reaped {
            let exit = child.exit_status.lock().expect("checked above");
            crate::process::PROCESSES.lock().remove(&child.pid);
            if status != 0 {
                write_user(space, status, &exit.wait_status().to_le_bytes())?;
            }
            return Ok(u64::from(child.pid));
        }
        if options & WNOHANG != 0 {
            return Ok(0);
        }
        let any_exited = process.child_exited.wait_until(|| {
            process
                .children
                .lock()
                .iter()
                .any(|c| matches(c, pid, process) && c.exit_status.lock().is_some())
        });
        if let Either::Right(()) = select(any_exited, process.killed.wait()).await {
            return Err(Errno::Intr);
        }
    }
}

/// `kill(pid, sig)`. Sinyal 0 hanya memeriksa apakah proses ada.
pub fn kill(process: &Process, pid: u64, signal: u64) -> SysResult {
    let pid = pid as i64;
    if signal > 64 {
        return Err(Errno::Inval);
    }
    let targets: Vec<Arc<Process>> = match pid {
        pid if pid > 0 => find_process(pid as u32)
            .filter(|p| p.exit_status.lock().is_none())
            .into_iter()
            .collect(),
        0 => processes_where(|p| p.pgid() == process.pgid()),
        -1 => processes_where(|p| p.pid != 1 && p.pid != process.pid),
        pid => processes_where(|p| i64::from(p.pgid()) == -pid),
    };
    if targets.is_empty() {
        return Err(Errno::Srch);
    }
    if signal != 0 {
        for target in targets {
            target.send_signal(signal as u32);
        }
    }
    Ok(0)
}

/// `setpgid(pid, pgid)`: hanya untuk proses ini atau anaknya, di session
/// yang sama.
pub fn setpgid(process: &Arc<Process>, pid: u64, pgid: u64) -> SysResult {
    let target = match pid {
        0 => process.clone(),
        pid if pid == u64::from(process.pid) => process.clone(),
        pid => process
            .children
            .lock()
            .iter()
            .find(|c| u64::from(c.pid) == pid)
            .cloned()
            .ok_or(Errno::Srch)?,
    };
    let pgid = if pgid == 0 { target.pid } else { pgid as u32 };
    if target.sid() != process.sid() || target.pid == target.sid() {
        return Err(Errno::Perm);
    }
    target
        .pgid
        .store(pgid, core::sync::atomic::Ordering::Relaxed);
    Ok(0)
}

pub fn getpgid(process: &Process, pid: u64) -> SysResult {
    if pid == 0 {
        return Ok(u64::from(process.pgid()));
    }
    find_process(pid as u32)
        .map(|p| u64::from(p.pgid()))
        .ok_or(Errno::Srch)
}

pub fn getsid(process: &Process, pid: u64) -> SysResult {
    if pid == 0 {
        return Ok(u64::from(process.sid()));
    }
    find_process(pid as u32)
        .map(|p| u64::from(p.sid()))
        .ok_or(Errno::Srch)
}

/// `setsid()`: memulai session dan process group baru, kecuali proses ini
/// sudah memimpin sebuah process group.
pub fn setsid(process: &Process) -> SysResult {
    if process.pgid() == process.pid {
        return Err(Errno::Perm);
    }
    process
        .pgid
        .store(process.pid, core::sync::atomic::Ordering::Relaxed);
    process
        .sid
        .store(process.pid, core::sync::atomic::Ordering::Relaxed);
    Ok(u64::from(process.pid))
}

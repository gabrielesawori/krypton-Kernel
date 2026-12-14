//! Shell mini Krypton: program Linux biasa (Rust std + musl) yang membaca
//! perintah dari terminal, menjalankan builtin, atau menjalankan program di
//! `/bin` lewat `fork`, `execve`, dan `wait4`.
//!
//! Job control sederhana: setiap perintah mendapat process group sendiri
//! dan menjadi foreground terminal selama berjalan, sehingga `^C`
//! menghentikan perintah itu, bukan shell.
//!
//! `std::process::Command` belum dipakai karena musl menjalankannya lewat
//! `posix_spawn`, yang membutuhkan `clone(CLONE_VM | CLONE_VFORK)`; thread
//! dan address space bersama baru datang di versi berikutnya.

use std::ffi::{CString, c_char, c_int};
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;

// Fungsi musl; Rust std sudah me-link libc secara statis.
unsafe extern "C" {
    fn fork() -> c_int;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char)
    -> c_int;
    fn waitpid(pid: c_int, status: *mut c_int, options: c_int) -> c_int;
    fn setpgid(pid: c_int, pgid: c_int) -> c_int;
    fn tcsetpgrp(fd: c_int, pgrp: c_int) -> c_int;
    fn getpid() -> c_int;
    fn signal(signal: c_int, handler: usize) -> usize;
    fn _exit(code: c_int) -> !;
}

const SIGINT: c_int = 2;
const SIGQUIT: c_int = 3;
const SIGPIPE: c_int = 13;
const SIGTSTP: c_int = 20;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const WNOHANG: c_int = 1;
const ENOENT: i32 = 2;
const EINTR: i32 = 4;

/// Sinyal terminal yang diabaikan shell tetapi tidak oleh perintahnya.
const JOB_SIGNALS: [c_int; 3] = [SIGINT, SIGQUIT, SIGTSTP];

fn main() {
    for signal_number in JOB_SIGNALS {
        // SAFETY: mengabaikan sinyal tidak memasang kode apa pun.
        unsafe { signal(signal_number, SIG_IGN) };
    }

    let stdin = io::stdin();
    let mut line = String::new();
    let mut status = 0;
    loop {
        reap_orphans();
        print!("krypton$ ");
        let _ = io::stdout().flush();

        line.clear();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                // Akhir input (`^D`).
                println!();
                std::process::exit(status);
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("minish: read: {error}");
                std::process::exit(1);
            }
        }

        let last = status.to_string();
        let words: Vec<&str> = line
            .split_whitespace()
            .map(|word| if word == "$?" { last.as_str() } else { word })
            .collect();
        let Some((&command, args)) = words.split_first() else {
            continue;
        };
        status = match command {
            "exit" => std::process::exit(match args.first() {
                Some(code) => code.parse().unwrap_or(2),
                None => status,
            }),
            "echo" => {
                println!("{}", args.join(" "));
                0
            }
            "help" => {
                println!("builtins: echo, exit [code], help");
                println!("other commands run from /bin; $? is the last status");
                0
            }
            _ => run(&words),
        };
    }
}

/// Menjalankan program sebagai proses anak di foreground; mengembalikan
/// statusnya seperti `$?` di shell POSIX.
fn run(words: &[&str]) -> i32 {
    let command = words[0];
    let path = if command.contains('/') {
        command.to_string()
    } else {
        format!("/bin/{command}")
    };
    let (Ok(path), Ok(args)) = (
        CString::new(path),
        words
            .iter()
            .map(|w| CString::new(*w))
            .collect::<Result<Vec<_>, _>>(),
    ) else {
        eprintln!("minish: {command}: invalid argument");
        return 2;
    };
    let env: Vec<CString> = std::env::vars_os()
        .filter_map(|(key, value)| {
            let mut entry = key.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            CString::new(entry).ok()
        })
        .collect();
    // Semua alokasi selesai sebelum `fork`.
    let argv = null_terminated(&args);
    let envp = null_terminated(&env);

    // SAFETY: proses ini hanya punya satu thread.
    let pid = unsafe { fork() };
    if pid < 0 {
        eprintln!("minish: fork: {}", io::Error::last_os_error());
        return 1;
    }
    if pid == 0 {
        // Anak: kembalikan sinyal ke bawaan sebelum menjadi foreground,
        // supaya `^C` yang datang sesudahnya menghentikan perintah ini.
        for signal_number in JOB_SIGNALS.into_iter().chain([SIGPIPE]) {
            // SAFETY: memulihkan aksi bawaan.
            unsafe { signal(signal_number, SIG_DFL) };
        }
        // SAFETY: `argv` dan `envp` adalah array pointer ke string yang
        // masih hidup, diakhiri pointer nol.
        unsafe {
            setpgid(0, 0);
            tcsetpgrp(0, getpid());
            execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
        }
        let error = io::Error::last_os_error();
        let code = if error.raw_os_error() == Some(ENOENT) {
            eprintln!("minish: {command}: not found");
            127
        } else {
            eprintln!("minish: {command}: {error}");
            126
        };
        // SAFETY: keluar tanpa menjalankan destruktor salinan milik induk.
        unsafe { _exit(code) };
    }

    // Induk juga mengatur process group anak, supaya tidak bergantung pada
    // siapa yang berjalan lebih dulu.
    // SAFETY: tanpa pointer.
    unsafe {
        setpgid(pid, pid);
        tcsetpgrp(0, pid);
    }
    let mut wait_status = 0;
    let reaped = loop {
        // SAFETY: `wait_status` bisa ditulis.
        let reaped = unsafe { waitpid(pid, &mut wait_status, 0) };
        if reaped >= 0 || io::Error::last_os_error().raw_os_error() != Some(EINTR) {
            break reaped;
        }
    };
    // SAFETY: tanpa pointer.
    unsafe { tcsetpgrp(0, getpid()) };
    if reaped < 0 {
        eprintln!("minish: wait: {}", io::Error::last_os_error());
        return 1;
    }

    let signal_number = wait_status & 0x7f;
    if signal_number == 0 {
        return (wait_status >> 8) & 0xff;
    }
    match signal_number {
        // `^C` sudah tampil sebagai gema; cukup pindah baris.
        SIGINT => println!(),
        number => println!("{}", signal_name(number)),
    }
    128 + signal_number
}

fn null_terminated(strings: &[CString]) -> Vec<*const c_char> {
    strings
        .iter()
        .map(|s| s.as_ptr())
        .chain([std::ptr::null()])
        .collect()
}

fn signal_name(number: c_int) -> String {
    match number {
        3 => "Quit".into(),
        4 => "Illegal instruction".into(),
        6 => "Aborted".into(),
        7 => "Bus error".into(),
        8 => "Floating point exception".into(),
        9 => "Killed".into(),
        11 => "Segmentation fault".into(),
        15 => "Terminated".into(),
        number => format!("Killed by signal {number}"),
    }
}

/// Shell ini biasanya init (pid 1): proses yatim pindah kepadanya dan harus
/// diambil statusnya supaya tidak menjadi zombie selamanya.
fn reap_orphans() {
    let mut status = 0;
    // SAFETY: `status` bisa ditulis.
    while unsafe { waitpid(-1, &mut status, WNOHANG) } > 0 {}
}

//! Tes proses user di dalam kernel. Program ujinya ada di `userland/`.

use core::time::Duration;

use super::*;
use crate::mm::frame;
use crate::tasks::block_on;

fn run(path: &str) -> (ExitStatus, Vec<u8>) {
    let child = spawn(path).unwrap_or_else(|e| panic!("spawning {path}: {e}"));
    let status = block_on(child.exit);
    (status, child.process.output())
}

/// Menunggu sampai `condition` benar, dengan batas waktu supaya tes yang
/// salah gagal dengan pesan alih-alih menggantung. Batasnya longgar karena
/// di QEMU tanpa KVM satu `execve` bisa memakan lebih dari satu detik.
fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let deadline = time::uptime() + Duration::from_secs(60);
    while !condition() {
        assert!(time::uptime() < deadline, "timed out waiting for {what}");
        block_on(kasync::sleep(Duration::from_millis(1)));
    }
}

/// Terminal kembali ke keadaan awal: mode kanonik, tanpa input sisa.
fn reset_tty() {
    crate::tty::set_termios(::tty::Termios::DEFAULT, true);
}

/// Sisa frame setelah tes, dibandingkan dengan sebelumnya. Sisa kecil boleh:
/// slab heap kernel menyimpan satu slab kosong per kelas.
fn assert_no_frame_leak(frames_before: usize) {
    let leaked = frames_before.saturating_sub(frame::stats().free_frames);
    assert!(leaked < 8, "{leaked} frames not returned after exit");
}

fn killed_by_segfault_at(status: ExitStatus, expected: u64) -> bool {
    matches!(status, ExitStatus::Killed(KillReason::Segfault { address, .. }) if address == expected)
}

ktest::ktest! {
    fn hello_runs_in_user_mode_and_frees_its_memory() {
        let frames_before = frame::stats().free_frames;
        let (status, output) = run("/bin/hello");
        assert_eq!(status, ExitStatus::Exited(0));
        assert_eq!(output, b"Hello from user space!\n");
        // Address space (stack, kode, page table) dibebaskan.
        assert_no_frame_leak(frames_before);
    }

    fn syscalls_return_linux_results_and_errors() {
        let (status, output) = run("/bin/syscalls");
        assert_eq!(status, ExitStatus::Exited(0), "check {status:?} failed");
        assert_eq!(output, b"syscalls ok\n");
    }

    fn user_sse_state_is_kept_per_process() {
        let a = spawn("/bin/fpu").expect("spawn");
        let b = spawn("/bin/fpu").expect("spawn");
        let (a, b) = block_on(async move { (a.exit.await, b.exit.await) });
        assert_eq!((a, b), (ExitStatus::Exited(0), ExitStatus::Exited(0)));
    }

    fn faulting_programs_are_killed_and_the_kernel_survives() {
        let (status, _) = run("/bin/segfault");
        assert!(killed_by_segfault_at(status, 0x10), "{status:?}");
        let (status, _) = run("/bin/kernel_read");
        assert!(killed_by_segfault_at(status, 0xffff_ffff_8000_0000), "{status:?}");
        let (status, _) = run("/bin/privileged");
        assert_eq!(status, ExitStatus::Killed(KillReason::GeneralProtection));
    }

    fn spinning_programs_are_preempted_and_can_be_killed() {
        let child = spawn("/bin/spin").expect("spawn");
        // Program itu tidak pernah melakukan syscall; task kernel ini tetap
        // berjalan karena interrupt timer merebut CPU darinya.
        let started = time::uptime();
        block_on(kasync::sleep(Duration::from_millis(30)));
        let waited = (time::uptime() - started).as_millis();
        assert!(waited < 200, "kernel task waited {waited} ms behind a spinning program");
        assert!(!child.exit.is_finished());

        child.process.kill();
        assert_eq!(block_on(child.exit), ExitStatus::Killed(KillReason::Signal(SIGKILL)));
    }

    fn memory_syscalls_follow_linux_semantics() {
        let (status, output) = run("/bin/memory");
        assert_eq!(status, ExitStatus::Exited(0), "check {status:?} failed");
        assert_eq!(output, b"memory ok\n");
    }

    fn writing_a_read_only_mapping_is_killed() {
        let (status, _) = run("/bin/readonly_write");
        let ExitStatus::Killed(KillReason::Segfault { address, error }) = status else {
            panic!("expected a segfault, got {status:?}");
        };
        assert_eq!(address % 4096, 8);
        assert!(alloc::format!("{error}").contains("protection violation"), "{error}");
    }

    fn unmodified_musl_static_pie_runs() {
        let frames_before = frame::stats().free_frames;
        let child = spawn_with(
            "/bin/musl-hello",
            &["/bin/musl-hello", "first", "second"],
            &["HOME=/home/krypton", "TERM=linux"],
        )
        .expect("spawn");
        let status = block_on(child.exit);
        let output = alloc::string::String::from_utf8(child.process.output()).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(7), "output:\n{output}");
        assert_eq!(
            output,
            "Hello from musl and Rust std!\n\
             args: [\"/bin/musl-hello\", \"first\", \"second\"]\n\
             HOME=/home/krypton\n\
             sum of squares: 332833500, big buffer: 8388608 bytes\n\
             pi is about 3.1416\n\
             thread-local counter: 3\n"
        );
        // Buffer 8 MiB (lewat `mmap`) dan seluruh address space kembali.
        assert_no_frame_leak(frames_before);
    }

    fn fork_copies_on_write_and_wait4_reports_children() {
        let frames_before = frame::stats().free_frames;
        let (status, output) = run("/bin/fork");
        assert_eq!(status, ExitStatus::Exited(0), "check {status:?} failed");
        // Anak yang menjalankan `/bin/hello` lewat `execve` menulis ke stdout
        // yang sama dengan induknya.
        assert_eq!(output, b"Hello from user space!\nfork ok\n");
        // Frame bersama milik induk dan belasan anak kembali semua.
        assert_no_frame_leak(frames_before);
    }

    fn the_stack_grows_on_demand_until_its_limit() {
        let frames_before = frame::stats().free_frames;
        let (status, output) = run("/bin/stack");
        assert_eq!(output, b"stack ok\n");
        let ExitStatus::Killed(KillReason::Segfault { address, .. }) = status else {
            panic!("expected a segfault past the stack, got {status:?}");
        };
        let below_stack = loader::STACK_BOTTOM - 64 * 1024..loader::STACK_BOTTOM;
        assert!(below_stack.contains(&address), "fault at {address:#x}");
        // Stack 8 MiB yang terisi penuh dibebaskan.
        assert_no_frame_leak(frames_before);
    }

    fn terminal_lines_are_edited_canonically_and_raw_mode_passes_bytes() {
        reset_tty();
        let child = spawn("/bin/ttyread").expect("spawn");
        // "wrold" diperbaiki dengan empat DEL; `^D` di awal baris berarti
        // akhir file.
        crate::tty::input(b"hello wrold\x7f\x7f\x7f\x7forld\n\x04");
        wait_for("raw mode", || {
            !crate::tty::termios().canonical() || child.exit.is_finished()
        });
        // Di mode raw, DEL hanyalah byte biasa.
        crate::tty::input(b"ab\x7fc");
        let status = block_on(child.exit);
        let output = alloc::string::String::from_utf8(child.process.output()).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(0), "output:\n{output}");
        assert_eq!(output, "line: hello world\neof\nraw: [97, 98, 127, 99]\n");
        assert!(crate::tty::termios().canonical(), "terminal settings not restored");
    }

    fn ctrl_c_interrupts_the_foreground_process_group() {
        reset_tty();
        let child = spawn("/bin/spin").expect("spawn");
        assert_eq!(crate::tty::foreground_group(), child.process.pgid());
        crate::tty::input(b"\x03");
        assert_eq!(block_on(child.exit), ExitStatus::Killed(KillReason::Signal(SIGINT)));
    }

    fn ctrl_c_on_the_keyboard_interrupts_the_foreground_process_group() {
        if !crate::keyboard::present() {
            log::warn!("no PS/2 controller; skipping");
            return;
        }
        reset_tty();
        let child = spawn("/bin/spin").expect("spawn");
        // Ctrl ditekan, C ditekan dan dilepas, Ctrl dilepas.
        crate::keyboard::inject(&[0x1d, 0x2e, 0xae, 0x9d]);
        assert_eq!(block_on(child.exit), ExitStatus::Killed(KillReason::Signal(SIGINT)));
    }

    fn the_shell_runs_builtins_and_programs_with_job_control() {
        reset_tty();
        let frames_before = frame::stats().free_frames;
        let shell = spawn("/bin/minish").expect("spawn");
        crate::tty::input(
            b"echo hello   krypton\nhello\nmusl-hello one two\nnope\necho $?\nspin\n",
        );
        // `^C` hanya untuk `spin`: tunggu sampai program itu sudah di-`execve`
        // dan menjadi foreground. Shell sendiri mengabaikan `^C`.
        wait_for("spin in the foreground", || {
            shell.exit.is_finished()
                || !processes_where(|p| {
                    p.name() == "spin" && p.pgid() == crate::tty::foreground_group()
                })
                .is_empty()
        });
        crate::tty::input(b"\x03echo after $?\nexit 3\n");
        let status = block_on(shell.exit);
        let output = alloc::string::String::from_utf8(shell.process.output()).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(3), "output:\n{output}");
        for expected in [
            "krypton$ hello krypton\n",
            "krypton$ Hello from user space!\n",
            // `argv[0]` adalah nama perintah seperti diketik.
            "args: [\"musl-hello\", \"one\", \"two\"]\n",
            "krypton$ minish: nope: not found\n",
            "krypton$ 127\n",
            "krypton$ after 130\n",
        ] {
            assert!(output.contains(expected), "missing {expected:?} in:\n{output}");
        }
        assert_eq!(crate::tty::foreground_group(), shell.process.pgid());
        assert_no_frame_leak(frames_before);
    }

    fn file_syscalls_follow_linux_semantics() {
        let frames_before = frame::stats().free_frames;
        let (status, output) = run("/bin/files");
        let output = alloc::string::String::from_utf8(output).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(0), "output:\n{output}");
        assert_eq!(output, "files ok\n");
        assert_no_frame_leak(frames_before);
    }

    fn busybox_sh_runs_commands_from_the_initramfs() {
        reset_tty();
        let frames_before = frame::stats().free_frames;
        let shell = spawn("/bin/sh").expect("spawn");
        // `hello` dicari lewat `PATH` bawaan busybox; `/usr/bin` adalah
        // symlink ke `/bin`.
        crate::tty::input(b"echo hi-$((6*7))\nls /usr/bin/\nhello\ncd /usr/bin; pwd -P\nexit 7\n");
        let status = block_on(shell.exit);
        let output = alloc::string::String::from_utf8(shell.process.output()).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(7), "output:\n{output}");
        for expected in ["hi-42\n", "busybox", "Hello from user space!\n", "/bin\n"] {
            assert!(output.contains(expected), "missing {expected:?} in:\n{output}");
        }
        reset_tty();
        assert_no_frame_leak(frames_before);
    }

    fn busybox_draws_on_the_screen_terminal() {
        reset_tty();
        let shell = spawn("/bin/sh").expect("spawn");
        crate::tty::input(
            b"clear; printf '\\033[1;32mgreen\\033[0m plain\\n'; stty size\nexit 4\n",
        );
        let status = block_on(shell.exit);
        let output = alloc::string::String::from_utf8(shell.process.output()).expect("UTF-8");
        assert_eq!(status, ExitStatus::Exited(4), "output:\n{output}");
        let winsize = crate::tty::winsize();
        let size = alloc::format!("\n{} {}\n", winsize.rows, winsize.columns);
        assert!(output.contains(&size), "missing {size:?} in:\n{output}");

        let Some(lines) = crate::logger::console_lines() else {
            log::warn!("no framebuffer console; skipping the screen check");
            return;
        };
        assert_eq!(
            (usize::from(winsize.columns), usize::from(winsize.rows)),
            crate::logger::console_size().expect("console")
        );
        // `clear` mengosongkan layar, dan escape warna tidak tampil sebagai
        // teks.
        assert_eq!(lines.first().map(String::as_str), Some("green plain"), "{lines:?}");
        assert_eq!(lines.get(1), Some(&size.trim().into()), "{lines:?}");
    }

    fn missing_programs_are_reported() {
        assert!(matches!(spawn("/bin/does-not-exist"), Err(SpawnError::NotFound)));
    }
}

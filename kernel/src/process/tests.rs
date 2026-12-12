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

fn killed_by_segfault_at(status: ExitStatus, expected: u64) -> bool {
    matches!(status, ExitStatus::Killed(KillReason::Segfault { address, .. }) if address == expected)
}

ktest::ktest! {
    fn hello_runs_in_user_mode_and_frees_its_memory() {
        let frames_before = frame::stats().free_frames;
        let (status, output) = run("/bin/hello");
        assert_eq!(status, ExitStatus::Exited(0));
        assert_eq!(output, b"Hello from user space!\n");
        // Address space (stack 128 KiB, kode, page table) dibebaskan. Sisa
        // kecil boleh: slab heap kernel menyimpan satu slab kosong per kelas.
        let leaked = frames_before.saturating_sub(frame::stats().free_frames);
        assert!(leaked < 8, "{leaked} frames not returned after exit");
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
        assert_eq!(block_on(child.exit), ExitStatus::Killed(KillReason::Requested));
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
        let leaked = frames_before.saturating_sub(frame::stats().free_frames);
        assert!(leaked < 8, "{leaked} frames not returned after exit");
    }

    fn missing_programs_are_reported() {
        assert!(matches!(spawn("/bin/does-not-exist"), Err(SpawnError::NotFound)));
    }
}

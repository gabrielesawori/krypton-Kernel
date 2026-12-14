//! `cargo xtask`: alat build Krypton.
//!
//! Membangun kernel, membuat image ISO bootable (BIOS dan UEFI) dengan Limine,
//! menjalankan QEMU, dan menjalankan semua tes. Sengaja hanya memakai `std`
//! supaya cepat dikompilasi dan tidak menambah dependensi.

use std::env;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const KERNEL_PACKAGE: &str = "krypton";
const KERNEL_TARGET: &str = "x86_64-unknown-none";
/// Crate yang dikompilasi untuk target bare-metal, jadi juga dicek clippy untuk target itu.
const KERNEL_CRATES: &[&str] = &[
    "krypton", "acpi", "arch", "console", "cpio", "elf", "kasync", "keyboard", "ktest", "mm",
    "tty", "vfs",
];

/// Program user di `userland/` yang dimasukkan ke `/bin` di initramfs.
const USER_PROGRAMS: &[&str] = &[
    "hello",
    "syscalls",
    "fpu",
    "segfault",
    "kernel_read",
    "privileged",
    "spin",
    "memory",
    "readonly_write",
    "fork",
    "stack",
    "ttyread",
    "files",
];

/// Program Linux biasa (Rust std + musl, static-pie) di `userland/musl/`,
/// juga dimasukkan ke `/bin`.
const MUSL_PROGRAMS: &[&str] = &["musl-hello", "minish"];
const MUSL_TARGET: &str = "x86_64-unknown-linux-musl";

/// Busybox dibangun dari source (statis, musl) dengan konfigurasi di
/// `userland/busybox/config`.
const BUSYBOX_VERSION: &str = "1.38.0";
/// SHA-256 tarball, sama dengan `busybox-1.38.0.tar.bz2.sha256` resmi.
const BUSYBOX_SHA256: &str = "34f9ea6ff8636f2c9241153b9114eefa9e65674a45318ae1ef95bb5f31c53bb2";

const LIMINE_VERSION: &str = "11.4.1";
const LIMINE_REPO: &str = "https://github.com/Limine-Bootloader/Limine.git";
/// Commit dari tag `v11.4.1-binary`. Hasil clone diverifikasi terhadap hash
/// ini supaya tag yang dipindah tidak diam-diam mengganti bootloader.
const LIMINE_COMMIT: &str = "5be26a73d7b7b4d4477d18be94e1d16e615adf56";

/// Status keluar QEMU saat kernel menulis 0x10 ke isa-debug-exit.
const QEMU_EXIT_SUCCESS: i32 = (0x10 << 1) | 1;
const TEST_TIMEOUT: Duration = Duration::from_secs(120);
/// Emulasi TCG kira-kira sepuluh kali lebih lambat daripada KVM.
const TEST_TIMEOUT_TCG: Duration = Duration::from_secs(400);

const USAGE: &str = "\
Usage: cargo xtask <command> [options]

Commands:
  build    Build the kernel
  image    Build the kernel and a bootable ISO (BIOS + UEFI)
  run      Build the ISO and boot it in QEMU
  test     Run host unit tests and loom model checks, then in-kernel tests in QEMU
  check    Run rustfmt and clippy on host and kernel crates
  gdb      Attach GDB to a kernel started with `run --gdb`

Options:
  --release       Build with optimizations
  --bios          Boot with legacy BIOS firmware
  --uefi          Boot with UEFI firmware (OVMF)
                  (`run` defaults to UEFI; `test` runs both unless one is given)
  --smp <n>       Number of CPUs (default: 2)
  --mem <size>    Guest memory, e.g. 512M or 2G (default: 512M)
  --gdb           Start QEMU paused, waiting for GDB on localhost:1234
  --headless      Do not open a QEMU window; serial output only
  --no-kvm        Do not use KVM even when it is available
  --skip-host     test: skip host unit tests and loom model checks

Environment:
  KRYPTON_OVMF_CODE, KRYPTON_OVMF_VARS   Paths to the OVMF firmware files";

type Result<T = (), E = String> = std::result::Result<T, E>;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> Result {
    let Some((command, rest)) = args.split_first() else {
        return Err(format!("missing command\n\n{USAGE}"));
    };
    let opts = Options::parse(rest)?;
    let paths = Paths::new()?;

    match command.as_str() {
        "build" => build_kernel(&paths, &opts, false).map(drop),
        "image" => build_image(&paths, &opts, false).map(drop),
        "run" => run_qemu(&paths, &opts),
        "test" => test(&paths, &opts),
        "check" => check(&paths),
        "gdb" => gdb(&paths, &opts),
        "help" | "-h" | "--help" => {
            println!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command `{other}`\n\n{USAGE}")),
    }
}

// ---------------------------------------------------------------------------
// Opsi dan path

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Firmware {
    Bios,
    Uefi,
}

impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Firmware::Bios => "BIOS",
            Firmware::Uefi => "UEFI",
        })
    }
}

struct Options {
    release: bool,
    firmware: Option<Firmware>,
    smp: u32,
    memory: String,
    gdb: bool,
    headless: bool,
    kvm: bool,
    skip_host: bool,
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut opts = Options {
            release: false,
            firmware: None,
            smp: 2,
            memory: "512M".to_owned(),
            gdb: false,
            headless: false,
            kvm: true,
            skip_host: false,
        };

        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--release" => opts.release = true,
                "--bios" => opts.set_firmware(Firmware::Bios)?,
                "--uefi" => opts.set_firmware(Firmware::Uefi)?,
                "--smp" => {
                    let value = option_value(&mut args, "--smp")?;
                    opts.smp =
                        value.parse().ok().filter(|&n| n >= 1).ok_or_else(|| {
                            format!("--smp expects a positive number, got `{value}`")
                        })?;
                }
                "--mem" => opts.memory = option_value(&mut args, "--mem")?.to_owned(),
                "--gdb" => opts.gdb = true,
                "--headless" => opts.headless = true,
                "--no-kvm" => opts.kvm = false,
                "--skip-host" => opts.skip_host = true,
                other => return Err(format!("unknown option `{other}`\n\n{USAGE}")),
            }
        }
        Ok(opts)
    }

    fn set_firmware(&mut self, firmware: Firmware) -> Result {
        match self.firmware {
            Some(existing) if existing != firmware => {
                Err("--bios and --uefi cannot be combined".to_owned())
            }
            _ => {
                self.firmware = Some(firmware);
                Ok(())
            }
        }
    }

    fn profile_dir(&self) -> &'static str {
        if self.release { "release" } else { "debug" }
    }
}

fn option_value<'a>(args: &mut impl Iterator<Item = &'a String>, name: &str) -> Result<&'a str> {
    args.next()
        .map(String::as_str)
        .ok_or_else(|| format!("{name} expects a value"))
}

struct Paths {
    /// Root workspace.
    root: PathBuf,
    /// Direktori output cargo.
    target: PathBuf,
    /// Direktori untuk image, Limine, dan file sementara QEMU.
    build: PathBuf,
}

impl Paths {
    fn new() -> Result<Self> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .ok_or("xtask must live inside the workspace")?
            .to_path_buf();
        let target = match env::var_os("CARGO_TARGET_DIR") {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                if dir.is_absolute() {
                    dir
                } else {
                    env::current_dir()
                        .map_err(|e| format!("current dir: {e}"))?
                        .join(dir)
                }
            }
            None => root.join("target"),
        };
        let build = root.join("build");
        Ok(Paths {
            root,
            target,
            build,
        })
    }

    fn kernel(&self, opts: &Options) -> PathBuf {
        self.target
            .join(KERNEL_TARGET)
            .join(opts.profile_dir())
            .join(KERNEL_PACKAGE)
    }
}

// ---------------------------------------------------------------------------
// Perintah

fn build_kernel(paths: &Paths, opts: &Options, ktest: bool) -> Result<PathBuf> {
    let mut cmd = cargo(paths, "build");
    cmd.args(["--package", KERNEL_PACKAGE, "--target", KERNEL_TARGET]);
    if opts.release {
        cmd.arg("--release");
    }
    if ktest {
        cmd.args(["--features", "ktest"]);
    }
    exec(&mut cmd)?;
    Ok(paths.kernel(opts))
}

/// Membangun image ISO hibrida yang bisa di-boot lewat BIOS maupun UEFI.
/// Perintah `cargo` yang dijalankan di workspace `dir` (relatif ke root).
/// Direktori kerjanya penting: `.cargo/config.toml` di sana memilih target
/// (dan code model) untuk program user.
fn userland_cargo(paths: &Paths, dir: &str, subcommand: &str) -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.arg(subcommand).current_dir(paths.root.join(dir));
    cmd
}

/// Workspace program user: direktori, target, dan program yang dimasukkan.
const USER_WORKSPACES: &[(&str, &str, &[&str])] = &[
    ("userland", KERNEL_TARGET, USER_PROGRAMS),
    ("userland/musl", MUSL_TARGET, MUSL_PROGRAMS),
];

/// Membangun program user lalu mengemasnya menjadi initramfs (cpio newc).
fn build_initramfs(paths: &Paths) -> Result<PathBuf> {
    let (busybox, applets) = build_busybox(paths)?;

    let mut archive = cpio::Builder::new();
    archive
        .add_dir("bin")
        .add_dir("dev")
        .add_dir("usr")
        // Seperti `mknod`; nomornya mengikuti Linux (lihat `Device` di
        // kernel).
        .add_char_device("dev/console", 0o600, 5, 1)
        .add_char_device("dev/tty", 0o666, 5, 0)
        .add_char_device("dev/null", 0o666, 1, 3)
        .add_char_device("dev/zero", 0o666, 1, 5)
        .add_symlink("usr/bin", "../bin");

    let data = fs::read(&busybox).map_err(|e| format!("reading {}: {e}", busybox.display()))?;
    archive.add_file("bin/busybox", 0o755, &data);
    for applet in &applets {
        archive.add_symlink(&format!("bin/{applet}"), "busybox");
    }

    for &(dir, target, programs) in USER_WORKSPACES {
        let mut build = userland_cargo(paths, dir, "build");
        build.arg("--release");
        exec(&mut build)?;
        let binaries = paths
            .root
            .join(dir)
            .join("target")
            .join(target)
            .join("release");
        for program in programs {
            let path = binaries.join(program);
            let data = fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
            archive.add_file(&format!("bin/{program}"), 0o755, &data);
        }
    }
    let initramfs = paths.build.join("initramfs.cpio");
    create_dir_all(&paths.build)?;
    fs::write(&initramfs, archive.finish())
        .map_err(|e| format!("writing {}: {e}", initramfs.display()))?;
    Ok(initramfs)
}

/// Mencari compiler C untuk musl: `KRYPTON_MUSL_CC`, atau `musl-gcc`.
fn musl_cc() -> Result<String> {
    let cc = env::var("KRYPTON_MUSL_CC").unwrap_or_else(|_| "musl-gcc".into());
    match Command::new(&cc).arg("--version").output() {
        Ok(output) if output.status.success() => Ok(cc),
        _ => Err(format!(
            "`{cc}` not found; busybox is built with musl. Install it with\n\
             \x20 Fedora:        sudo dnf install musl-gcc musl-libc-static\n\
             \x20 Debian/Ubuntu: sudo apt install musl-tools\n\
             or set KRYPTON_MUSL_CC to a musl C compiler"
        )),
    }
}

/// Mengunduh source busybox (sekali, dengan verifikasi SHA-256) lalu
/// membangunnya. Mengembalikan path biner dan nama applet-nya.
fn build_busybox(paths: &Paths) -> Result<(PathBuf, Vec<String>)> {
    let cc = musl_cc()?;
    let name = format!("busybox-{BUSYBOX_VERSION}");
    let source = paths.build.join(&name);
    if !source.join("Makefile").exists() {
        create_dir_all(&paths.build)?;
        let tarball = paths.build.join(format!("{name}.tar.bz2"));
        if !tarball.exists() {
            let partial = paths.build.join(format!("{name}.tar.bz2.part"));
            let mut curl = Command::new("curl");
            curl.args(["--fail", "--silent", "--show-error", "--location"])
                .args(["--retry", "3", "--output"])
                .arg(&partial)
                .arg(format!("https://busybox.net/downloads/{name}.tar.bz2"));
            exec(&mut curl)?;
            fs::rename(&partial, &tarball)
                .map_err(|e| format!("renaming {}: {e}", partial.display()))?;
        }
        let output = Command::new("sha256sum")
            .arg(&tarball)
            .output()
            .map_err(|e| spawn_error("sha256sum", &e))?;
        let digest = String::from_utf8_lossy(&output.stdout);
        let digest = digest.split_whitespace().next().unwrap_or_default();
        if digest != BUSYBOX_SHA256 {
            fs::remove_file(&tarball)
                .map_err(|e| format!("removing {}: {e}", tarball.display()))?;
            return Err(format!(
                "{name}.tar.bz2 has SHA-256 {digest}, expected {BUSYBOX_SHA256}; \
                 deleted it, refusing to build"
            ));
        }
        remove_dir_all_if_exists(&source)?;
        let mut tar = Command::new("tar");
        tar.arg("-xjf").arg(&tarball).arg("-C").arg(&paths.build);
        exec(&mut tar)?;
    }

    // `.config` dibuat ulang dari fragmen setiap kali fragmen berubah.
    let fragment_path = paths.root.join("userland").join("busybox").join("config");
    let fragment = fs::read_to_string(&fragment_path)
        .map_err(|e| format!("reading {}: {e}", fragment_path.display()))?;
    let stamp = source.join(".krypton-config");
    if fs::read_to_string(&stamp).ok().as_deref() != Some(fragment.as_str()) {
        configure_busybox(&source, &fragment)?;
        fs::write(&stamp, &fragment).map_err(|e| format!("writing {}: {e}", stamp.display()))?;
    }

    let jobs = std::thread::available_parallelism().map_or(1, usize::from);
    let mut make = Command::new("make");
    make.arg("--silent")
        .arg("-C")
        .arg(&source)
        .arg(format!("-j{jobs}"))
        .arg(format!("CC={cc}"))
        .args(["busybox", "busybox.links"]);
    exec(&mut make)?;

    let links = source.join("busybox.links");
    let links =
        fs::read_to_string(&links).map_err(|e| format!("reading {}: {e}", links.display()))?;
    let applets = links
        .lines()
        .filter_map(|line| line.rsplit('/').next())
        .filter(|applet| !applet.is_empty())
        .map(String::from)
        .collect();
    Ok((source.join("busybox"), applets))
}

/// Membuat `.config` busybox dari fragmen. `allnoconfig` busybox memaksa
/// semua opsi menjadi `n` (juga yang diberikan lewat `KCONFIG_ALLCONFIG`),
/// jadi fragmen digabung setelahnya, lalu `oldconfig` mengisi sub-opsi yang
/// tidak disebut dengan nilai bawaannya. Setiap baris fragmen diperiksa
/// masih berlaku setelah itu.
fn configure_busybox(source: &Path, fragment: &str) -> Result {
    let wanted: Vec<(&str, &str)> = fragment
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('=')
                .ok_or(format!("bad busybox config line `{line}`"))
        })
        .collect::<Result<_>>()?;
    let config_line = |name: &str, value: &str| {
        if value == "n" {
            format!("# {name} is not set")
        } else {
            format!("{name}={value}")
        }
    };
    let make = |target: &str| -> Result {
        let mut make = Command::new("make");
        make.arg("--silent")
            .arg("-C")
            .arg(source)
            .arg(target)
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        exec(&mut make)
    };

    make("allnoconfig")?;
    let path = source.join(".config");
    let config =
        fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let defines = |line: &str, name: &str| {
        line.strip_prefix(name)
            .is_some_and(|rest| rest.starts_with('='))
            || line == format!("# {name} is not set")
    };
    let mut merged: Vec<String> = config
        .lines()
        .filter(|line| !wanted.iter().any(|(name, _)| defines(line, name)))
        .map(String::from)
        .collect();
    merged.extend(wanted.iter().map(|(name, value)| config_line(name, value)));
    fs::write(&path, merged.join("\n") + "\n")
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    make("oldconfig")?;

    let config =
        fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    for (name, value) in &wanted {
        let expected = config_line(name, value);
        // Opsi yang dimatikan boleh hilang sama sekali (tersembunyi).
        let ok = config.lines().any(|line| line == expected)
            || (*value == "n" && !config.lines().any(|line| defines(line, name)));
        if !ok {
            return Err(format!(
                "busybox option `{name}={value}` did not take effect \
                 (unknown option or unmet dependency?)"
            ));
        }
    }
    Ok(())
}

fn build_image(paths: &Paths, opts: &Options, ktest: bool) -> Result<PathBuf> {
    let kernel = build_kernel(paths, opts, ktest)?;
    let initramfs = build_initramfs(paths)?;
    let limine = ensure_limine(paths)?;

    let name = if ktest { "krypton-ktest" } else { "krypton" };
    let iso_root = paths.build.join(format!("{name}-iso"));
    let iso = paths.build.join(format!("{name}.iso"));

    remove_dir_all_if_exists(&iso_root)?;
    let boot_dir = iso_root.join("boot");
    let limine_dir = boot_dir.join("limine");
    let efi_dir = iso_root.join("EFI").join("BOOT");
    create_dir_all(&limine_dir)?;
    create_dir_all(&efi_dir)?;

    copy(&kernel, &boot_dir.join("krypton"))?;
    copy(&initramfs, &boot_dir.join("initramfs.cpio"))?;
    copy(
        &paths.root.join("kernel").join("limine.conf"),
        &limine_dir.join("limine.conf"),
    )?;
    for file in [
        "limine-bios.sys",
        "limine-bios-cd.bin",
        "limine-uefi-cd.bin",
    ] {
        copy(&limine.join(file), &limine_dir.join(file))?;
    }
    for file in ["BOOTX64.EFI", "BOOTIA32.EFI"] {
        copy(&limine.join(file), &efi_dir.join(file))?;
    }

    let mut xorriso = Command::new("xorriso");
    xorriso
        .args(["-as", "mkisofs", "-quiet", "-R", "-r", "-J"])
        .args(["-b", "boot/limine/limine-bios-cd.bin"])
        .args(["-no-emul-boot", "-boot-load-size", "4", "-boot-info-table"])
        .args(["-hfsplus", "-apm-block-size", "2048"])
        .args(["--efi-boot", "boot/limine/limine-uefi-cd.bin"])
        .args([
            "-efi-boot-part",
            "--efi-boot-image",
            "--protective-msdos-label",
        ])
        .arg(&iso_root)
        .arg("-o")
        .arg(&iso);
    exec(&mut xorriso)?;
    exec(
        Command::new(limine.join("limine"))
            .args(["bios-install", "--quiet"])
            .arg(&iso),
    )?;

    eprintln!("image: {}", iso.display());
    Ok(iso)
}

fn run_qemu(paths: &Paths, opts: &Options) -> Result {
    let iso = build_image(paths, opts, false)?;
    let firmware = opts.firmware.unwrap_or(Firmware::Uefi);
    let mut qemu = qemu_command(paths, opts, &iso, firmware, false)?;
    if opts.gdb {
        let release = if opts.release { " --release" } else { "" };
        eprintln!("QEMU is paused; attach with `cargo xtask gdb{release}` in another terminal");
    }
    eprintln!("serial console on this terminal; press Ctrl-A X to quit QEMU");
    exec(&mut qemu)
}

fn test(paths: &Paths, opts: &Options) -> Result {
    if !opts.skip_host {
        eprintln!("==> host unit tests");
        let mut cmd = cargo(paths, "test");
        cmd.args(["--workspace", "--exclude", KERNEL_PACKAGE]);
        exec(&mut cmd)?;

        eprintln!("==> loom model checks (kasync)");
        let mut loom = cargo(paths, "test");
        loom.args(["--package", "kasync", "--release", "--lib"])
            .env("RUSTFLAGS", "--cfg loom")
            // Tanpa batas, jumlah urutan yang dijelajahi meledak. Bug urutan
            // memori biasanya hanya butuh satu-dua perpindahan thread.
            .env("LOOM_MAX_PREEMPTIONS", "3")
            // `--cfg loom` mengubah semua flag kompilasi; direktori terpisah
            // menjaga cache build biasa tetap utuh.
            .env("CARGO_TARGET_DIR", paths.root.join("target").join("loom"));
        exec(&mut loom)?;
    }

    let iso = build_image(paths, opts, true)?;
    let firmwares = match opts.firmware {
        Some(firmware) => vec![firmware],
        None => vec![Firmware::Bios, Firmware::Uefi],
    };
    for firmware in firmwares {
        eprintln!("==> in-kernel tests ({firmware})");
        let mut qemu = qemu_command(paths, opts, &iso, firmware, true)?;
        // Tanpa stdin, QEMU tidak mengubah mode terminal.
        qemu.stdin(Stdio::null());
        let timeout = if uses_kvm(opts) {
            TEST_TIMEOUT
        } else {
            TEST_TIMEOUT_TCG
        };
        let status = run_with_timeout(&mut qemu, timeout)?;
        match status.code() {
            Some(QEMU_EXIT_SUCCESS) => eprintln!("==> in-kernel tests passed ({firmware})"),
            Some(code) => {
                return Err(format!(
                    "in-kernel tests failed under {firmware} (QEMU exit status {code})"
                ));
            }
            None => return Err(format!("QEMU was killed by a signal ({status})")),
        }
    }
    Ok(())
}

fn check(paths: &Paths) -> Result {
    let mut fmt = cargo(paths, "fmt");
    fmt.args(["--all", "--check"]);
    exec(&mut fmt)?;

    let mut host = cargo(paths, "clippy");
    host.args([
        "--workspace",
        "--exclude",
        KERNEL_PACKAGE,
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ]);
    exec(&mut host)?;

    for &(dir, _, _) in USER_WORKSPACES {
        let mut user_fmt = userland_cargo(paths, dir, "fmt");
        user_fmt.arg("--check");
        exec(&mut user_fmt)?;
        let mut user_clippy = userland_cargo(paths, dir, "clippy");
        user_clippy.args(["--release", "--", "-D", "warnings"]);
        exec(&mut user_clippy)?;
    }

    for features in [None, Some("krypton/ktest")] {
        let mut kernel = cargo(paths, "clippy");
        for krate in KERNEL_CRATES {
            kernel.args(["--package", krate]);
        }
        kernel.args(["--target", KERNEL_TARGET]);
        if let Some(features) = features {
            kernel.args(["--features", features]);
        }
        kernel.args(["--", "-D", "warnings"]);
        exec(&mut kernel)?;
    }
    Ok(())
}

fn gdb(paths: &Paths, opts: &Options) -> Result {
    let kernel = paths.kernel(opts);
    if !kernel.exists() {
        return Err("kernel not built yet; start it with `cargo xtask run --gdb` first".to_owned());
    }
    let mut gdb = Command::new("gdb");
    gdb.arg("-q")
        .arg(&kernel)
        .args(["-ex", "target remote localhost:1234"]);
    exec(&mut gdb)
}

// ---------------------------------------------------------------------------
// Limine, QEMU, dan firmware

/// Mengunduh dan menyiapkan Limine (sekali saja; hasilnya disimpan di `build/`).
fn ensure_limine(paths: &Paths) -> Result<PathBuf> {
    let dir = paths.build.join(format!("limine-{LIMINE_VERSION}"));
    if dir.join("limine").exists() {
        return Ok(dir);
    }

    if !dir.join("Makefile").exists() {
        remove_dir_all_if_exists(&dir)?;
        create_dir_all(&paths.build)?;
        let mut clone = Command::new("git");
        clone
            .args(["clone", "--quiet", "--depth=1", "--branch"])
            .arg(format!("v{LIMINE_VERSION}-binary"))
            .arg(LIMINE_REPO)
            .arg(&dir);
        exec(&mut clone)?;

        let output = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .map_err(|e| spawn_error("git", &e))?;
        let commit = String::from_utf8_lossy(&output.stdout);
        if commit.trim() != LIMINE_COMMIT {
            remove_dir_all_if_exists(&dir)?;
            return Err(format!(
                "Limine v{LIMINE_VERSION} checkout is at commit {}, expected {LIMINE_COMMIT}; \
                 refusing to use it",
                commit.trim()
            ));
        }
    }

    // Membangun utilitas host `limine` (dipakai untuk `bios-install`).
    let mut make = Command::new("make");
    make.arg("--quiet").arg("-C").arg(&dir);
    exec(&mut make)?;
    Ok(dir)
}

fn qemu_command(
    paths: &Paths,
    opts: &Options,
    iso: &Path,
    firmware: Firmware,
    test: bool,
) -> Result<Command> {
    let mut qemu = Command::new("qemu-system-x86_64");
    qemu.args(["-machine", "q35", "-m", &opts.memory])
        .args(["-smp", &opts.smp.to_string()])
        .arg("-no-reboot")
        .arg("-cdrom")
        .arg(iso);
    if test {
        qemu.args(["-serial", "stdio"]);
    } else {
        // Serial adalah terminal shell: `^C` diteruskan ke guest
        // (`signal=off`), dan monitor QEMU di-multiplex di sana (Ctrl-A C);
        // keluar dengan Ctrl-A X.
        qemu.args([
            "-chardev",
            "stdio,id=serial0,mux=on,signal=off",
            "-serial",
            "chardev:serial0",
            "-mon",
            "chardev=serial0,mode=readline",
        ]);
    }

    // KVM jauh lebih cepat, tapi breakpoint GDB lebih andal di TCG.
    if uses_kvm(opts) {
        qemu.args(["-accel", "kvm", "-cpu", "host"]);
    } else {
        qemu.args(["-accel", "tcg", "-cpu", "max"]);
    }

    if firmware == Firmware::Uefi {
        let (code, vars_template) = find_ovmf()?;
        // Setiap jalan memakai salinan VARS yang bersih.
        let name = if test {
            "ovmf-vars-ktest.fd"
        } else {
            "ovmf-vars.fd"
        };
        let vars = paths.build.join(name);
        copy(&vars_template, &vars)?;
        qemu.arg("-drive")
            .arg(format!(
                "if=pflash,format=raw,unit=0,readonly=on,file={}",
                code.display()
            ))
            .arg("-drive")
            .arg(format!(
                "if=pflash,format=raw,unit=1,file={}",
                vars.display()
            ));
    }

    if test || opts.headless {
        qemu.args(["-display", "none"]);
    }
    if test {
        qemu.args(["-device", "isa-debug-exit,iobase=0xf4,iosize=0x04"]);
    }
    if opts.gdb {
        qemu.args(["-s", "-S"]);
    }
    Ok(qemu)
}

/// QEMU memakai KVM: diminta, tidak sedang di-debug dengan GDB (breakpoint
/// software lebih andal di TCG), dan `/dev/kvm` bisa dipakai.
fn uses_kvm(opts: &Options) -> bool {
    opts.kvm && !opts.gdb && kvm_available()
}

fn kvm_available() -> bool {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/kvm")
        .is_ok()
}

/// Mencari firmware OVMF (UEFI untuk QEMU) di lokasi umum distro Linux.
fn find_ovmf() -> Result<(PathBuf, PathBuf)> {
    if let (Some(code), Some(vars)) = (
        env::var_os("KRYPTON_OVMF_CODE"),
        env::var_os("KRYPTON_OVMF_VARS"),
    ) {
        return Ok((code.into(), vars.into()));
    }

    const CANDIDATES: &[(&str, &str)] = &[
        // Debian, Ubuntu
        (
            "/usr/share/OVMF/OVMF_CODE_4M.fd",
            "/usr/share/OVMF/OVMF_VARS_4M.fd",
        ),
        // Fedora
        (
            "/usr/share/edk2/ovmf/OVMF_CODE.fd",
            "/usr/share/edk2/ovmf/OVMF_VARS.fd",
        ),
        // Arch Linux
        (
            "/usr/share/edk2/x64/OVMF_CODE.4m.fd",
            "/usr/share/edk2/x64/OVMF_VARS.4m.fd",
        ),
        // Lainnya
        (
            "/usr/share/OVMF/OVMF_CODE.fd",
            "/usr/share/OVMF/OVMF_VARS.fd",
        ),
    ];
    CANDIDATES
        .iter()
        .map(|&(code, vars)| (PathBuf::from(code), PathBuf::from(vars)))
        .find(|(code, vars)| code.exists() && vars.exists())
        .ok_or_else(|| {
            "OVMF (UEFI firmware for QEMU) not found; install it \
             (Fedora: `sudo dnf install edk2-ovmf`, Debian/Ubuntu: `sudo apt install ovmf`) \
             or set KRYPTON_OVMF_CODE and KRYPTON_OVMF_VARS"
                .to_owned()
        })
}

// ---------------------------------------------------------------------------
// Utilitas proses dan filesystem

fn cargo(paths: &Paths, subcommand: &str) -> Command {
    let mut cmd = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cmd.arg(subcommand)
        .arg("--manifest-path")
        .arg(paths.root.join("Cargo.toml"));
    cmd
}

fn exec(cmd: &mut Command) -> Result {
    eprintln!("$ {}", CommandLine(cmd));
    let status = cmd
        .status()
        .map_err(|e| spawn_error(&program_name(cmd), &e))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{}` failed ({status})", program_name(cmd)))
    }
}

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> Result<ExitStatus> {
    eprintln!("$ {}", CommandLine(cmd));
    let program = program_name(cmd);
    let mut child = cmd.spawn().map_err(|e| spawn_error(&program, &e))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| format!("waiting for {program}: {e}"))?
        {
            return Ok(status);
        }
        if start.elapsed() > timeout {
            // Proses mungkin sudah keluar sendiri di antara dua pemeriksaan.
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "`{program}` timed out after {} s",
                timeout.as_secs()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn program_name(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program());
    program
        .file_name()
        .unwrap_or(program.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn spawn_error(program: &str, error: &io::Error) -> String {
    if error.kind() != ErrorKind::NotFound {
        return format!("failed to start `{program}`: {error}");
    }
    let hint = match program {
        "xorriso" => {
            "install it (Fedora: `sudo dnf install xorriso`, Debian/Ubuntu: `sudo apt install xorriso`)"
        }
        "qemu-system-x86_64" => {
            "install QEMU (Fedora: `sudo dnf install qemu-system-x86`, \
             Debian/Ubuntu: `sudo apt install qemu-system-x86`)"
        }
        _ => "make sure it is installed and on PATH",
    };
    format!("`{program}` not found; {hint}")
}

/// Menampilkan perintah seperti yang akan diketik di shell.
struct CommandLine<'a>(&'a Command);

impl fmt::Display for CommandLine<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let program = self.0.get_program().to_string_lossy();
        let program = if program.ends_with("cargo") {
            "cargo".into()
        } else {
            program
        };
        write!(f, "{program}")?;
        for arg in self.0.get_args() {
            let arg = arg.to_string_lossy();
            if arg.contains(' ') {
                write!(f, " '{arg}'")?
            } else {
                write!(f, " {arg}")?
            }
        }
        Ok(())
    }
}

fn create_dir_all(path: &Path) -> Result {
    fs::create_dir_all(path).map_err(|e| format!("creating {}: {e}", path.display()))
}

fn remove_dir_all_if_exists(path: &Path) -> Result {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => {
            Err(format!("removing {}: {e}", path.display()))
        }
        _ => Ok(()),
    }
}

fn copy(from: &Path, to: &Path) -> Result {
    fs::copy(from, to)
        .map(drop)
        .map_err(|e| format!("copying {} to {}: {e}", from.display(), to.display()))
}

//! Memasang linker script kernel saat membangun untuk target bare-metal.

use std::env;

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo");
    let arch = env::var("CARGO_CFG_TARGET_ARCH").expect("CARGO_CFG_TARGET_ARCH is set by cargo");
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();

    if os == "none" {
        println!("cargo::rustc-link-arg-bins=-T{manifest_dir}/linker-{arch}.ld");
        println!("cargo::rerun-if-changed=linker-{arch}.ld");
    }
}

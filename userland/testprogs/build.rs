//! Memasang linker script untuk semua program user.

fn main() {
    let dir = std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo");
    println!("cargo::rerun-if-changed=user.ld");
    println!("cargo::rustc-link-arg-bins=-T{dir}/user.ld");
}

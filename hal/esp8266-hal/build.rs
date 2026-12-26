use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    fs::write(out.join("rom.x"), include_bytes!("rom.x")).expect("failed to write rom.x");
    let mut script = include_str!("link.x").to_owned();
    if env::var_os("CARGO_FEATURE_QEMU").is_some() {
        script.push_str(include_str!("qemu-net.x"));
    }
    fs::write(out.join("link.x"), script).expect("failed to write link.x");
    println!("cargo:rerun-if-changed=qemu-net.x");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=rom.x");
    println!("cargo:rerun-if-changed=link.x");
}

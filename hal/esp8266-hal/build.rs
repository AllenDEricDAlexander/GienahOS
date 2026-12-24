use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    fs::write(out.join("rom.x"), include_bytes!("rom.x")).expect("failed to write rom.x");
    fs::write(out.join("link.x"), include_bytes!("link.x")).expect("failed to write link.x");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=rom.x");
    println!("cargo:rerun-if-changed=link.x");
}

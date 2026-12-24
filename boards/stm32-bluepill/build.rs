use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

const QEMU_LM3S_MEMORY_X: &[u8] = b"MEMORY\n{\n  FLASH : ORIGIN = 0x00000000, LENGTH = 256K\n  RAM   : ORIGIN = 0x20000000, LENGTH = 64K\n}\n";

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mem_bytes: &[u8] = if env::var_os("CARGO_FEATURE_QEMU").is_some() {
        QEMU_LM3S_MEMORY_X
    } else {
        include_bytes!("memory.x")
    };
    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(mem_bytes)
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
}

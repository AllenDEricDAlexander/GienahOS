use std::{env, fs, path::PathBuf};

fn main() {
    let qemu = env::var_os("CARGO_FEATURE_QEMU").is_some();
    let loader = env::var_os("CARGO_FEATURE_BOOTLOADER").is_some();
    let single = env::var_os("CARGO_FEATURE_QEMU_SINGLE").is_some();
    // Keep the trailer out of the application. LM3S uses retained SRAM for its
    // journal, whereas the ZET6 reserves the last two 2-KiB internal Flash pages.
    let (origin, flash, ram) = match (qemu, loader) {
        (false, false) => (0x0800_0000, 0x80000, 0x10000),
        (false, true) => (0x0800_4000, 0x7b000 - 32, 0x10000),
        (true, false) => (0, 0x40000, 0x10000),
        (true, true) if single => (0x4000, 0x3b800 - 32, 0xf800),
        (true, true) => (0x4000, 0x1c000 - 32, 0xf800),
    };
    let memory = format!(
        "MEMORY {{
            FLASH : ORIGIN = {origin:#x}, LENGTH = {flash:#x}
            RAM : ORIGIN = 0x20000000, LENGTH = {ram:#x}
        }}
        ASSERT(_stack_start - __euninit >= 4096, \"Insufficient Cortex-M startup/ISR stack\");
        "
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("memory.x"), memory).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=build.rs");
}

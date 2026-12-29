use std::{env, fs, path::PathBuf};

fn main() {
    let qemu = env::var_os("CARGO_FEATURE_QEMU").is_some();
    let stm32f103ze = env::var_os("CARGO_FEATURE_STM32F103ZE").is_some();
    let sample_a = env::var_os("CARGO_FEATURE_SAMPLE_A").is_some();
    let sample_b = env::var_os("CARGO_FEATURE_SAMPLE_B").is_some();
    assert!(
        !(sample_a && sample_b),
        "select exactly one sample application slot"
    );
    assert!(
        qemu || !(sample_a || sample_b),
        "sample firmware requires QEMU"
    );

    let (flash_address, flash_size, ram_size) = if qemu {
        let (origin, size) = if sample_a {
            (0x0000_4000, 0x0001_BFE0)
        } else if sample_b {
            (0x0002_0000, 0x0001_BFE0)
        } else {
            (0x0000_0000, 0x0000_4000)
        };
        (origin, size, 0xF800)
    } else if stm32f103ze {
        (0x0800_0000, 0x4000, 0x10000)
    } else {
        (0x0800_0000, 0x3000, 0x5000)
    };

    let memory = format!(
        "MEMORY {{\n  FLASH : ORIGIN = 0x{flash_address:08X}, LENGTH = 0x{flash_size:X}\n  RAM : ORIGIN = 0x20000000, LENGTH = 0x{ram_size:X}\n}}\n"
    );
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(out.join("memory.x"), memory).expect("write memory.x");
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=build.rs");
}

use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let memory = if env::var_os("CARGO_FEATURE_QEMU").is_some() {
        // lm3s6965evb boots at address zero with a 256 KiB flash and
        // 64 KiB SRAM; the physical STM32 uses its separate memory-stm32.x.
        "MEMORY {\nFLASH : ORIGIN = 0, LENGTH = 256K\nRAM : ORIGIN = 0x20000000, LENGTH = 64K\n}\nASSERT(_stack_start - __euninit >= 2048, \"Insufficient Cortex-M startup/ISR stack\");\n"
    } else {
        println!("cargo:rerun-if-env-changed=GIENAH_YB_DMP");
        let image = env::var_os("GIENAH_YB_DMP")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("../../../../target/yb-dmp/dmp-0327.bin"));
        println!("cargo:rerun-if-changed={}", image.display());
        let data = fs::read(&image)
            .expect("prepare the local 0327 DMP image with tools/build/prepare_balance_dmp.py");
        assert_eq!(data.len(), 3062, "invalid DMP image length");
        // Also guard bare cargo invocations. The profile packager checks
        // SHA-256 against the original 0327 extraction before and after link.
        let mut crc = !0u32;
        for byte in &data {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        assert_eq!(!crc, 0x44cc502f, "unexpected DMP image");
        fs::write(out.join("dmp-0327.bin"), data).unwrap();
        include_str!("memory-stm32.x")
    };
    fs::write(out.join("memory.x"), memory).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory-stm32.x");
    println!("cargo:rerun-if-changed=build.rs");
}

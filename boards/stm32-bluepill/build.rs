use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let qemu = env::var_os("CARGO_FEATURE_QEMU").is_some();
    let loader = env::var_os("CARGO_FEATURE_BOOTLOADER").is_some();
    let slot_b = env::var_os("CARGO_FEATURE_SLOT_B").is_some();
    if slot_b && !qemu {
        panic!("STM32F103C8 has one application slot. Slot B requires the QEMU board");
    }
    let memory = if loader {
        // Leave space for the image trailer. The LM3S flash controller is
        // not emulated, so its reset journal lives at the top of SRAM.
        let (base, length, ram) = match (qemu, slot_b) {
            (true, true) => (0x20000, 0x1bfe0, 0xf800),
            (true, false) => (0x4000, 0x1bfe0, 0xf800),
            (false, _) => (0x0800_3000, 0xc7e0, 20 * 1024),
        };
        format!("MEMORY {{\nFLASH : ORIGIN = {base:#x}, LENGTH = {length:#x}\nRAM : ORIGIN = 0x20000000, LENGTH = {ram:#x}\n}}\n")
    } else if qemu {
        "MEMORY {\nFLASH : ORIGIN = 0, LENGTH = 256K\nRAM : ORIGIN = 0x20000000, LENGTH = 64K\n}\n"
            .into()
    } else {
        include_str!("memory.x").into()
    };
    // All the task stacks are in statics/heap. MSP is reserved for startup and IRQs.
    let memory = memory + "ASSERT(_stack_start - __euninit >= 2048, \"Insufficient Cortex-M startup/ISR stack\");\n";
    fs::write(out.join("memory.x"), memory).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");
}

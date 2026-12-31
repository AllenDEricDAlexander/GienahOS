//! Emit dual-target RV64GC linker script (`huashan-pi-link.x`) into `OUT_DIR`:
//! - `--features qemu`: QEMU `riscv64` `-M virt -bios none` RAM at `0x8000_0000` (`2 MiB`).
//! - Hardware default: Sophgo CV1812H `BLCP_2ND` (`C906L`) carveout at `0x8FE0_0000` (`2 MiB`),
//!   overridable via `GIENAH_CV1812H_RUNADDR` hex environment variable.

use std::{env, fs, path::PathBuf};

const QEMU_VIRT_RUNADDR: u64 = 0x8000_0000;
const DEFAULT_BLCP_2ND_RUNADDR: u64 = 0x8FE0_0000;

fn parse_runaddr(raw: &str) -> u64 {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    let cleaned: String = hex.chars().filter(|&c| c != '_').collect();
    assert!(
        !cleaned.is_empty(),
        "GIENAH_CV1812H_RUNADDR must be a non-empty hex address"
    );
    let addr = u64::from_str_radix(&cleaned, 16)
        .unwrap_or_else(|e| panic!("invalid GIENAH_CV1812H_RUNADDR '{raw}': {e}"));
    assert!(
        addr != 0 && (addr & 0xF) == 0,
        "GIENAH_CV1812H_RUNADDR ({addr:#x}) must be non-zero and 16-byte aligned"
    );
    addr
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=GIENAH_CV1812H_RUNADDR");

    let origin = if env::var_os("CARGO_FEATURE_QEMU").is_some() {
        QEMU_VIRT_RUNADDR
    } else {
        match env::var("GIENAH_CV1812H_RUNADDR") {
            Ok(val) if !val.trim().is_empty() => parse_runaddr(&val),
            _ => DEFAULT_BLCP_2ND_RUNADDR,
        }
    };

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let script = format!(
        r#"OUTPUT_ARCH(riscv)
ENTRY(_start)

MEMORY
{{
    RAM (rwx) : ORIGIN = 0x{origin:08X}, LENGTH = 2M
}}

PHDRS
{{
    text   PT_LOAD FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    rw     PT_LOAD FLAGS(6);
}}

SECTIONS
{{
    . = ORIGIN(RAM);

    .text ORIGIN(RAM) : ALIGN(4)
    {{
        KEEP(*(.text.entry))
        *(.text .text.*)
    }} > RAM :text

    .rodata : ALIGN(8)
    {{
        *(.rodata .rodata.* .srodata .srodata.*)
    }} > RAM :rodata

    .data : ALIGN(16)
    {{
        __data_start = .;
        __sdata_start = .;
        *(.sdata .sdata.* .sdata2 .sdata2.*)
        PROVIDE(__global_pointer$ = __sdata_start + 0x800);
        *(.data .data.*)
        . = ALIGN(16);
        __data_end = .;
    }} > RAM :rw

    .bss (NOLOAD) : ALIGN(16)
    {{
        __bss_start = .;
        *(.sbss .sbss.* .gnu.linkonce.sb.*)
        *(.bss .bss.* .gnu.linkonce.b.* COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }} > RAM :rw

    .boot_stack (NOLOAD) : ALIGN(16)
    {{
        _boot_stack_bottom = .;
        . += 8192;
        . = ALIGN(16);
        _boot_stack_top = .;
    }} > RAM :rw

    /DISCARD/ :
    {{
        *(.eh_frame*)
        *(.comment*)
    }}
}}

ASSERT(_boot_stack_top <= ORIGIN(RAM) + LENGTH(RAM), "CV1812H BLCP_2ND 2 MiB region overflow");
"#
    );

    fs::write(out_dir.join("huashan-pi-link.x"), script).expect("write huashan-pi-link.x");
    println!("cargo:rustc-link-search={}", out_dir.display());
    println!("cargo:rustc-link-arg-bins=-Thuashan-pi-link.x");
}

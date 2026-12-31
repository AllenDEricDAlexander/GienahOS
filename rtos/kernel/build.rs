//! Firmware limits are resolved on the host. Only integers validated here are
//! embedded in a board build. Host tests always use the reference settings.
use std::{env, fs, path::PathBuf};

fn limit(name: &str, default: usize, min: usize, max: usize, embedded: bool) -> usize {
    println!("cargo:rerun-if-env-changed={name}");
    if !embedded {
        return default;
    }
    let Ok(value) = env::var(name) else {
        return default;
    };
    value
        .parse::<usize>()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .unwrap_or_else(|| panic!("{name} must be between {min} and {max}"))
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let embedded = matches!(
        env::var("CARGO_CFG_TARGET_ARCH").as_deref(),
        Ok("xtensa" | "arm" | "riscv64")
    );
    let tasks = limit("GIENAH_MAX_TASKS", 16, 4, 32, embedded);
    let timers = limit("GIENAH_MAX_TIMERS", 8, 1, 32, embedded);
    let slice = limit("GIENAH_TIME_SLICE_TICKS", 5, 1, 1000, embedded);
    let heap = limit("GIENAH_HEAP_BYTES", 0, 1024, 65536, embedded);
    assert_eq!(heap % 16, 0, "GIENAH_HEAP_BYTES must be 16-byte aligned");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("limits.rs");
    fs::write(
        output,
        format!(
            "pub const MAX_TASKS: usize = {tasks};\npub const MAX_TIMERS: usize = {timers};\n\
         pub const TIME_SLICE_TICKS: u32 = {slice};\nconst HEAP_OVERRIDE: usize = {heap};\n"
        ),
    )
    .unwrap();
}

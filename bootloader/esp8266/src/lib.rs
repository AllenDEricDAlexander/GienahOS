//! QEMU-only Xtensa LX106 second-stage loader support.
#![no_std]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

#[cfg(any(test, all(feature = "qemu", target_arch = "xtensa")))]
mod image;

#[cfg(all(feature = "qemu", target_arch = "xtensa"))]
mod handoff;
#[cfg(all(feature = "qemu", target_arch = "xtensa"))]
mod platform;
#[cfg(all(feature = "qemu", target_arch = "xtensa"))]
mod storage;
#[cfg(all(feature = "qemu", target_arch = "xtensa"))]
pub mod uart;

pub use gienah_bootloader::{BootDecision, BootError, BootState, Slot};

/// Reserved emulated RAM locations. These are specific to QEMU lx60-nommu;
/// none are a physical ESP8266 Flash or RAM address.
pub const SLOT_A: u32 = 0x6100_0000;
pub const SLOT_B: u32 = 0x6120_0000;
pub const SLOT_CAPACITY: usize = 2 * 1024 * 1024;
pub const FACTORY_SEED: u32 = 0x6210_0000;
pub const JOURNAL_PAGE_BYTES: usize = 4096;

#[cfg(all(feature = "qemu", target_arch = "xtensa"))]
pub use platform::{
    boot_state, confirm_boot, current_slot, jump, request_trial, reset, select_and_load, LoadedBoot,
};

//! Cortex-M3 bootloader and application confirmation. The STM32F103 physical
//! backend uses two independent flash pages for metadata and one application
//! slot. QEMU uses two independent flash image slots and retained SRAM metadata
//! pages because the LM3S machine does not emulate its flash controller.
#![no_std]

#[cfg(target_arch = "arm")]
mod platform;

pub use gienah_bootloader::{BootDecision, BootError, BootState, Slot};

pub const SLOT_TRAILER_BYTES: usize = gienah_bootloader::IMAGE_HEADER_BYTES;
pub const JOURNAL_PAGE_BYTES: usize = 1024;

#[cfg(feature = "qemu")]
pub const SLOT_A: (u32, usize) = (0x0000_4000, 0x0001_C000);
#[cfg(feature = "qemu")]
pub const SLOT_B: Option<(u32, usize)> = Some((0x0002_0000, 0x0001_C000));
#[cfg(not(feature = "qemu"))]
pub const SLOT_A: (u32, usize) = (0x0800_3000, 0x0000_C800);
#[cfg(not(feature = "qemu"))]
pub const SLOT_B: Option<(u32, usize)> = None;

#[cfg(target_arch = "arm")]
pub use platform::{
    boot_state, choose_boot, confirm_boot, jump, request_trial, reset, service_watchdog, uart,
};

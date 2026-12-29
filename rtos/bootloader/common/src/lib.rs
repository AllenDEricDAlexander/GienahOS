//! Portable boot image validation and power-loss-tolerant selection for MCU bootloaders.
#![no_std]

pub mod esp8266;
pub mod image;
pub mod journal;
pub mod select;

pub use image::{crc32, ImageError, ImageHeader, IMAGE_HEADER_BYTES};
pub use journal::{Journal, JournalError, JournalStorage, Record, JOURNAL_RECORD_BYTES};
pub use select::{BootDecision, BootError, BootPlan, BootState, Slot, Trial};

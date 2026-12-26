//! Cortex-M3 bootloader and application confirmation. The STM32F103 physical
//! backend uses two independent flash pages for metadata and one application
//! slot. QEMU uses two independent flash image slots and retained SRAM metadata
//! pages because the LM3S machine does not emulate its flash controller.
#![no_std]

#[cfg(target_arch = "arm")]
mod platform;
#[cfg(any(
    test,
    all(target_arch = "arm", not(feature = "qemu"), feature = "stm32f103ze")
))]
mod recovery;

pub use gienah_bootloader::{BootDecision, BootError, BootState, Slot};

pub const SLOT_TRAILER_BYTES: usize = gienah_bootloader::IMAGE_HEADER_BYTES;
#[cfg(any(feature = "qemu", not(feature = "stm32f103ze")))]
pub const JOURNAL_PAGE_BYTES: usize = 1024;
#[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
pub const JOURNAL_PAGE_BYTES: usize = 2048;

#[cfg(all(feature = "qemu", not(feature = "qemu-single")))]
pub const SLOT_A: (u32, usize) = (0x0000_4000, 0x0001_C000);
#[cfg(all(feature = "qemu", not(feature = "qemu-single")))]
pub const SLOT_B: Option<(u32, usize)> = Some((0x0002_0000, 0x0001_C000));
#[cfg(feature = "qemu-single")]
pub const SLOT_A: (u32, usize) = (0x0000_4000, 0x0003_B800);
#[cfg(feature = "qemu-single")]
pub const SLOT_B: Option<(u32, usize)> = None;
#[cfg(all(not(feature = "qemu"), not(feature = "stm32f103ze")))]
pub const SLOT_A: (u32, usize) = (0x0800_3000, 0x0000_C800);
#[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
pub const SLOT_A: (u32, usize) = (0x0800_4000, 0x0007_B000);
#[cfg(not(feature = "qemu"))]
pub const SLOT_B: Option<(u32, usize)> = None;

#[cfg(feature = "qemu")]
pub const RAM_END: u32 = 0x2000_F800;
#[cfg(all(not(feature = "qemu"), not(feature = "stm32f103ze")))]
pub const RAM_END: u32 = 0x2000_5000;
#[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
pub const RAM_END: u32 = 0x2001_0000;

// Real Flash metadata immediately follows the application slot. The LM3S
// emulation uses reserved SRAM instead of a physical Flash erase controller.
#[cfg(feature = "qemu")]
pub const JOURNAL_BASE: u32 = RAM_END;
#[cfg(not(feature = "qemu"))]
pub const JOURNAL_BASE: u32 = SLOT_A.0 + SLOT_A.1 as u32;

#[cfg(all(target_arch = "arm", not(feature = "qemu"), feature = "stm32f103ze"))]
pub use platform::serial_recovery;
#[cfg(target_arch = "arm")]
pub use platform::{
    boot_state, choose_boot, confirm_boot, jump, request_trial, reset, service_watchdog, uart,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_memory_layout() {
        assert_eq!(JOURNAL_BASE as usize % JOURNAL_PAGE_BYTES, 0);
        assert_eq!(SLOT_A.0 as usize % JOURNAL_PAGE_BYTES, 0);
        assert_eq!(SLOT_A.1 % JOURNAL_PAGE_BYTES, 0);
        #[cfg(all(feature = "qemu", not(feature = "qemu-single")))]
        {
            assert_eq!(SLOT_A, (0x4000, 0x1c000));
            assert_eq!(SLOT_B, Some((0x20000, 0x1c000)));
            assert_eq!(JOURNAL_BASE, 0x2000_f800);
            assert_eq!(JOURNAL_PAGE_BYTES, 0x400);
            assert_eq!(RAM_END, 0x2000_f800);
        }
        #[cfg(feature = "qemu-single")]
        {
            assert_eq!(SLOT_A, (0x4000, 0x3b800));
            assert_eq!(SLOT_A.0 + SLOT_A.1 as u32, 0x3f800);
            assert_eq!(SLOT_B, None);
            assert_eq!(JOURNAL_BASE, 0x2000_f800);
            assert_eq!(JOURNAL_PAGE_BYTES, 0x400);
            assert_eq!(RAM_END, 0x2000_f800);
        }
        #[cfg(all(not(feature = "qemu"), feature = "stm32f103ze"))]
        {
            assert_eq!(SLOT_A, (0x08004000, 0x7b000));
            assert_eq!(SLOT_B, None);
            assert_eq!(JOURNAL_BASE, 0x0807_f000);
            assert_eq!(JOURNAL_PAGE_BYTES, 0x800);
            assert_eq!(JOURNAL_BASE + 2 * JOURNAL_PAGE_BYTES as u32, 0x0808_0000);
            assert_eq!(RAM_END, 0x2001_0000);
        }
        #[cfg(all(not(feature = "qemu"), not(feature = "stm32f103ze")))]
        {
            assert_eq!(SLOT_A, (0x08003000, 0xc800));
            assert_eq!(SLOT_B, None);
            assert_eq!(JOURNAL_BASE, 0x0800_f800);
            assert_eq!(JOURNAL_PAGE_BYTES, 0x400);
            assert_eq!(JOURNAL_BASE + 2 * JOURNAL_PAGE_BYTES as u32, 0x0801_0000);
            assert_eq!(RAM_END, 0x2000_5000);
        }
    }
}

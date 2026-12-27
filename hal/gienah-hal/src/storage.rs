//! Unified Non-Volatile SPI Flash Storage, OTA Partition & SoC System Control Traits.

use crate::HalError;

/// Raw sector-addressed NOR/SPI Flash storage interface for wear-leveled config & OTA firmware slots.
pub trait FlashStorage {
    fn driver_name(&self) -> &'static str;

    /// Erase sector granularity in bytes (4096 B on standard SPI NOR Flash).
    fn sector_size(&self) -> u32 {
        4096
    }

    /// Total physical Flash chip capacity in bytes (e.g. `4 * 1024 * 1024` on NodeMCU ESP-12E/F).
    fn flash_capacity_bytes(&self) -> u32;

    /// Byte offsets `(slot_a, slot_b)` of the two 4 KiB ping-pong persistent config sectors.
    /// For a separate data-only chip both this and `ota_region()` return (0, 0).
    fn config_sector_offsets(&self) -> (u32, u32);

    /// Byte `(start_offset, capacity_bytes)` of the inactive OTA firmware download partition.
    /// Return (0, 0) together with zero config offsets on a data-only device.
    fn ota_region(&self) -> (u32, u32);

    /// Two dedicated, independently erasable sectors for optional file snapshots.
    /// An unassigned range is never inferred to be free by the OS.
    fn file_sectors(&self) -> Option<(u32, u32)> {
        None
    }

    /// Optional (offset, length) of a dedicated circular diagnostic journal.
    fn log_region(&self) -> Option<(u32, u32)> {
        None
    }

    /// Read `buf.len()` bytes starting at `offset`.
    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), HalError>;

    /// Erase the 4 KiB sector containing `sector_offset` (`sector_offset` must be sector-aligned).
    fn erase_sector(&mut self, sector_offset: u32) -> Result<(), HalError>;

    /// Program `data` starting at `offset` (erased `0xFF -> data` bits).
    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError>;
}

/// A separate allocator owned by a vendor runtime, e.g. ESP8266 NONOS/lwIP.
/// Values count payload bytes, excluding allocator headers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlatformHeap {
    pub total: u32,
    pub free: u32,
    pub minimum_free: u32,
    pub largest: u32,
    pub failures: u32,
}

/// Chip-level hardware RNG, reset diagnostics, OTA boot handoff, and software reboot control.
pub trait SystemControl {
    fn platform_heap(&self) -> Option<PlatformHeap> {
        None
    }

    /// Hardware true random 32-bit word (e.g. `WDEV_RND_REG` on ESP8266).
    fn random_u32(&mut self) -> u32;

    /// Unique 24/32-bit silicon identifier.
    fn chip_id(&self) -> u32;

    /// Active CPU clock frequency in MHz.
    fn cpu_freq_mhz(&self) -> u16;

    /// Human-readable reason for the most recent chip reset.
    fn reset_reason(&self) -> &'static str;

    /// Size of the currently running firmware image in Flash (bytes).
    fn firmware_size_bytes(&self) -> u32;

    /// Validate a staged OTA image at `ota_offset` (`image_size` bytes) without arming a reset.
    fn validate_ota_image(&mut self, _ota_offset: u32, _image_size: u32) -> Result<(), HalError> {
        Ok(())
    }

    /// Arm the bootloader (e.g. `eboot` `RTC_MEM` command block) to copy `image_size` bytes from
    /// `ota_offset` into the active boot partition on next reset, then trigger a software reboot.
    fn apply_ota_and_reboot(&mut self, ota_offset: u32, image_size: u32) -> Result<(), HalError>;

    /// Trigger a clean software reset of the MCU.
    fn reboot(&mut self) -> Result<(), HalError>;
}

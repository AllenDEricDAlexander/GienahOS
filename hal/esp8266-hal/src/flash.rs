//! ESP8266EX SPI NOR Flash Storage, `eboot` RTC OTA Handoff & Silicon System Control.
//!
//! ## 4 MB (`32 Mbit`) Flash Partition Safety Map
//! - `0x00_0000 .. 0x0F_FFFF` (`  1 MB`): Active Boot Header + Slot 0 `.irom0.text` XIP (**Write-Protected**)
//! - `0x10_0000 .. 0x1E_FFFF` (`960 KB`): OTA Download Staging Slot 1 (`Esp8266Flash::ota_region`)
//! - `0x3F_9000 .. 0x3F_9FFF` (`  4 KB`): Persistent `DeviceConfig` Ping-Pong Sector A
//! - `0x3F_A000 .. 0x3F_AFFF` (`  4 KB`): Persistent `DeviceConfig` Ping-Pong Sector B
//! - `0x3F_B000 .. 0x3F_FFFF` (` 20 KB`): ESP8266 `RF_CAL` & Wi-Fi Calibration Sectors (**Write-Protected**)
//!
//! On physical hardware, all SPI Flash erase/program/read operations execute from **IRAM**
//! (`.iram1.text`) with interrupts masked and XIP ICACHE temporarily suspended via Mask ROM.

use core::ptr;
use gienah_hal::{FlashStorage, HalError, SystemControl};

pub const FLASH_TOTAL_BYTES: u32 = 4 * 1024 * 1024;
pub const FLASH_SECTOR_BYTES: u32 = 4096;
pub const OTA_SLOT1_OFFSET: u32 = 0x10_0000;
pub const OTA_SLOT1_CAPACITY: u32 = 960 * 1024;
pub const CONFIG_SECTOR_A: u32 = 0x3F_9000;
pub const CONFIG_SECTOR_B: u32 = 0x3F_A000;
/// Boundary above which ESP8266 RF calibration & SDK parameters live — never overwrite!
pub const PROTECTED_RF_CAL_START: u32 = 0x3F_B000;

#[cfg(not(feature = "qemu"))]
const WDEV_RND_REG: usize = 0x3FF2_0E44;
#[cfg(not(feature = "qemu"))]
const RTC_MEM_BASE: *mut u32 = 0x6000_1200 as *mut u32;
const EBOOT_MAGIC: u32 = 0xEB00_1000;
const EBOOT_ACTION_COPY_RAW: u32 = 0x0000_0001;

#[inline]
fn is_writable_range(offset: u32, len: u32) -> bool {
    let Some(end) = offset.checked_add(len) else {
        return false;
    };
    offset >= OTA_SLOT1_OFFSET && end <= PROTECTED_RF_CAL_START
}

/// Compute `eboot_command.c`-compatible MSB-first CRC-32 (`poly = 0x04C11DB7`, init `0xFFFFFFFF`, no final XOR).
pub fn eboot_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &c in data {
        let mut mask = 0x80u8;
        while mask > 0 {
            let mut bit = (crc & 0x8000_0000) != 0;
            if (c & mask) != 0 {
                bit = !bit;
            }
            crc <<= 1;
            if bit {
                crc ^= 0x04C1_1DB7;
            }
            mask >>= 1;
        }
    }
    crc
}

// ============================================================================
// Physical ESP8266 Mask-ROM IRAM SPI Flash Primitives (`not(feature = "qemu")`)
// ============================================================================

#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
const DPORT_CACHE_CTRL_REG: usize = 0x3FF0_000C;
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
const DPORT_CACHE_READ_EN_BIT: u32 = 1 << 8;
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
const SPI0_CTRL_REG: usize = 0x6000_0208;
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
const SPI0_ENABLE_AHB_BIT: u32 = 1 << 17;
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
const SPI0_EXT3_REG: usize = 0x6000_02F8;

/// Suspend 32 KiB XIP ICACHE safely from IRAM (mirrors silicon `Cache_Read_Disable_2`),
/// drain any in-flight SPI0 AHB fetch, wait for flash idle, and ensure `flashchip->chip_size`
/// covers the full 4 MB (`0x40_0000`) SPI NOR range on bare-metal boots without NONOS SDK.
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
#[inline(always)]
unsafe fn iram_cache_suspend() -> *mut crate::rom::SpiFlashChip {
    let ctrl = ptr::read_volatile(DPORT_CACHE_CTRL_REG as *const u32);
    ptr::write_volatile(
        DPORT_CACHE_CTRL_REG as *mut u32,
        ctrl & !DPORT_CACHE_READ_EN_BIT,
    );
    while ptr::read_volatile(SPI0_EXT3_REG as *const u32) != 0 {}
    let spi_ctrl = ptr::read_volatile(SPI0_CTRL_REG as *const u32);
    ptr::write_volatile(SPI0_CTRL_REG as *mut u32, spi_ctrl & !SPI0_ENABLE_AHB_BIT);

    let fc = crate::rom::flashchip_ptr();
    if !fc.is_null() {
        crate::rom::rom_Wait_SPI_Idle(fc);
        if ptr::read_volatile(ptr::addr_of!((*fc).chip_size)) < FLASH_TOTAL_BYTES {
            ptr::write_volatile(ptr::addr_of_mut!((*fc).chip_size), FLASH_TOTAL_BYTES);
        }
    }
    fc
}

/// Wait for SPI0 NOR completion and re-enable XIP ICACHE (mirrors silicon `Cache_Read_Enable_2`).
#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
#[inline(always)]
unsafe fn iram_cache_resume(fc: *mut crate::rom::SpiFlashChip) {
    if !fc.is_null() {
        crate::rom::rom_Wait_SPI_Idle(fc);
    }
    let spi_ctrl = ptr::read_volatile(SPI0_CTRL_REG as *const u32);
    ptr::write_volatile(SPI0_CTRL_REG as *mut u32, spi_ctrl | SPI0_ENABLE_AHB_BIT);
    let ctrl = ptr::read_volatile(DPORT_CACHE_CTRL_REG as *const u32);
    ptr::write_volatile(
        DPORT_CACHE_CTRL_REG as *mut u32,
        ctrl | DPORT_CACHE_READ_EN_BIT,
    );
}

#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
#[link_section = ".iram1.text"]
#[inline(never)]
unsafe fn iram_spi_erase_sector(sector: u16) -> i32 {
    let prev_ps: u32;
    core::arch::asm!("rsil {0}, 15", out(reg) prev_ps, options(nomem, nostack));
    let fc = iram_cache_suspend();
    let rc = crate::rom::rom_SPIEraseSector(sector);
    iram_cache_resume(fc);
    core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
    rc
}

#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
#[link_section = ".iram1.text"]
#[inline(never)]
unsafe fn iram_spi_read_word(addr: u32, out_word: *mut u32) -> i32 {
    let prev_ps: u32;
    core::arch::asm!("rsil {0}, 15", out(reg) prev_ps, options(nomem, nostack));
    let fc = iram_cache_suspend();
    let rc = crate::rom::rom_SPIRead(addr, out_word, 4);
    iram_cache_resume(fc);
    core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
    rc
}

#[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
#[link_section = ".iram1.text"]
#[inline(never)]
unsafe fn iram_spi_write_word(addr: u32, word: u32) -> i32 {
    let prev_ps: u32;
    core::arch::asm!("rsil {0}, 15", out(reg) prev_ps, options(nomem, nostack));
    let w = word;
    let fc = iram_cache_suspend();
    let rc = crate::rom::rom_SPIWrite(addr, ptr::addr_of!(w), 4);
    iram_cache_resume(fc);
    core::arch::asm!("wsr {0}, ps", "rsync", in(reg) prev_ps, options(nomem, nostack));
    rc
}

// ============================================================================
// ESP8266 Flash Driver (Hardware SPI Flash or QEMU Virtual NOR Emulation)
// ============================================================================

#[cfg(feature = "qemu")]
const QEMU_CFG_WINDOW: usize = 256;
#[cfg(feature = "qemu")]
const QEMU_OTA_WINDOW: usize = 512;

pub struct Esp8266Flash {
    #[cfg(feature = "qemu")]
    cfg_a: [u8; QEMU_CFG_WINDOW],
    #[cfg(feature = "qemu")]
    cfg_b: [u8; QEMU_CFG_WINDOW],
    #[cfg(feature = "qemu")]
    ota_win: [u8; QEMU_OTA_WINDOW],
}

impl Esp8266Flash {
    pub const fn new() -> Self {
        Self {
            #[cfg(feature = "qemu")]
            cfg_a: [0xFF; QEMU_CFG_WINDOW],
            #[cfg(feature = "qemu")]
            cfg_b: [0xFF; QEMU_CFG_WINDOW],
            #[cfg(feature = "qemu")]
            ota_win: [0xFF; QEMU_OTA_WINDOW],
        }
    }
}

impl Default for Esp8266Flash {
    fn default() -> Self {
        Self::new()
    }
}

impl FlashStorage for Esp8266Flash {
    fn driver_name(&self) -> &'static str {
        #[cfg(not(feature = "qemu"))]
        {
            "esp8266-spi-flash(4MB)"
        }
        #[cfg(feature = "qemu")]
        {
            "qemu-esp8266-nor-flash(4MB)"
        }
    }

    fn flash_capacity_bytes(&self) -> u32 {
        FLASH_TOTAL_BYTES
    }

    fn config_sector_offsets(&self) -> (u32, u32) {
        (CONFIG_SECTOR_A, CONFIG_SECTOR_B)
    }

    fn ota_region(&self) -> (u32, u32) {
        (OTA_SLOT1_OFFSET, OTA_SLOT1_CAPACITY)
    }

    fn read(&mut self, offset: u32, buf: &mut [u8]) -> Result<(), HalError> {
        let Some(end) = offset.checked_add(buf.len() as u32) else {
            return Err(HalError::InvalidChannel);
        };
        if end > FLASH_TOTAL_BYTES {
            return Err(HalError::InvalidChannel);
        }

        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            let mut pos = 0usize;
            while pos < buf.len() {
                let cur_addr = offset + (pos as u32);
                let aligned = cur_addr & !3;
                let byte_in_word = (cur_addr & 3) as usize;
                let mut word = 0u32;
                if iram_spi_read_word(aligned, ptr::addr_of_mut!(word)) != 0 {
                    return Err(HalError::ProtocolError);
                }
                let bytes = word.to_le_bytes();
                let copy_n = (4 - byte_in_word).min(buf.len() - pos);
                buf[pos..pos + copy_n].copy_from_slice(&bytes[byte_in_word..byte_in_word + copy_n]);
                pos += copy_n;
            }
            return Ok(());
        }

        #[cfg(feature = "qemu")]
        {
            for (i, dst) in buf.iter_mut().enumerate() {
                let addr = offset + (i as u32);
                *dst = if addr >= CONFIG_SECTOR_A && addr < CONFIG_SECTOR_A + (QEMU_CFG_WINDOW as u32) {
                    self.cfg_a[(addr - CONFIG_SECTOR_A) as usize]
                } else if addr >= CONFIG_SECTOR_B && addr < CONFIG_SECTOR_B + (QEMU_CFG_WINDOW as u32) {
                    self.cfg_b[(addr - CONFIG_SECTOR_B) as usize]
                } else if addr >= OTA_SLOT1_OFFSET && addr < OTA_SLOT1_OFFSET + (QEMU_OTA_WINDOW as u32) {
                    self.ota_win[(addr - OTA_SLOT1_OFFSET) as usize]
                } else {
                    0xFF
                };
            }
            return Ok(());
        }

        #[cfg(all(not(target_arch = "xtensa"), not(feature = "qemu")))]
        {
            buf.fill(0xFF);
            Ok(())
        }
    }

    fn erase_sector(&mut self, sector_offset: u32) -> Result<(), HalError> {
        if (sector_offset & (FLASH_SECTOR_BYTES - 1)) != 0
            || !is_writable_range(sector_offset, FLASH_SECTOR_BYTES)
        {
            return Err(HalError::InvalidChannel);
        }

        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            let sec = (sector_offset / FLASH_SECTOR_BYTES) as u16;
            if iram_spi_erase_sector(sec) != 0 {
                return Err(HalError::ProtocolError);
            }
            return Ok(());
        }

        #[cfg(feature = "qemu")]
        {
            if sector_offset == CONFIG_SECTOR_A {
                self.cfg_a.fill(0xFF);
            } else if sector_offset == CONFIG_SECTOR_B {
                self.cfg_b.fill(0xFF);
            } else if sector_offset >= OTA_SLOT1_OFFSET
                && sector_offset < OTA_SLOT1_OFFSET + (QEMU_OTA_WINDOW as u32)
            {
                let start = (sector_offset - OTA_SLOT1_OFFSET) as usize;
                let end = (start + FLASH_SECTOR_BYTES as usize).min(QEMU_OTA_WINDOW);
                self.ota_win[start..end].fill(0xFF);
            }
            return Ok(());
        }

        #[cfg(all(not(target_arch = "xtensa"), not(feature = "qemu")))]
        {
            Ok(())
        }
    }

    fn write(&mut self, offset: u32, data: &[u8]) -> Result<(), HalError> {
        if !is_writable_range(offset, data.len() as u32) {
            return Err(HalError::InvalidChannel);
        }

        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            let mut pos = 0usize;
            while pos < data.len() {
                let cur_addr = offset + (pos as u32);
                let aligned = cur_addr & !3;
                let byte_in_word = (cur_addr & 3) as usize;
                let copy_n = (4 - byte_in_word).min(data.len() - pos);
                let mut bytes = [0xFFu8; 4];
                bytes[byte_in_word..byte_in_word + copy_n]
                    .copy_from_slice(&data[pos..pos + copy_n]);
                if iram_spi_write_word(aligned, u32::from_le_bytes(bytes)) != 0 {
                    return Err(HalError::ProtocolError);
                }
                pos += copy_n;
            }
            return Ok(());
        }

        #[cfg(feature = "qemu")]
        {
            for (i, &src) in data.iter().enumerate() {
                let addr = offset + (i as u32);
                // Real NOR Flash bit semantics: programming can only clear 1 -> 0 bits until erased!
                if addr >= CONFIG_SECTOR_A && addr < CONFIG_SECTOR_A + (QEMU_CFG_WINDOW as u32) {
                    self.cfg_a[(addr - CONFIG_SECTOR_A) as usize] &= src;
                } else if addr >= CONFIG_SECTOR_B && addr < CONFIG_SECTOR_B + (QEMU_CFG_WINDOW as u32) {
                    self.cfg_b[(addr - CONFIG_SECTOR_B) as usize] &= src;
                } else if addr >= OTA_SLOT1_OFFSET && addr < OTA_SLOT1_OFFSET + (QEMU_OTA_WINDOW as u32) {
                    self.ota_win[(addr - OTA_SLOT1_OFFSET) as usize] &= src;
                }
            }
            return Ok(());
        }

        #[cfg(all(not(target_arch = "xtensa"), not(feature = "qemu")))]
        {
            let _ = data;
            Ok(())
        }
    }
}

// ============================================================================
// ESP8266 System Control (`WDEV_RND_REG`, Reset Reason, `eboot` OTA & Reboot)
// ============================================================================

pub struct Esp8266SysControl {
    chip_id: u32,
    cpu_mhz: u16,
    prng_state: u32,
    pub last_ota_applied: Option<(u32, u32)>,
    pub reboot_count: u32,
}

impl Esp8266SysControl {
    pub const fn new(chip_id: u32, cpu_mhz: u16) -> Self {
        Self {
            chip_id,
            cpu_mhz,
            prng_state: 0x8266_CAFE ^ chip_id,
            last_ota_applied: None,
            reboot_count: 0,
        }
    }
}

impl SystemControl for Esp8266SysControl {
    fn random_u32(&mut self) -> u32 {
        let mut x = self.prng_state;
        if x == 0 {
            x = 0x9E37_79B9;
        }
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;

        #[cfg(target_arch = "xtensa")]
        {
            let ccount: u32;
            unsafe {
                core::arch::asm!("rsr {0}, ccount", out(reg) ccount, options(nomem, nostack));
            }
            x ^= ccount;
        }

        #[cfg(not(feature = "qemu"))]
        unsafe {
            x ^= crate::reg_read(WDEV_RND_REG);
        }

        self.prng_state = x;
        x
    }

    fn chip_id(&self) -> u32 {
        self.chip_id
    }

    fn cpu_freq_mhz(&self) -> u16 {
        self.cpu_mhz
    }

    fn reset_reason(&self) -> &'static str {
        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            match crate::rom::rom_rtc_get_reset_reason() {
                1 => "Power-On",
                2 => "External Pin",
                3 => "Software Restart",
                4 => "Hardware WDT",
                5 => "Deep-Sleep Wake",
                6 => "External System",
                _ => "Normal Boot",
            }
        }
        #[cfg(any(not(target_arch = "xtensa"), feature = "qemu"))]
        {
            "Power-On"
        }
    }

    fn firmware_size_bytes(&self) -> u32 {
        #[cfg(target_arch = "xtensa")]
        {
            extern "C" {
                static _iram_start: u8;
                static _iram_end: u8;
                static _data_start: u8;
                static _data_end: u8;
                static _irom0_start: u8;
                static _irom0_end: u8;
            }
            unsafe {
                let iram = (ptr::addr_of!(_iram_end) as usize)
                    .saturating_sub(ptr::addr_of!(_iram_start) as usize);
                let data = (ptr::addr_of!(_data_end) as usize)
                    .saturating_sub(ptr::addr_of!(_data_start) as usize);
                let irom = (ptr::addr_of!(_irom0_end) as usize)
                    .saturating_sub(ptr::addr_of!(_irom0_start) as usize);
                (iram + data + irom) as u32
            }
        }
        #[cfg(not(target_arch = "xtensa"))]
        {
            65_536
        }
    }

    fn apply_ota_and_reboot(&mut self, ota_offset: u32, image_size: u32) -> Result<(), HalError> {
        if image_size == 0 || image_size > OTA_SLOT1_CAPACITY {
            return Err(HalError::InvalidChannel);
        }
        self.last_ota_applied = Some((ota_offset, image_size));

        // Build exact 128-byte (32-word) `eboot_command` struct expected by ESP8266 `eboot.elf`
        let mut words = [0u32; 32];
        words[0] = EBOOT_MAGIC;
        words[1] = EBOOT_ACTION_COPY_RAW;
        words[2] = ota_offset;
        words[3] = 0x0000_0000;
        words[4] = image_size;

        let mut raw_124 = [0u8; 124];
        for i in 0..31 {
            let b = words[i].to_le_bytes();
            raw_124[i * 4..i * 4 + 4].copy_from_slice(&b);
        }
        words[31] = eboot_crc32(&raw_124);

        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            for (i, &w) in words.iter().enumerate() {
                ptr::write_volatile(RTC_MEM_BASE.add(i), w);
            }
            let fc = crate::rom::flashchip_ptr();
            if !fc.is_null() {
                crate::rom::rom_Wait_SPI_Idle(fc);
            }
            crate::rom::rom_software_reset();
        }

        #[cfg(any(not(target_arch = "xtensa"), feature = "qemu"))]
        {
            let _ = words;
            self.reboot_count = self.reboot_count.wrapping_add(1);
            Ok(())
        }
    }

    fn reboot(&mut self) -> Result<(), HalError> {
        self.reboot_count = self.reboot_count.wrapping_add(1);
        #[cfg(all(target_arch = "xtensa", not(feature = "qemu")))]
        unsafe {
            let fc = crate::rom::flashchip_ptr();
            if !fc.is_null() {
                crate::rom::rom_Wait_SPI_Idle(fc);
            }
            crate::rom::rom_software_reset();
        }
        #[cfg(any(not(target_arch = "xtensa"), feature = "qemu"))]
        {
            Ok(())
        }
    }
}

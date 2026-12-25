//! ESP8266EX Hardware Watchdog Timer (`0x6000_0900`) implementing [`gienah_hal::Watchdog`].

use gienah_hal::Watchdog;

use crate::{reg_read, reg_write, rom, PERIPH_BASE};

const WDT_CNTL: usize = PERIPH_BASE + 0x900;
#[cfg(not(feature = "qemu"))]
const WDT_FEED: usize = PERIPH_BASE + 0x914;
#[cfg(not(feature = "qemu"))]
const WDT_FEED_MAGIC: u32 = 0x73;

#[derive(Debug, Clone, Copy, Default)]
pub struct Esp8266Wdt;

impl Esp8266Wdt {
    pub const fn new() -> Self {
        Self
    }

    /// Re-arm the ROM watchdog only after all blocking startup work finishes.
    pub fn enable() {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            rom::rom_ets_wdt_enable();
            Self::feed_static();
        }
    }

    pub fn disable_boot_wdt() {
        unsafe {
            let ctl = reg_read(WDT_CNTL);
            reg_write(WDT_CNTL, ctl & !1);
            rom::rom_ets_wdt_disable();
        }
    }

    #[inline]
    pub fn feed_static() {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            reg_write(WDT_FEED, WDT_FEED_MAGIC);
        }
    }
}

impl Watchdog for Esp8266Wdt {
    #[inline]
    fn feed(&mut self) {
        Self::feed_static();
    }
}

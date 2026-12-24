//! ESP8266EX PLL Clock Control (`80 MHz` / `160 MHz`, or `50 MHz` QEMU `lx60-nommu` system clock).

use gienah_hal::ClockInfo;

#[cfg(not(feature = "qemu"))]
use crate::{reg_read, reg_write, rom, DPORT_BASE};

#[cfg(not(feature = "qemu"))]
const DPORT_CPU2X: usize = DPORT_BASE + 0x014;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuFreq {
    Mhz80,
    Mhz160,
}

impl CpuFreq {
    #[inline]
    pub const fn hz(self) -> u32 {
        #[cfg(feature = "qemu")]
        {
            // QEMU `lx60-nommu` runs `CCOUNT` at 50 MHz default board frequency
            let _ = self;
            50_000_000
        }
        #[cfg(not(feature = "qemu"))]
        match self {
            Self::Mhz80 => 80_000_000,
            Self::Mhz160 => 160_000_000,
        }
    }

    #[inline]
    pub const fn apb_hz(self) -> u32 {
        #[cfg(feature = "qemu")]
        {
            let _ = self;
            50_000_000
        }
        #[cfg(not(feature = "qemu"))]
        {
            80_000_000
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Esp8266Clock {
    freq: CpuFreq,
}

impl Esp8266Clock {
    pub fn init(freq: CpuFreq) -> Self {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            rom::rom_i2c_writeReg(103, 4, 1, 0x88);
            rom::rom_i2c_writeReg(103, 4, 2, 0x91);

            let cur = reg_read(DPORT_CPU2X);
            match freq {
                CpuFreq::Mhz80 => {
                    reg_write(DPORT_CPU2X, cur & !1);
                    rom::rom_ets_update_cpu_frequency(80);
                }
                CpuFreq::Mhz160 => {
                    reg_write(DPORT_CPU2X, cur | 1);
                    rom::rom_ets_update_cpu_frequency(160);
                }
            }
        }
        Self { freq }
    }
}

impl ClockInfo for Esp8266Clock {
    #[inline]
    fn cpu_hz(&self) -> u32 {
        self.freq.hz()
    }

    #[inline]
    fn bus_hz(&self) -> u32 {
        self.freq.apb_hz()
    }
}

#[inline]
pub fn delay_us(us: u32) {
    #[cfg(not(feature = "qemu"))]
    unsafe {
        rom::rom_ets_delay_us(us)
    }
    #[cfg(feature = "qemu")]
    {
        for _ in 0..(us.saturating_mul(10)) {
            core::hint::spin_loop();
        }
    }
}

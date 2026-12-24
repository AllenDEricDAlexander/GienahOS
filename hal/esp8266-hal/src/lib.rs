//! # `esp8266-hal` — ESP8266EX SoC Hardware Abstraction Layer & Bare-Metal Runtime
//!
//! Full onboard peripheral suite implementing [`gienah_hal`] traits:
//! - [`clock`]: 80 MHz / 160 MHz PLL setup & microsecond ROM delays
//! - [`wdt`]: Hardware & ROM Watchdog Timer control
//! - [`gpio`]: `GPIO0 .. GPIO16`, hardware open-drain I2C pins & [`Esp8266GpioBank`]
//! - [`pwm`]: Hardware Sigma-Delta PWM controller [`Esp8266Pwm`]
//! - [`adc`]: 10-bit SAR ADC [`Esp8266Adc`] (`TOUT` / `A0`)
//! - [`spi`]: Hardware Master HSPI [`Esp8266Hspi`] (`GPIO12/13/14`)
//! - [`uart`]: `UART0` (`115200 8N1` TX/RX)
//! - [`chip`]: OTP eFuse 24-bit Chip ID & IEEE MAC address
//! - [`rt`]: Bare-metal `_start` IRAM runtime, 960 KiB Flash XIP ICACHE setup & [`entry!`] macro

#![no_std]
#![cfg_attr(target_arch = "xtensa", feature(asm_experimental_arch))]

use core::ptr;

pub mod adc;
pub mod chip;
pub mod clock;
pub mod gpio;
pub mod pwm;
pub mod rt;
pub mod spi;
pub mod uart;
pub mod wdt;

pub use adc::Esp8266Adc;
pub use chip::ChipInfo;
pub use clock::{delay_us, CpuFreq, Esp8266Clock};
pub use gpio::{is_safe_user_gpio, Esp8266GpioBank, Esp8266OpenDrainPin, GpioPin};
pub use pwm::Esp8266Pwm;
pub use spi::Esp8266Hspi;
pub use uart::Uart0;
pub use wdt::Esp8266Wdt;

pub(crate) const PERIPH_BASE: usize = 0x6000_0000;
pub(crate) const DPORT_BASE: usize = 0x3FF0_0000;

pub(crate) mod rom {
    #[allow(dead_code)]
    extern "C" {
        pub fn rom_Cache_Read_Enable(map: u8, p: u8, v: u8);
        pub fn rom_i2c_writeReg(block: u8, host_id: u8, reg_add: u8, data: u8);
        pub fn rom_uart_div_modify(uart_no: u32, div_latch: u32);
        pub fn rom_ets_delay_us(us: u32);
        pub fn rom_ets_update_cpu_frequency(mhz: u32);
        pub fn rom_ets_wdt_disable();
    }
}

#[inline]
pub(crate) unsafe fn reg_read(addr: usize) -> u32 {
    ptr::read_volatile(addr as *const u32)
}

#[inline]
pub(crate) unsafe fn reg_write(addr: usize, val: u32) {
    ptr::write_volatile(addr as *mut u32, val);
}

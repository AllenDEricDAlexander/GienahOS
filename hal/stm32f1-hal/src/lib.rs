//! # `gienah-stm32f1-hal` — STM32F103 SoC HAL implementing [`gienah_hal`] Traits
//!
//! Full onboard peripheral suite for STM32F103:
//! - [`Stm32GpioPin`], [`Stm32OpenDrainPin`], [`Stm32GpioBank`] (PA..PC, up to PG on high-density boards)
//! - [`Stm32Tim2Pwm`] implements hardware 4-channel `TIM2` PWM (`PA0..PA3`, `0..=1000` permille duty)
//! - [`Stm32Adc1`] implements hardware 12-bit `ADC1` (`0..4095`, `0..3300 mV` across `PA0..PA7, PB0..PB1`)
//! - [`Stm32Uart1`] drives `USART1` (`PA9` TX / `PA10` RX)
//! - [`Stm32Iwdg`] & [`Stm32Clock`]

#![no_std]

use core::fmt;
use core::ptr;

use gienah_hal::{
    AdcController, ClockInfo, GpioController, HalError, InputPin, OpenDrainPin, OutputPin, PinMode,
    PwmController, SerialRead, SerialWrite, StatefulOutputPin, Watchdog,
};

#[cfg(target_arch = "arm")]
pub use stm32f1xx_hal;

pub mod rtc;
#[cfg(any(test, all(target_arch = "arm", not(feature = "qemu"))))]
pub mod ws2812;

#[cfg(all(
    feature = "high",
    any(test, all(target_arch = "arm", not(feature = "qemu")))
))]
mod adc3_light;
mod clock;
#[cfg(all(feature = "high", target_arch = "arm", not(feature = "qemu")))]
pub use adc3_light::Stm32Adc3Light;
#[cfg(any(test, all(target_arch = "arm", not(feature = "qemu"))))]
mod iwdg;
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod rx;
#[cfg(any(test, all(target_arch = "arm", not(feature = "qemu"))))]
mod rx_queue;
#[cfg(all(
    feature = "high",
    any(test, all(target_arch = "arm", not(feature = "qemu")))
))]
pub mod sram;
#[cfg(all(
    feature = "high",
    any(test, all(target_arch = "arm", not(feature = "qemu")))
))]
pub mod tft;
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use rx::BufferedUart1;
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
mod spi;
#[cfg(all(target_arch = "arm", not(feature = "qemu")))]
pub use spi::Stm32Spi2;

const RCC_APB2ENR: usize = 0x4002_1018;
const RCC_APB1ENR: usize = 0x4002_101C;
const GPIOA_BASE: usize = 0x4001_0800;
const ADC1_BASE: usize = 0x4001_2400;
#[cfg(not(feature = "qemu"))]
const USART1_BASE: usize = 0x4001_3800;
const TIM2_BASE: usize = 0x4000_0000;
const IWDG_KR: usize = 0x4000_3000;

#[inline]
unsafe fn reg_read(addr: usize) -> u32 {
    ptr::read_volatile(addr as *const u32)
}

#[inline]
unsafe fn reg_write(addr: usize, val: u32) {
    ptr::write_volatile(addr as *mut u32, val);
}

// ============================================================================
// ClockInfo (`Stm32Clock`)
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub struct Stm32Clock {
    pub sysclk_hz: u32,
    pub pclk1_hz: u32,
    pub pclk2_hz: u32,
}

impl ClockInfo for Stm32Clock {
    #[inline]
    fn cpu_hz(&self) -> u32 {
        self.sysclk_hz
    }

    #[inline]
    fn bus_hz(&self) -> u32 {
        self.pclk2_hz
    }
}

// ============================================================================
// GPIO, open-drain I2C pins and dynamic pin bank
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GpioPort {
    A,
    B,
    C,
    #[cfg(feature = "high")]
    D,
    #[cfg(feature = "high")]
    E,
    #[cfg(feature = "high")]
    F,
    #[cfg(feature = "high")]
    G,
}

impl GpioPort {
    #[inline]
    const fn base(self) -> usize {
        GPIOA_BASE + self as usize * 0x400
    }

    #[inline]
    const fn apb2_en_bit(self) -> u32 {
        1 << (2 + self as u8)
    }

    pub const fn pin(self, index: u8) -> u8 {
        assert!(index < 16);
        self as u8 * 16 + index
    }

    unsafe fn enable(self) -> bool {
        reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | self.apb2_en_bit());
        reg_read(RCC_APB2ENR) & self.apb2_en_bit() != 0
    }

    /// Check that the peripheral clock actually latched before touching
    /// optional ports. Unimplemented GPIO banks can cause a bus fault.
    #[cfg(all(target_arch = "arm", not(feature = "qemu")))]
    pub fn require_clock(self) -> Result<(), HalError> {
        if unsafe { self.enable() } {
            Ok(())
        } else {
            Err(HalError::Unsupported)
        }
    }
}

unsafe fn config_crl_crh(port: GpioPort, pin: u8, cnf_mode_4bit: u32) {
    port.enable();
    let cr_addr = if pin < 8 {
        port.base()
    } else {
        port.base() + 0x04
    };
    let shift = ((pin % 8) as u32) * 4;
    let cur = reg_read(cr_addr) & !(0xF << shift);
    reg_write(cr_addr, cur | ((cnf_mode_4bit & 0xF) << shift));
}

#[derive(Debug, Clone, Copy)]
pub struct Stm32GpioPin {
    port: GpioPort,
    pin: u8,
}

impl Stm32GpioPin {
    fn paired_mask(&self, high: bool, other: &Self, other_high: bool) -> Result<u32, HalError> {
        if self.port != other.port || self.pin == other.pin {
            return Err(HalError::InvalidChannel);
        }
        let bit = |pin: u8, level: bool| 1u32 << (pin + if level { 0 } else { 16 });
        Ok(bit(self.pin, high) | bit(other.pin, other_high))
    }

    /// Update two outputs on one GPIO bank with a single BSRR write.
    /// Other pins on the bank are unaffected, even if an ISR uses them.
    pub fn set_pair(
        &mut self,
        high: bool,
        other: &mut Self,
        other_high: bool,
    ) -> Result<(), HalError> {
        let mask = self.paired_mask(high, other, other_high)?;
        unsafe { reg_write(self.port.base() + 0x10, mask) };
        Ok(())
    }

    pub fn into_push_pull_output(port: GpioPort, pin: u8, initial_high: bool) -> Self {
        assert!(pin < 16);
        let mut p = Self { port, pin };
        unsafe {
            port.enable();
            p.set_level(initial_high);
            config_crl_crh(port, pin, 0b0010); // Output 2 MHz push-pull
        }
        p
    }

    pub fn into_input(port: GpioPort, pin: u8, pull_up: bool) -> Self {
        Self::input(port, pin, pull_up.then_some(true))
    }

    pub fn into_pull_down_input(port: GpioPort, pin: u8) -> Self {
        Self::input(port, pin, Some(false))
    }

    fn input(port: GpioPort, pin: u8, pull: Option<bool>) -> Self {
        assert!(pin < 16);
        let mut input = Self { port, pin };
        unsafe {
            port.enable();
            if let Some(high) = pull {
                // With CNF=10 and MODE=00, ODR selects pull-up or pull-down.
                input.set_level(high);
            }
            config_crl_crh(port, pin, if pull.is_some() { 0b1000 } else { 0b0100 });
        }
        input
    }
}

impl OutputPin for Stm32GpioPin {
    #[inline]
    fn set_high(&mut self) {
        unsafe {
            reg_write(self.port.base() + 0x10, 1u32 << self.pin);
        }
    }

    #[inline]
    fn set_low(&mut self) {
        unsafe {
            reg_write(self.port.base() + 0x10, 1u32 << (self.pin + 16));
        }
    }
}

impl StatefulOutputPin for Stm32GpioPin {
    #[inline]
    fn is_set_high(&self) -> bool {
        unsafe { (reg_read(self.port.base() + 0x0C) & (1u32 << self.pin)) != 0 }
    }
}

impl InputPin for Stm32GpioPin {
    #[inline]
    fn is_high(&self) -> bool {
        unsafe { (reg_read(self.port.base() + 0x08) & (1u32 << self.pin)) != 0 }
    }
}

/// Native STM32 Hardware Open-Drain GPIO pin (`CNF = 0b01, MODE = 0b10`) for `SoftI2c`.
#[derive(Debug, Clone, Copy)]
pub struct Stm32OpenDrainPin {
    port: GpioPort,
    pin: u8,
}

impl Stm32OpenDrainPin {
    pub fn new(port: GpioPort, pin: u8) -> Self {
        assert!(pin < 16);
        unsafe {
            port.enable();
            // Release line high before switching to open-drain output
            reg_write(port.base() + 0x10, 1u32 << pin);
            config_crl_crh(port, pin, 0b0110); // General-purpose open-drain 2 MHz
        }
        Self { port, pin }
    }
}

impl OpenDrainPin for Stm32OpenDrainPin {
    #[inline]
    fn drive_low(&mut self) {
        unsafe {
            reg_write(self.port.base() + 0x10, 1u32 << (self.pin + 16));
        }
    }

    #[inline]
    fn release_high(&mut self) {
        unsafe {
            reg_write(self.port.base() + 0x10, 1u32 << self.pin);
        }
    }

    #[inline]
    fn is_line_high(&self) -> bool {
        unsafe { (reg_read(self.port.base() + 0x08) & (1u32 << self.pin)) != 0 }
    }
}

/// Each port occupies 16 consecutive virtual pins. The board can restrict the
/// exposed pins further, e.g. exclude the complete FSMC bus without allocating
/// an OS resource-table entry per wire.
#[derive(Debug)]
pub struct Stm32GpioBank {
    available: fn(u8) -> bool,
    #[cfg(feature = "qemu")]
    levels: [bool; 112],
}

impl Default for Stm32GpioBank {
    fn default() -> Self {
        Self::new()
    }
}

impl Stm32GpioBank {
    pub const fn new() -> Self {
        Self::with_filter(|pin| pin < 48)
    }

    pub const fn with_filter(available: fn(u8) -> bool) -> Self {
        Self {
            available,
            #[cfg(feature = "qemu")]
            levels: [false; 112],
        }
    }

    #[inline]
    fn decode(&self, vpin: u8) -> Option<(GpioPort, u8)> {
        // Protect SWDIO (PA13) & SWCLK (PA14)
        if vpin == 13 || vpin == 14 || !(self.available)(vpin) {
            return None;
        }
        let port = match vpin / 16 {
            0 => GpioPort::A,
            1 => GpioPort::B,
            2 => GpioPort::C,
            #[cfg(feature = "high")]
            3 => GpioPort::D,
            #[cfg(feature = "high")]
            4 => GpioPort::E,
            #[cfg(feature = "high")]
            5 => GpioPort::F,
            #[cfg(feature = "high")]
            6 => GpioPort::G,
            _ => return None,
        };
        Some((port, vpin % 16))
    }

    fn pin_for_io(&self, pin: u8) -> Result<(GpioPort, u8), HalError> {
        let decoded = self.decode(pin).ok_or(HalError::InvalidChannel)?;
        #[cfg(all(target_arch = "arm", not(feature = "qemu")))]
        decoded.0.require_clock()?;
        Ok(decoded)
    }
}

impl GpioController for Stm32GpioBank {
    #[inline]
    fn is_pin_valid(&self, pin: u8) -> bool {
        self.decode(pin).is_some()
    }

    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError> {
        let (port, p) = self.pin_for_io(pin)?;
        #[cfg(feature = "qemu")]
        {
            self.levels[port.pin(p) as usize] =
                matches!(mode, PinMode::InputPullUp | PinMode::OutputOpenDrain);
        }
        #[cfg(not(feature = "qemu"))]
        match mode {
            PinMode::InputFloating => {
                let _ = Stm32GpioPin::into_input(port, p, false);
            }
            PinMode::InputPullUp => {
                let _ = Stm32GpioPin::into_input(port, p, true);
            }
            PinMode::OutputPushPull => {
                let _ = Stm32GpioPin::into_push_pull_output(port, p, false);
            }
            PinMode::OutputOpenDrain => {
                let _ = Stm32OpenDrainPin::new(port, p);
            }
        }
        Ok(())
    }

    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        let (port, p) = self.pin_for_io(pin)?;
        #[cfg(feature = "qemu")]
        {
            self.levels[port.pin(p) as usize] = high;
            Ok(())
        }
        #[cfg(not(feature = "qemu"))]
        {
            let mut gp = Stm32GpioPin { port, pin: p };
            gp.set_level(high);
            Ok(())
        }
    }

    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        let (port, p) = self.pin_for_io(pin)?;
        #[cfg(feature = "qemu")]
        {
            Ok(self.levels[port.pin(p) as usize])
        }
        #[cfg(not(feature = "qemu"))]
        {
            let gp = Stm32GpioPin { port, pin: p };
            Ok(gp.is_high())
        }
    }

    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        let (port, p) = self.pin_for_io(pin)?;
        #[cfg(feature = "qemu")]
        {
            self.levels[port.pin(p) as usize] ^= true;
            Ok(self.levels[port.pin(p) as usize])
        }
        #[cfg(not(feature = "qemu"))]
        {
            let mut gp = Stm32GpioPin { port, pin: p };
            Ok(gp.toggle())
        }
    }
}

// ============================================================================
// Hardware 4-Channel `TIM2` PWM (`0x4000_0000`, `PA0..PA3` = Channels `0..3`)
// ============================================================================

const TIM2_CR1: usize = TIM2_BASE;
const TIM2_EGR: usize = TIM2_BASE + 0x14;
const TIM2_CCMR1: usize = TIM2_BASE + 0x18;
const TIM2_CCMR2: usize = TIM2_BASE + 0x1C;
const TIM2_CCER: usize = TIM2_BASE + 0x20;
const TIM2_PSC: usize = TIM2_BASE + 0x28;
const TIM2_ARR: usize = TIM2_BASE + 0x2C;
const TIM2_CCR1: usize = TIM2_BASE + 0x34;

pub struct Stm32Tim2Pwm {
    tim_clk_hz: u32,
    active: [Option<(u32, u16)>; 4],
}

impl Stm32Tim2Pwm {
    // An update event resets the shared counter. Only the first channel or
    // the sole active channel changing frequency may restart the time base.
    fn restart_required(&self, channel: u8, hz: u32) -> Result<bool, HalError> {
        let mut restart = true;
        for (i, active) in self.active.iter().enumerate() {
            if let Some((current, _)) = active {
                if *current == hz {
                    restart = false;
                } else if i != channel as usize {
                    return Err(HalError::Busy);
                }
            }
        }
        Ok(restart)
    }

    // TIM2 is 16-bit on F103. Keep at least 1000 timer counts per period
    // and leave room for CCR=ARR+1 at 100% duty. Do not report a frequency
    // that was silently clamped or rounded to a different one.
    fn period(&self, hz: u32) -> Result<(u32, u32), HalError> {
        if hz == 0 || self.tim_clk_hz % hz != 0 {
            return Err(HalError::Unsupported);
        }
        let cycles = self.tim_clk_hz / hz;
        let first = cycles.div_ceil(65535).max(1);
        let last = (cycles / 1000).min(65536);
        let divider = (first..=last)
            .find(|&d| cycles % d == 0)
            .ok_or(HalError::Unsupported)?;
        Ok((divider, cycles / divider))
    }

    pub const fn new(tim_clk_hz: u32) -> Self {
        Self {
            tim_clk_hz,
            active: [None; 4],
        }
    }
}

impl PwmController for Stm32Tim2Pwm {
    #[inline]
    fn max_channel(&self) -> u8 {
        3
    }

    fn set_pwm(&mut self, channel: u8, freq_hz: u32, duty_permille: u16) -> Result<(), HalError> {
        if channel > 3 || freq_hz == 0 {
            return Err(HalError::InvalidChannel);
        }
        let duty = duty_permille.min(1_000);
        let restart = self.restart_required(channel, freq_hz)?;
        let (divider, counts) = self.period(freq_hz)?;
        if !cfg!(feature = "qemu") {
            unsafe {
                const ARPE: u32 = 1 << 7;
                const CEN: u32 = 1;
                if restart {
                    reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | 1);
                    let _ = reg_read(RCC_APB1ENR);
                    reg_write(TIM2_CR1, ARPE); // pause while changing PSC/ARR
                    reg_write(TIM2_PSC, divider - 1);
                    reg_write(TIM2_ARR, counts - 1);
                }
                let ccr = TIM2_CCR1 + (channel as usize) * 4;
                let compare = (counts * u32::from(duty) + 500) / 1000;
                let new_channel = self.active[channel as usize].is_none();
                if new_channel {
                    // Load the active CCR before enabling preload. A channel
                    // joining a running timer must not emit its old duty.
                    let mode = if channel < 2 { TIM2_CCMR1 } else { TIM2_CCMR2 };
                    let shift = (channel % 2) * 8;
                    let other = reg_read(mode) & !(0xff << shift);
                    reg_write(mode, other | (0x60 << shift)); // PWM mode 1
                    reg_write(ccr, compare);
                    reg_write(mode, other | (0x68 << shift)); // OCxPE
                } else {
                    reg_write(ccr, compare);
                }
                if restart {
                    // Transfer all three preloads now, even when CEN was set.
                    // Otherwise 1 Hz -> 1 kHz can wait a full second.
                    reg_write(TIM2_EGR, 1);
                }
                if new_channel {
                    reg_write(TIM2_CCER, reg_read(TIM2_CCER) | (1 << (channel * 4)));
                    config_crl_crh(GpioPort::A, channel, 0b1010);
                }
                if restart {
                    reg_write(TIM2_CR1, ARPE | CEN);
                }
            }
        }
        self.active[channel as usize] = Some((freq_hz, duty));
        Ok(())
    }

    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError> {
        if channel > 3 {
            return Err(HalError::InvalidChannel);
        }
        if self.active[channel as usize].take().is_none() {
            return Ok(());
        }
        if !cfg!(feature = "qemu") {
            unsafe {
                reg_write(TIM2_CCER, reg_read(TIM2_CCER) & !(1 << (channel * 4)));
                if self.active.iter().all(Option::is_none) {
                    reg_write(TIM2_CR1, reg_read(TIM2_CR1) & !1);
                }
            }
            let _ = Stm32GpioPin::into_push_pull_output(GpioPort::A, channel, false);
        }
        Ok(())
    }

    fn get_pwm(&self, channel: u8) -> Result<Option<(u32, u16)>, HalError> {
        if channel > 3 {
            return Err(HalError::InvalidChannel);
        }
        Ok(self.active[channel as usize])
    }
}

// ============================================================================
// Hardware 12-bit `ADC1` (`0x4001_2400`, Channels `0..9` = `PA0..PA7, PB0..PB1`)
// ============================================================================

const ADC1_SR: usize = ADC1_BASE;
const ADC1_CR2: usize = ADC1_BASE + 0x08;
const ADC1_SMPR2: usize = ADC1_BASE + 0x10;
const ADC1_SQR3: usize = ADC1_BASE + 0x34;
const ADC1_DR: usize = ADC1_BASE + 0x4C;

#[derive(Default)]
pub struct Stm32Adc1 {
    initialized: bool,
}

impl Stm32Adc1 {
    pub const fn new() -> Self {
        Self { initialized: false }
    }

    fn millivolts(raw: u16) -> u16 {
        ((u32::from(raw) * 3_300) / 4095) as u16
    }

    unsafe fn ensure_init(&mut self) -> Result<(), HalError> {
        if self.initialized {
            return Ok(());
        }
        // Enable ADC1 clock on APB2 (bit 9) and wake ADC from power-down (ADON bit 0)
        reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | (1 << 9));
        let _ = reg_read(RCC_APB2ENR);
        reg_write(ADC1_CR2, 1);
        for _ in 0..200 {
            core::hint::spin_loop();
        }
        // Reset the calibration register, then start calibration. The ADC
        // clears RSTCAL and CAL on completion. Bound both waits.
        for bit in [1 << 3, 1 << 2] {
            reg_write(ADC1_CR2, 1 | bit);
            if !(0..10_000).any(|_| reg_read(ADC1_CR2) & bit == 0) {
                reg_write(ADC1_CR2, 0);
                return Err(HalError::Timeout);
            }
        }
        reg_write(ADC1_SMPR2, 0x3FFF_FFFF); // 239.5 cycles sample time on ch 0..9
        self.initialized = true;
        Ok(())
    }
}

impl AdcController for Stm32Adc1 {
    #[inline]
    fn resolution_bits(&self) -> u8 {
        12
    }

    fn gpio_pin(&self, channel: u8) -> Option<u8> {
        match channel {
            0..=7 => Some(channel),
            8..=9 => Some(channel + 8),
            _ => None,
        }
    }

    fn read_raw(&mut self, channel: u8) -> Result<u16, HalError> {
        if channel > 9 {
            return Err(HalError::InvalidChannel);
        }
        if cfg!(feature = "qemu") {
            return Ok(2048);
        }
        unsafe {
            self.ensure_init()?;
            if channel < 8 {
                config_crl_crh(GpioPort::A, channel, 0b0000); // Analog input mode
            } else {
                config_crl_crh(GpioPort::B, channel - 8, 0b0000);
            }
            reg_write(ADC1_SQR3, channel as u32);
            // Second write to ADON triggers single conversion on STM32F1
            reg_write(ADC1_CR2, 1);
            let mut guard = 10_000u32;
            while (reg_read(ADC1_SR) & (1 << 1)) == 0 {
                if guard == 0 {
                    return Err(HalError::Timeout);
                }
                guard -= 1;
            }
            Ok((reg_read(ADC1_DR) & 0x0FFF) as u16)
        }
    }

    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError> {
        self.read_sample(channel).map(|(_, millivolts)| millivolts)
    }

    fn read_sample(&mut self, channel: u8) -> Result<(u16, u16), HalError> {
        let raw = self.read_raw(channel)?;
        Ok((raw, Self::millivolts(raw)))
    }
}

#[cfg(test)]
mod adc_tests {
    use super::*;

    #[test]
    fn adc_millivolts_preserve_nominal_3v3_scale() {
        assert_eq!(Stm32Adc1::millivolts(0), 0);
        assert_eq!(Stm32Adc1::millivolts(2048), 1650);
        assert_eq!(Stm32Adc1::millivolts(4095), 3300);
    }

    #[cfg(feature = "qemu")]
    #[test]
    fn adc_sample_contains_matching_raw_and_millivolts() {
        let mut adc = Stm32Adc1::new();
        assert_eq!(adc.read_sample(1), Ok((2048, 1650)));
        assert_eq!(adc.read_sample(10), Err(HalError::InvalidChannel));
        assert_eq!(adc.read_millivolts(1), Ok(1650));
    }
}

// ============================================================================
// USART1 (`0x4001_3800` on real STM32F103; `0x4000_C000` PL011 UART0 under `feature = "qemu"`)
// ============================================================================

#[cfg(not(feature = "qemu"))]
const USART_SR: usize = USART1_BASE;
#[cfg(not(feature = "qemu"))]
const USART_DR: usize = USART1_BASE + 0x04;
#[cfg(not(feature = "qemu"))]
const USART_BRR: usize = USART1_BASE + 0x08;
#[cfg(not(feature = "qemu"))]
const USART_CR1: usize = USART1_BASE + 0x0C;

#[cfg(not(feature = "qemu"))]
const SR_RXNE: u32 = 1 << 5;
#[cfg(not(feature = "qemu"))]
const SR_TC: u32 = 1 << 6;
#[cfg(not(feature = "qemu"))]
const SR_TXE: u32 = 1 << 7;
#[cfg(not(feature = "qemu"))]
const CR1_RE: u32 = 1 << 2;
#[cfg(not(feature = "qemu"))]
const CR1_TE: u32 = 1 << 3;
#[cfg(not(feature = "qemu"))]
const CR1_UE: u32 = 1 << 13;

#[cfg(feature = "qemu")]
const PL011_BASE: usize = 0x4000_C000;
#[cfg(feature = "qemu")]
const PL011_DR: usize = PL011_BASE;
#[cfg(feature = "qemu")]
const PL011_FR: usize = PL011_BASE + 0x18;
#[cfg(feature = "qemu")]
const PL011_CR: usize = PL011_BASE + 0x30;

#[derive(Debug, Clone, Copy, Default)]
pub struct Stm32Uart1;

impl Stm32Uart1 {
    pub fn init(pclk2_hz: u32, baud: u32) -> Self {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            reg_write(
                RCC_APB2ENR,
                reg_read(RCC_APB2ENR) | (1 << 0) | (1 << 2) | (1 << 14),
            );
            let _ = reg_read(RCC_APB2ENR);
            let crh = reg_read(GPIOA_BASE + 0x04) & !((0xF << 4) | (0xF << 8));
            reg_write(GPIOA_BASE + 0x10, 1 << 10);
            reg_write(GPIOA_BASE + 0x04, crh | (0b1011 << 4) | (0b1000 << 8));

            let brr = (pclk2_hz + (baud / 2)) / baud.max(300);
            reg_write(USART_CR1, 0);
            reg_write(USART_BRR, brr);
            reg_write(USART_CR1, CR1_UE | CR1_TE | CR1_RE);
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let _ = (pclk2_hz, baud);
            // Enable PL011 UARTEN (bit 0) | TXE (bit 8) | RXE (bit 9)
            reg_write(PL011_CR, (1 << 0) | (1 << 8) | (1 << 9));
        }
        Self
    }
}

impl SerialWrite for Stm32Uart1 {
    #[inline]
    fn write_byte(&mut self, byte: u8) {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            while (reg_read(USART_SR) & SR_TXE) == 0 {
                core::hint::spin_loop();
            }
            reg_write(USART_DR, byte as u32);
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let mut guard = 20_000u32;
            while (reg_read(PL011_FR) & (1 << 5)) != 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }
            reg_write(PL011_DR, byte as u32);
        }
    }

    #[inline]
    fn flush(&mut self) {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            while (reg_read(USART_SR) & SR_TC) == 0 {
                core::hint::spin_loop();
            }
        }

        #[cfg(feature = "qemu")]
        unsafe {
            let mut guard = 20_000u32;
            while (reg_read(PL011_FR) & (1 << 3)) != 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }
        }
    }
}

impl SerialRead for Stm32Uart1 {
    #[inline]
    fn try_read_byte(&mut self) -> Option<u8> {
        #[cfg(not(feature = "qemu"))]
        unsafe {
            if (reg_read(USART_SR) & SR_RXNE) == 0 {
                None
            } else {
                Some((reg_read(USART_DR) & 0xFF) as u8)
            }
        }

        #[cfg(feature = "qemu")]
        unsafe {
            if (reg_read(PL011_FR) & (1 << 4)) != 0 {
                None
            } else {
                Some((reg_read(PL011_DR) & 0xFF) as u8)
            }
        }
    }
}

impl fmt::Write for Stm32Uart1 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_str_crlf(s);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Stm32Iwdg;

impl Watchdog for Stm32Iwdg {
    #[inline]
    fn feed(&mut self) {
        unsafe {
            reg_write(IWDG_KR, 0xAAAA);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_outputs_only_change_their_two_pins() {
        use GpioPort::{A, B};
        let led = Stm32GpioPin { port: B, pin: 5 };
        let buzzer = Stm32GpioPin { port: B, pin: 8 };
        assert_eq!(led.paired_mask(false, &buzzer, true), Ok(1 << 21 | 1 << 8));
        assert_eq!(led.paired_mask(true, &buzzer, false), Ok(1 << 5 | 1 << 24));
        assert_eq!(
            led.paired_mask(false, &buzzer, false),
            Ok(1 << 21 | 1 << 24)
        );
        assert_eq!(led.paired_mask(true, &buzzer, true), Ok(1 << 5 | 1 << 8));
        assert_eq!(
            led.paired_mask(true, &led, false),
            Err(HalError::InvalidChannel)
        );
        let remote = Stm32GpioPin { port: A, pin: 8 };
        assert_eq!(
            led.paired_mask(false, &remote, true),
            Err(HalError::InvalidChannel)
        );
    }

    #[test]
    fn pwm_reloads_changed_period_without_resetting_siblings() {
        let mut timer = Stm32Tim2Pwm::new(72_000_000);
        assert_eq!(timer.restart_required(2, 1), Ok(true));
        timer.active[2] = Some((1, 500));
        assert_eq!(timer.restart_required(2, 1000), Ok(true));
        assert_eq!(timer.restart_required(2, 1), Ok(false));
        assert_eq!(timer.restart_required(3, 1), Ok(false));
        assert_eq!(timer.restart_required(3, 1000), Err(HalError::Busy));
        timer.active[3] = Some((1, 250));
        assert_eq!(timer.restart_required(2, 1000), Err(HalError::Busy));
        assert_eq!(timer.restart_required(2, 1), Ok(false));
    }

    #[test]
    fn timer_dividers_respect_both_board_clock_plans() {
        for (clock, tim_hz) in [
            (Stm32Clock::PLL72, 72_000_000),
            (Stm32Clock::HSI, 8_000_000),
        ] {
            assert_eq!(clock.tim2_hz(), tim_hz);
            let timer = Stm32Tim2Pwm::new(clock.tim2_hz());
            for freq in [1, 50, 1000, tim_hz / 1000] {
                let (div, counts) = timer.period(freq).unwrap();
                assert!((1..=65536).contains(&div));
                assert!((1000..=65535).contains(&counts));
                assert_eq!(div * counts * freq, tim_hz);
            }
            for freq in [0, 997, tim_hz / 1000 + 1, u32::MAX] {
                assert_eq!(timer.period(freq), Err(HalError::Unsupported));
            }
        }
    }

    #[cfg(feature = "high")]
    #[test]
    fn gpio_high_density_ports_require_a_board_opt_in() {
        let bluepill = Stm32GpioBank::new();
        let extended = Stm32GpioBank::with_filter(|pin| pin != 48);
        for pin in [13, 14, 48, 112, 255] {
            assert!(!extended.is_pin_valid(pin));
        }
        for (port, pin, base, bit) in [
            (GpioPort::D, 55, 0x4001_1400, 5),
            (GpioPort::E, 71, 0x4001_1800, 6),
            (GpioPort::F, 87, 0x4001_1c00, 7),
            (GpioPort::G, 103, 0x4001_2000, 8),
        ] {
            assert_eq!(port.base(), base);
            assert_eq!(port.apb2_en_bit(), 1 << bit);
            assert_eq!(port.pin(7), pin);
            assert!(!bluepill.is_pin_valid(pin));
            assert_eq!(extended.decode(pin), Some((port, 7)));
        }
        assert_eq!(GpioPort::B.pin(5), 21);
        assert_eq!(GpioPort::E.pin(4), 68);
        assert_eq!(GpioPort::E.pin(5), 69);
    }
}

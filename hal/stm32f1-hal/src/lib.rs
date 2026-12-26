//! # `gienah-stm32f1-hal` — STM32F103 SoC HAL implementing [`gienah_hal`] Traits
//!
//! Full onboard peripheral suite for STM32F103:
//! - [`Stm32GpioPin`], [`Stm32OpenDrainPin`], [`Stm32GpioBank`] (`PA0..15`, `PB0..15`, `PC0..15`)
//! - [`Stm32Tim2Pwm`]: Hardware 4-channel `TIM2` PWM (`PA0..PA3`, `0..=1000` permille duty)
//! - [`Stm32Adc1`]: Hardware 12-bit `ADC1` (`0..4095`, `0..3300 mV` across `PA0..PA7, PB0..PB1`)
//! - [`Stm32Uart1`]: `USART1` (`PA9` TX / `PA10` RX)
//! - [`Stm32Iwdg`] & [`Stm32Clock`]

#![no_std]

use core::fmt;
use core::ptr;

use gienah_hal::{
    AdcController, ClockInfo, GpioController, HalError, InputPin, OpenDrainPin, OutputPin, PinMode,
    PwmController, SerialRead, SerialWrite, StatefulOutputPin, Watchdog,
};

pub use stm32f1xx_hal;

const RCC_APB2ENR: usize = 0x4002_1018;
const RCC_APB1ENR: usize = 0x4002_101C;
const GPIOA_BASE: usize = 0x4001_0800;
const GPIOB_BASE: usize = 0x4001_0C00;
const GPIOC_BASE: usize = 0x4001_1000;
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
// GPIO (`PortA`, `PortB`, `PortC`), Open-Drain I2C Pin & Dynamic `Stm32GpioBank`
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpioPort {
    A,
    B,
    C,
}

impl GpioPort {
    #[inline]
    const fn base(self) -> usize {
        match self {
            Self::A => GPIOA_BASE,
            Self::B => GPIOB_BASE,
            Self::C => GPIOC_BASE,
        }
    }

    #[inline]
    const fn apb2_en_bit(self) -> u32 {
        match self {
            Self::A => 1 << 2,
            Self::B => 1 << 3,
            Self::C => 1 << 4,
        }
    }
}

unsafe fn config_crl_crh(port: GpioPort, pin: u8, cnf_mode_4bit: u32) {
    reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | port.apb2_en_bit());
    let cr_addr = if pin < 8 {
        port.base() + 0x00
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
    pub fn into_push_pull_output(port: GpioPort, pin: u8, initial_high: bool) -> Self {
        assert!(pin < 16);
        let mut p = Self { port, pin };
        unsafe {
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | port.apb2_en_bit());
            p.set_level(initial_high);
            config_crl_crh(port, pin, 0b0010); // Output 2 MHz push-pull
        }
        p
    }

    pub fn into_input(port: GpioPort, pin: u8, pull_up: bool) -> Self {
        assert!(pin < 16);
        unsafe {
            if pull_up {
                reg_write(port.base() + 0x10, 1u32 << pin);
                config_crl_crh(port, pin, 0b1000);
            } else {
                config_crl_crh(port, pin, 0b0100);
            }
        }
        Self { port, pin }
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
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | port.apb2_en_bit());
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

/// Dynamic GPIO Bank mapping virtual pin `0..15 => PA0..15`, `16..31 => PB0..15`, `32..47 => PC0..15`
/// (guarding `PA13`/`PA14` SWD debug pins).
#[derive(Debug, Default)]
pub struct Stm32GpioBank;

impl Stm32GpioBank {
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    const fn decode(vpin: u8) -> Option<(GpioPort, u8)> {
        // Protect SWDIO (PA13) & SWCLK (PA14)
        if vpin == 13 || vpin == 14 || vpin >= 48 {
            return None;
        }
        let port = match vpin / 16 {
            0 => GpioPort::A,
            1 => GpioPort::B,
            _ => GpioPort::C,
        };
        Some((port, vpin % 16))
    }
}

impl GpioController for Stm32GpioBank {
    #[inline]
    fn is_pin_valid(&self, pin: u8) -> bool {
        Self::decode(pin).is_some()
    }

    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError> {
        let (port, p) = Self::decode(pin).ok_or(HalError::InvalidChannel)?;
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
        let (port, p) = Self::decode(pin).ok_or(HalError::InvalidChannel)?;
        let mut gp = Stm32GpioPin { port, pin: p };
        gp.set_level(high);
        Ok(())
    }

    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        let (port, p) = Self::decode(pin).ok_or(HalError::InvalidChannel)?;
        let gp = Stm32GpioPin { port, pin: p };
        Ok(gp.is_high())
    }

    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        let (port, p) = Self::decode(pin).ok_or(HalError::InvalidChannel)?;
        let mut gp = Stm32GpioPin { port, pin: p };
        Ok(gp.toggle())
    }
}

// ============================================================================
// Hardware 4-Channel `TIM2` PWM (`0x4000_0000`, `PA0..PA3` = Channels `0..3`)
// ============================================================================

const TIM2_CR1: usize = TIM2_BASE + 0x00;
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
        // TIM2's prescaler and auto-reload are common to all four channels.
        // Other active channels must retain their configured frequency.
        if self.active.iter().enumerate().any(|(i, active)| {
            i != channel as usize && active.is_some_and(|(freq, _)| freq != freq_hz)
        }) {
            return Err(HalError::Busy);
        }
        unsafe {
            // Enable TIM2 on APB1 (bit 0) and PA0..PA3 AF push-pull (CNF=0b10, MODE=0b10 => 0b1010)
            reg_write(RCC_APB1ENR, reg_read(RCC_APB1ENR) | 1);
            config_crl_crh(GpioPort::A, channel, 0b1010);

            // Fix ARR = 999 (1000 steps => CCR matches `duty_permille` 1:1!)
            let psc = (self.tim_clk_hz / (freq_hz.saturating_mul(1_000)))
                .saturating_sub(1)
                .min(0xFFFF);
            reg_write(TIM2_PSC, psc);
            reg_write(TIM2_ARR, 999);

            // Configure PWM Mode 1 (OCxM = 0b110) + OCxPE preload (bit 3) => 0x68 per channel byte
            let (ccmr_addr, shift) = if channel < 2 {
                (TIM2_CCMR1, (channel as u32) * 8)
            } else {
                (TIM2_CCMR2, ((channel - 2) as u32) * 8)
            };
            let ccmr = reg_read(ccmr_addr) & !(0xFF << shift);
            reg_write(ccmr_addr, ccmr | (0x68 << shift));

            // Write duty into CCR1..CCR4 and enable CCxE bit in CCER
            reg_write(TIM2_CCR1 + (channel as usize) * 4, duty as u32);
            reg_write(TIM2_CCER, reg_read(TIM2_CCER) | (1 << (channel * 4)));

            if (reg_read(TIM2_CR1) & 1) == 0 {
                reg_write(TIM2_EGR, 1); // UG
                reg_write(TIM2_CR1, (1 << 7) | 1); // ARPE | CEN
            }
        }
        self.active[channel as usize] = Some((freq_hz, duty));
        Ok(())
    }

    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError> {
        if channel > 3 {
            return Err(HalError::InvalidChannel);
        }
        unsafe {
            reg_write(TIM2_CCER, reg_read(TIM2_CCER) & !(1 << (channel * 4)));
        }
        let _ = Stm32GpioPin::into_push_pull_output(GpioPort::A, channel, false);
        self.active[channel as usize] = None;
        if self.active.iter().all(Option::is_none) {
            unsafe {
                reg_write(TIM2_CR1, reg_read(TIM2_CR1) & !1);
            }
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
const USART_SR: usize = USART1_BASE + 0x00;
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
const PL011_DR: usize = PL011_BASE + 0x00;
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

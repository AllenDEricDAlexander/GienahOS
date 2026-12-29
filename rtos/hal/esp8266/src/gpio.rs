//! ESP8266EX Digital GPIO (`GPIO0 .. GPIO16`), Hardware Open-Drain Pin (for I2C),
//! and Dynamic [`GpioController`] Bank (with SPI Flash pin `6..=11` protection).

use gienah_hal::{
    GpioController, HalError, InputPin, OpenDrainPin, OutputPin, PinMode, StatefulOutputPin,
};

use crate::{reg_read, reg_write, PERIPH_BASE};

pub(crate) const GPIO_OUT: usize = PERIPH_BASE + 0x300;
pub(crate) const GPIO_OUT_W1TS: usize = PERIPH_BASE + 0x304;
pub(crate) const GPIO_OUT_W1TC: usize = PERIPH_BASE + 0x308;
#[cfg(feature = "qemu")]
pub(crate) const GPIO_ENABLE: usize = PERIPH_BASE + 0x30C;
pub(crate) const GPIO_ENABLE_W1TS: usize = PERIPH_BASE + 0x310;
pub(crate) const GPIO_ENABLE_W1TC: usize = PERIPH_BASE + 0x314;
pub(crate) const GPIO_IN: usize = PERIPH_BASE + 0x318;
pub(crate) const GPIO_PIN_BASE: usize = PERIPH_BASE + 0x328;

// RTC GPIO16 registers
const RTC_GPIO_OUT: usize = PERIPH_BASE + 0x768;
const RTC_GPIO_ENABLE: usize = PERIPH_BASE + 0x774;
const RTC_GPIO_IN_DATA: usize = PERIPH_BASE + 0x78C;
const RTC_GPIO_CONF: usize = PERIPH_BASE + 0x790;
const PAD_XPD_DCDC_CONF: usize = PERIPH_BASE + 0x7A0;

pub(crate) const IOMUX_PIN_ADDR: [usize; 16] = [
    PERIPH_BASE + 0x834, // GPIO0
    PERIPH_BASE + 0x818, // GPIO1 (U0TXD)
    PERIPH_BASE + 0x838, // GPIO2
    PERIPH_BASE + 0x814, // GPIO3 (U0RXD)
    PERIPH_BASE + 0x83C, // GPIO4 (SDA default on NodeMCU D2)
    PERIPH_BASE + 0x840, // GPIO5 (SCL default on NodeMCU D1)
    PERIPH_BASE + 0x81C, // GPIO6 (SPI Flash - protected!)
    PERIPH_BASE + 0x820, // GPIO7 (SPI Flash - protected!)
    PERIPH_BASE + 0x824, // GPIO8 (SPI Flash - protected!)
    PERIPH_BASE + 0x828, // GPIO9 (SPI Flash - protected!)
    PERIPH_BASE + 0x82C, // GPIO10 (SPI Flash - protected!)
    PERIPH_BASE + 0x830, // GPIO11 (SPI Flash - protected!)
    PERIPH_BASE + 0x804, // GPIO12 (HSPI MISO)
    PERIPH_BASE + 0x808, // GPIO13 (HSPI MOSI)
    PERIPH_BASE + 0x80C, // GPIO14 (HSPI SCK)
    PERIPH_BASE + 0x810, // GPIO15 (HSPI CS)
];

#[inline]
pub(crate) const fn iomux_func_bits(func: u32) -> u32 {
    (((func & 0x4) != 0) as u32) << 8 | ((func & 0x3) << 4)
}

#[inline]
pub(crate) const fn gpio_func_index(pin: u8) -> u32 {
    match pin {
        0 | 2 | 4 | 5 => 0,
        _ => 3,
    }
}

/// Returns `true` iff `pin` is safe for user GPIO (excludes SPI Flash `GPIO6..=11`).
#[inline]
pub const fn is_safe_user_gpio(pin: u8) -> bool {
    matches!(pin, 0..=5 | 12..=16)
}

#[derive(Debug, Clone, Copy)]
pub struct GpioPin {
    pin: u8,
}

impl GpioPin {
    pub fn into_output(pin: u8, initial_high: bool) -> Self {
        assert!(is_safe_user_gpio(pin), "invalid or reserved SPI flash GPIO");
        let mut p = Self { pin };
        unsafe {
            if pin == 16 {
                let mux = reg_read(PAD_XPD_DCDC_CONF) & !0x43;
                reg_write(PAD_XPD_DCDC_CONF, mux | 0x01);
                reg_write(RTC_GPIO_CONF, reg_read(RTC_GPIO_CONF) & !1);
                reg_write(RTC_GPIO_ENABLE, (reg_read(RTC_GPIO_ENABLE) & !1) | 1);
            } else {
                let iomux = IOMUX_PIN_ADDR[pin as usize];
                let cur = reg_read(iomux) & !((1 << 8) | (3 << 4));
                reg_write(iomux, cur | iomux_func_bits(gpio_func_index(pin)));
                reg_write(GPIO_PIN_BASE + (pin as usize) * 4, 0);
                p.set_level(initial_high);
                reg_write(GPIO_ENABLE_W1TS, 1u32 << pin);
                #[cfg(feature = "qemu")]
                reg_write(GPIO_ENABLE, reg_read(GPIO_ENABLE) | (1u32 << pin));
                return p;
            }
        }
        p.set_level(initial_high);
        p
    }

    pub fn into_input(pin: u8, pull_up: bool) -> Self {
        assert!(is_safe_user_gpio(pin), "invalid or reserved SPI flash GPIO");
        unsafe {
            if pin == 16 {
                let mux = reg_read(PAD_XPD_DCDC_CONF) & !0x43;
                reg_write(PAD_XPD_DCDC_CONF, mux | 0x01);
                reg_write(RTC_GPIO_CONF, reg_read(RTC_GPIO_CONF) & !1);
                reg_write(RTC_GPIO_ENABLE, reg_read(RTC_GPIO_ENABLE) & !1);
            } else {
                let iomux = IOMUX_PIN_ADDR[pin as usize];
                let mut val = reg_read(iomux) & !((1 << 8) | (1 << 7) | (3 << 4));
                val |= iomux_func_bits(gpio_func_index(pin));
                if pull_up {
                    val |= 1 << 7;
                }
                reg_write(iomux, val);
                reg_write(GPIO_ENABLE_W1TC, 1u32 << pin);
                #[cfg(feature = "qemu")]
                {
                    reg_write(GPIO_ENABLE, reg_read(GPIO_ENABLE) & !(1u32 << pin));
                    // QEMU backs these registers with RAM. Model the weak
                    // pull-up so an unwired active-low button stays released.
                    mirror_level(pin, pull_up);
                }
            }
        }
        Self { pin }
    }

    #[inline]
    pub const fn pin_number(&self) -> u8 {
        self.pin
    }
}

#[cfg(feature = "qemu")]
unsafe fn mirror_level(pin: u8, high: bool) {
    // Writing an unrelated output must not replace the whole input bank.
    let mask = 1u32 << pin;
    let old = reg_read(GPIO_IN);
    reg_write(GPIO_IN, if high { old | mask } else { old & !mask });
}

/// QEMU external signal injection. The caller must serialize access to the
/// simulated bank with other GPIO operations, just as for the HAL methods.
#[cfg(feature = "qemu")]
pub fn simulate_input(pin: u8, high: bool) -> Result<(), HalError> {
    if pin >= 16 || !is_safe_user_gpio(pin) {
        return Err(HalError::InvalidChannel);
    }
    unsafe {
        if reg_read(GPIO_ENABLE) & (1u32 << pin) != 0 {
            return Err(HalError::Busy);
        }
        mirror_level(pin, high);
    }
    Ok(())
}

impl OutputPin for GpioPin {
    #[inline]
    fn set_high(&mut self) {
        unsafe {
            if self.pin == 16 {
                reg_write(RTC_GPIO_OUT, reg_read(RTC_GPIO_OUT) | 1);
            } else {
                reg_write(GPIO_OUT_W1TS, 1u32 << self.pin);
                #[cfg(feature = "qemu")]
                {
                    let next = reg_read(GPIO_OUT) | (1u32 << self.pin);
                    reg_write(GPIO_OUT, next);
                    mirror_level(self.pin, true);
                }
            }
        }
    }

    #[inline]
    fn set_low(&mut self) {
        unsafe {
            if self.pin == 16 {
                reg_write(RTC_GPIO_OUT, reg_read(RTC_GPIO_OUT) & !1);
            } else {
                reg_write(GPIO_OUT_W1TC, 1u32 << self.pin);
                #[cfg(feature = "qemu")]
                {
                    let next = reg_read(GPIO_OUT) & !(1u32 << self.pin);
                    reg_write(GPIO_OUT, next);
                    mirror_level(self.pin, false);
                }
            }
        }
    }
}

impl StatefulOutputPin for GpioPin {
    #[inline]
    fn is_set_high(&self) -> bool {
        unsafe {
            if self.pin == 16 {
                (reg_read(RTC_GPIO_OUT) & 1) != 0
            } else {
                (reg_read(GPIO_OUT) & (1u32 << self.pin)) != 0
            }
        }
    }
}

impl InputPin for GpioPin {
    #[inline]
    fn is_high(&self) -> bool {
        unsafe {
            if self.pin == 16 {
                (reg_read(RTC_GPIO_IN_DATA) & 1) != 0
            } else {
                (reg_read(GPIO_IN) & (1u32 << self.pin)) != 0
            }
        }
    }
}

/// Hardware Open-Drain GPIO pin (`GPIO0..5`, `GPIO12..15`) with internal pull-up enabled for I2C.
#[derive(Debug, Clone, Copy)]
pub struct Esp8266OpenDrainPin {
    pin: u8,
}

impl Esp8266OpenDrainPin {
    pub fn new(pin: u8) -> Self {
        assert!(
            matches!(pin, 0..=5 | 12..=15),
            "ESP8266 open-drain requires GPIO0..5 or GPIO12..15"
        );
        unsafe {
            let iomux = IOMUX_PIN_ADDR[pin as usize];
            let mut val = reg_read(iomux) & !((1 << 8) | (3 << 4));
            val |= iomux_func_bits(gpio_func_index(pin)) | (1 << 7); // GPFPU internal pull-up
            reg_write(iomux, val);
            // Set output latch high (released) BEFORE enabling output driver
            reg_write(GPIO_OUT_W1TS, 1u32 << pin);
            // GPC bit 2 = GPCD (1 = Open-Drain driver)
            reg_write(GPIO_PIN_BASE + (pin as usize) * 4, 1 << 2);
            reg_write(GPIO_ENABLE_W1TS, 1u32 << pin);
        }
        Self { pin }
    }
}

impl OpenDrainPin for Esp8266OpenDrainPin {
    #[inline]
    fn drive_low(&mut self) {
        unsafe {
            reg_write(GPIO_OUT_W1TC, 1u32 << self.pin);
        }
    }

    #[inline]
    fn release_high(&mut self) {
        unsafe {
            reg_write(GPIO_OUT_W1TS, 1u32 << self.pin);
        }
    }

    #[inline]
    fn is_line_high(&self) -> bool {
        unsafe { (reg_read(GPIO_IN) & (1u32 << self.pin)) != 0 }
    }
}

/// Dynamic multi-pin GPIO Bank implementing [`GpioController`] for OS & Shell IO access.
#[derive(Debug, Default)]
pub struct Esp8266GpioBank;

impl Esp8266GpioBank {
    pub const fn new() -> Self {
        Self
    }
}

impl GpioController for Esp8266GpioBank {
    #[inline]
    fn is_pin_valid(&self, pin: u8) -> bool {
        // Also reserve GPIO1/GPIO3 when UART0 console is active? Allow reading, guard flash 6..=11!
        is_safe_user_gpio(pin)
    }

    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError> {
        if !self.is_pin_valid(pin) {
            return Err(HalError::InvalidChannel);
        }
        match mode {
            PinMode::InputFloating => {
                let _ = GpioPin::into_input(pin, false);
            }
            PinMode::InputPullUp => {
                if pin == 16 {
                    return Err(HalError::Unsupported);
                }
                let _ = GpioPin::into_input(pin, true);
            }
            PinMode::OutputPushPull => {
                let cur = self.read_pin(pin).unwrap_or(false);
                let _ = GpioPin::into_output(pin, cur);
            }
            PinMode::OutputOpenDrain => {
                if pin == 16 {
                    return Err(HalError::Unsupported);
                }
                let _ = Esp8266OpenDrainPin::new(pin);
            }
        }
        Ok(())
    }

    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        if !self.is_pin_valid(pin) {
            return Err(HalError::InvalidChannel);
        }
        let mut p = GpioPin { pin };
        p.set_level(high);
        Ok(())
    }

    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        if !self.is_pin_valid(pin) {
            return Err(HalError::InvalidChannel);
        }
        let p = GpioPin { pin };
        Ok(p.is_high())
    }

    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        if !self.is_pin_valid(pin) {
            return Err(HalError::InvalidChannel);
        }
        let mut p = GpioPin { pin };
        Ok(p.toggle())
    }
}

//! DesignWare `DW_apb_gpio` controller (`GPIO0..GPIO3`, 128 pins) with deterministic shadow state.

#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
use core::ptr;

use gienah_hal::{
    GpioController, HalError, InputPin, OpenDrainPin, OutputPin, PinMode, StatefulOutputPin,
};

use crate::memmap::GPIO0_BASE;
#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
use crate::memmap::GPIO_BANK_STRIDE;

/// Number of `DW_apb_gpio` banks on CV1812H (`GPIO0..GPIO3`).
pub const GPIO_BANKS: usize = 4;
/// Number of pins per `DW_apb_gpio` bank.
pub const GPIO_PINS_PER_BANK: usize = 32;
/// Total general-purpose pins across `GPIO0..GPIO3` (`0..128`).
pub const MAX_GPIO_PINS: u8 = (GPIO_BANKS * GPIO_PINS_PER_BANK) as u8;

#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
const SWPORTA_DR_OFFSET: usize = 0x00;
#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
const SWPORTA_DDR_OFFSET: usize = 0x04;
#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
const EXT_PORTA_OFFSET: usize = 0x50;

#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
#[inline]
fn hw_read32(addr: usize) -> u32 {
    // SAFETY: `addr` points to a 4-byte aligned `DW_apb_gpio` MMIO register within `GPIO0..GPIO3`.
    unsafe { ptr::read_volatile(addr as *const u32) }
}

#[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
#[inline]
fn hw_write32(addr: usize, val: u32) {
    // SAFETY: `addr` points to a 4-byte aligned `DW_apb_gpio` MMIO register within `GPIO0..GPIO3`.
    unsafe {
        ptr::write_volatile(addr as *mut u32, val);
    }
}

#[inline]
const fn decode_pin(pin: u8) -> Result<(usize, u32), HalError> {
    if pin >= MAX_GPIO_PINS {
        return Err(HalError::InvalidChannel);
    }
    let bank = (pin as usize) / GPIO_PINS_PER_BANK;
    let shift = (pin as usize) % GPIO_PINS_PER_BANK;
    Ok((bank, 1u32 << shift))
}

/// 4-bank × 32-pin (`0..128`) CV1812H GPIO controller.
///
/// - On real `riscv64` hardware (`not(feature = "qemu")`), accesses DesignWare `DW_apb_gpio`
///   registers at `base + bank * 0x1000` (`SWPORTA_DR = 0x00`, `SWPORTA_DDR = 0x04`,
///   `EXT_PORTA = 0x50`).
/// - Under `feature = "qemu"` or on non-`riscv64` hosts, maintains deterministic `[u32; 4]`
///   direction, output, and input bitmasks without touching raw MMIO.
#[derive(Debug, Clone)]
pub struct Cv1812hGpioBank {
    base: usize,
    dir_mask: [u32; GPIO_BANKS],
    out_mask: [u32; GPIO_BANKS],
    in_mask: [u32; GPIO_BANKS],
    open_drain_mask: [u32; GPIO_BANKS],
}

impl Default for Cv1812hGpioBank {
    fn default() -> Self {
        Self::new()
    }
}

impl Cv1812hGpioBank {
    /// Construct a GPIO bank controller rooted at [`GPIO0_BASE`] (`0x0302_0000`).
    #[inline]
    pub const fn new() -> Self {
        Self::with_base(GPIO0_BASE)
    }

    /// Construct a GPIO bank controller with a custom `GPIO0` base address.
    #[inline]
    pub const fn with_base(base: usize) -> Self {
        Self {
            base,
            dir_mask: [0; GPIO_BANKS],
            out_mask: [0; GPIO_BANKS],
            in_mask: [0; GPIO_BANKS],
            open_drain_mask: [0; GPIO_BANKS],
        }
    }

    /// Base physical address of bank 0 (`GPIO0`).
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Encode `(bank, offset)` (`bank < 4`, `offset < 32`) into a linear pin index `0..128`.
    #[inline]
    pub const fn encode_pin(bank: u8, offset: u8) -> Result<u8, HalError> {
        if (bank as usize) >= GPIO_BANKS || (offset as usize) >= GPIO_PINS_PER_BANK {
            Err(HalError::InvalidChannel)
        } else {
            Ok(bank * (GPIO_PINS_PER_BANK as u8) + offset)
        }
    }

    /// Shadow direction bitmasks (`1` = actively driven output, `0` = input / Hi-Z).
    #[inline]
    pub const fn direction_masks(&self) -> [u32; GPIO_BANKS] {
        self.dir_mask
    }

    /// Shadow output level bitmasks (`1` = high, `0` = low).
    #[inline]
    pub const fn output_masks(&self) -> [u32; GPIO_BANKS] {
        self.out_mask
    }

    /// Inject an external input level into the shadow state for QEMU / host testing.
    pub fn set_simulated_input(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        let (bank, mask) = decode_pin(pin)?;
        if high {
            self.in_mask[bank] |= mask;
        } else {
            self.in_mask[bank] &= !mask;
        }
        Ok(())
    }

    #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
    #[inline]
    const fn bank_base(&self, bank: usize) -> usize {
        self.base + bank * GPIO_BANK_STRIDE
    }
}

impl GpioController for Cv1812hGpioBank {
    #[inline]
    fn is_pin_valid(&self, pin: u8) -> bool {
        pin < MAX_GPIO_PINS
    }

    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError> {
        let (bank, mask) = decode_pin(pin)?;

        match mode {
            PinMode::InputFloating => {
                self.open_drain_mask[bank] &= !mask;
                self.dir_mask[bank] &= !mask;
                self.out_mask[bank] &= !mask;
                self.in_mask[bank] &= !mask;
            }
            PinMode::InputPullUp => {
                self.open_drain_mask[bank] &= !mask;
                self.dir_mask[bank] &= !mask;
                self.out_mask[bank] |= mask;
                self.in_mask[bank] |= mask;
            }
            PinMode::OutputPushPull => {
                self.open_drain_mask[bank] &= !mask;
                self.dir_mask[bank] |= mask;
                self.out_mask[bank] &= !mask;
                self.in_mask[bank] &= !mask;
            }
            PinMode::OutputOpenDrain => {
                self.open_drain_mask[bank] |= mask;
                self.dir_mask[bank] &= !mask;
                self.out_mask[bank] |= mask;
                self.in_mask[bank] |= mask;
            }
        }

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let b = self.bank_base(bank);
            let dr = hw_read32(b + SWPORTA_DR_OFFSET);
            let ddr = hw_read32(b + SWPORTA_DDR_OFFSET);
            match mode {
                PinMode::InputFloating | PinMode::InputPullUp => {
                    hw_write32(b + SWPORTA_DDR_OFFSET, ddr & !mask);
                }
                PinMode::OutputPushPull => {
                    hw_write32(b + SWPORTA_DR_OFFSET, dr & !mask);
                    hw_write32(b + SWPORTA_DDR_OFFSET, ddr | mask);
                }
                PinMode::OutputOpenDrain => {
                    // Emulate open-drain on DW_apb_gpio: keep DR bit = 0 and release DDR = 0 (Hi-Z).
                    hw_write32(b + SWPORTA_DR_OFFSET, dr & !mask);
                    hw_write32(b + SWPORTA_DDR_OFFSET, ddr & !mask);
                }
            }
        }

        Ok(())
    }

    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError> {
        let (bank, mask) = decode_pin(pin)?;
        let is_od = (self.open_drain_mask[bank] & mask) != 0;

        if high {
            self.out_mask[bank] |= mask;
            self.in_mask[bank] |= mask;
            if is_od {
                self.dir_mask[bank] &= !mask;
            } else {
                self.dir_mask[bank] |= mask;
            }
        } else {
            self.out_mask[bank] &= !mask;
            self.in_mask[bank] &= !mask;
            self.dir_mask[bank] |= mask;
        }

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let b = self.bank_base(bank);
            let dr = hw_read32(b + SWPORTA_DR_OFFSET);
            let ddr = hw_read32(b + SWPORTA_DDR_OFFSET);
            if is_od {
                hw_write32(b + SWPORTA_DR_OFFSET, dr & !mask);
                if high {
                    hw_write32(b + SWPORTA_DDR_OFFSET, ddr & !mask);
                } else {
                    hw_write32(b + SWPORTA_DDR_OFFSET, ddr | mask);
                }
            } else {
                if high {
                    hw_write32(b + SWPORTA_DR_OFFSET, dr | mask);
                } else {
                    hw_write32(b + SWPORTA_DR_OFFSET, dr & !mask);
                }
                hw_write32(b + SWPORTA_DDR_OFFSET, ddr | mask);
            }
        }

        Ok(())
    }

    fn read_pin(&self, pin: u8) -> Result<bool, HalError> {
        let (bank, mask) = decode_pin(pin)?;

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let b = self.bank_base(bank);
            Ok((hw_read32(b + EXT_PORTA_OFFSET) & mask) != 0)
        }

        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        {
            Ok((self.in_mask[bank] & mask) != 0)
        }
    }

    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError> {
        let (bank, mask) = decode_pin(pin)?;

        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        let current = {
            let b = self.bank_base(bank);
            if (self.open_drain_mask[bank] & mask) != 0 {
                (hw_read32(b + SWPORTA_DDR_OFFSET) & mask) == 0
            } else {
                (hw_read32(b + SWPORTA_DR_OFFSET) & mask) != 0
            }
        };

        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        let current = (self.out_mask[bank] & mask) != 0;

        let next = !current;
        self.write_pin(pin, next)?;
        Ok(next)
    }
}

/// Dedicated single GPIO pin handle implementing [`OutputPin`], [`StatefulOutputPin`], and [`InputPin`].
///
/// Compatible with [`gienah_hal::ActiveHighLed`] and [`gienah_hal::ActiveLowLed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cv1812hGpioPin {
    base: usize,
    pin: u8,
    level: bool,
}

impl Cv1812hGpioPin {
    /// Create and configure a push-pull output pin (`pin < 128`) at [`GPIO0_BASE`].
    pub fn new_output(pin: u8, initial_high: bool) -> Result<Self, HalError> {
        Self::new_output_with_base(GPIO0_BASE, pin, initial_high)
    }

    /// Create and configure a push-pull output pin (`pin < 128`) with a custom `GPIO0` base.
    pub fn new_output_with_base(
        base: usize,
        pin: u8,
        initial_high: bool,
    ) -> Result<Self, HalError> {
        let (_bank, _mask) = decode_pin(pin)?;
        let mut gp = Self {
            base,
            pin,
            level: initial_high,
        };
        gp.set_level(initial_high);
        Ok(gp)
    }

    /// Create and configure an input pin (`pin < 128`) at [`GPIO0_BASE`].
    pub fn new_input(pin: u8) -> Result<Self, HalError> {
        let (bank, mask) = decode_pin(pin)?;
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        {
            let b = GPIO0_BASE + bank * GPIO_BANK_STRIDE;
            hw_write32(
                b + SWPORTA_DDR_OFFSET,
                hw_read32(b + SWPORTA_DDR_OFFSET) & !mask,
            );
        }
        #[cfg(any(feature = "qemu", not(target_arch = "riscv64")))]
        let _ = (bank, mask);

        Ok(Self {
            base: GPIO0_BASE,
            pin,
            level: false,
        })
    }

    /// Const constructor for static board tables (`pin` is masked into `0..128`).
    #[inline]
    pub const fn from_raw(pin: u8, initial_high: bool) -> Self {
        Self {
            base: GPIO0_BASE,
            pin: pin & 0x7F,
            level: initial_high,
        }
    }

    /// Base physical address of bank 0 (`GPIO0`).
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Linear pin number (`0..128`).
    #[inline]
    pub const fn pin(&self) -> u8 {
        self.pin
    }

    /// Set simulated input state for QEMU / host tests.
    #[inline]
    pub fn set_simulated_level(&mut self, high: bool) {
        self.level = high;
    }
}

impl OutputPin for Cv1812hGpioPin {
    #[inline]
    fn set_high(&mut self) {
        self.level = true;
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            hw_write32(
                b + SWPORTA_DR_OFFSET,
                hw_read32(b + SWPORTA_DR_OFFSET) | mask,
            );
            hw_write32(
                b + SWPORTA_DDR_OFFSET,
                hw_read32(b + SWPORTA_DDR_OFFSET) | mask,
            );
        }
    }

    #[inline]
    fn set_low(&mut self) {
        self.level = false;
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            hw_write32(
                b + SWPORTA_DR_OFFSET,
                hw_read32(b + SWPORTA_DR_OFFSET) & !mask,
            );
            hw_write32(
                b + SWPORTA_DDR_OFFSET,
                hw_read32(b + SWPORTA_DDR_OFFSET) | mask,
            );
        }
    }
}

impl StatefulOutputPin for Cv1812hGpioPin {
    #[inline]
    fn is_set_high(&self) -> bool {
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            return (hw_read32(b + SWPORTA_DR_OFFSET) & mask) != 0;
        }
        self.level
    }
}

impl InputPin for Cv1812hGpioPin {
    #[inline]
    fn is_high(&self) -> bool {
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            return (hw_read32(b + EXT_PORTA_OFFSET) & mask) != 0;
        }
        self.level
    }
}

/// Open-drain bidirectional GPIO pin implementing [`OpenDrainPin`] for [`gienah_hal::SoftI2c`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cv1812hOpenDrainPin {
    base: usize,
    pin: u8,
    released_high: bool,
}

impl Cv1812hOpenDrainPin {
    /// Create and release an open-drain pin (`pin < 128`) at [`GPIO0_BASE`].
    pub fn new(pin: u8) -> Result<Self, HalError> {
        Self::new_with_base(GPIO0_BASE, pin)
    }

    /// Create and release an open-drain pin (`pin < 128`) with a custom `GPIO0` base.
    pub fn new_with_base(base: usize, pin: u8) -> Result<Self, HalError> {
        let (_bank, _mask) = decode_pin(pin)?;
        let mut od = Self {
            base,
            pin,
            released_high: true,
        };
        od.release_high();
        Ok(od)
    }

    /// Const constructor for static initialization (`pin` is masked into `0..128`).
    #[inline]
    pub const fn from_raw(pin: u8) -> Self {
        Self {
            base: GPIO0_BASE,
            pin: pin & 0x7F,
            released_high: true,
        }
    }

    /// Base physical address of bank 0 (`GPIO0`).
    #[inline]
    pub const fn base(&self) -> usize {
        self.base
    }

    /// Linear pin number (`0..128`).
    #[inline]
    pub const fn pin(&self) -> u8 {
        self.pin
    }
}

impl OpenDrainPin for Cv1812hOpenDrainPin {
    #[inline]
    fn drive_low(&mut self) {
        self.released_high = false;
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            hw_write32(
                b + SWPORTA_DR_OFFSET,
                hw_read32(b + SWPORTA_DR_OFFSET) & !mask,
            );
            hw_write32(
                b + SWPORTA_DDR_OFFSET,
                hw_read32(b + SWPORTA_DDR_OFFSET) | mask,
            );
        }
    }

    #[inline]
    fn release_high(&mut self) {
        self.released_high = true;
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            hw_write32(
                b + SWPORTA_DR_OFFSET,
                hw_read32(b + SWPORTA_DR_OFFSET) & !mask,
            );
            hw_write32(
                b + SWPORTA_DDR_OFFSET,
                hw_read32(b + SWPORTA_DDR_OFFSET) & !mask,
            );
        }
    }

    #[inline]
    fn is_line_high(&self) -> bool {
        #[cfg(all(target_arch = "riscv64", not(feature = "qemu")))]
        if let Ok((bank, mask)) = decode_pin(self.pin) {
            let b = self.base + bank * GPIO_BANK_STRIDE;
            return (hw_read32(b + EXT_PORTA_OFFSET) & mask) != 0;
        }
        self.released_high
    }
}

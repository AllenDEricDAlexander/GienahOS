//! ADC1 single-channel conversions, including die temperature and VREFINT.

use super::{config_crl_crh, reg_read, reg_write, GpioPort, RCC_APB2ENR};
use gienah_hal::{AdcController, HalError};

const ADC1_BASE: usize = 0x4001_2400;

// ============================================================================
// Hardware 12-bit `ADC1` (`0x4001_2400`, Channels `0..9` = `PA0..PA7, PB0..PB1`)
// ============================================================================

const ADC1_SR: usize = ADC1_BASE;
const ADC1_CR2: usize = ADC1_BASE + 0x08;
const ADC1_SMPR1: usize = ADC1_BASE + 0x0C;
const ADC1_SMPR2: usize = ADC1_BASE + 0x10;
const ADC1_SQR3: usize = ADC1_BASE + 0x34;
const ADC1_DR: usize = ADC1_BASE + 0x4C;
const ADON: u32 = 1;
const TSVREFE: u32 = 1 << 23;

#[derive(Default)]
pub struct Stm32Adc1 {
    initialized: bool,
}

impl Stm32Adc1 {
    pub const TEMPERATURE_CHANNEL: u8 = 16;
    pub const VREFINT_CHANNEL: u8 = 17;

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
        let enable_adc = || {
            reg_write(RCC_APB2ENR, reg_read(RCC_APB2ENR) | (1 << 9));
            let _ = reg_read(RCC_APB2ENR);
        };
        #[cfg(all(target_arch = "arm", not(feature = "qemu")))]
        cortex_m::interrupt::free(|_| enable_adc());
        #[cfg(not(all(target_arch = "arm", not(feature = "qemu"))))]
        enable_adc();
        reg_write(ADC1_CR2, ADON);
        for _ in 0..200 {
            core::hint::spin_loop();
        }
        // Reset the calibration register, then start calibration. The ADC
        // clears RSTCAL and CAL on completion. Bound both waits.
        for bit in [1 << 3, 1 << 2] {
            reg_write(ADC1_CR2, ADON | bit);
            if !(0..10_000).any(|_| reg_read(ADC1_CR2) & bit == 0) {
                reg_write(ADC1_CR2, 0);
                return Err(HalError::Timeout);
            }
        }
        // 239.5 cycles sample time for external channels 0..9.
        reg_write(ADC1_SMPR2, 0x3FFF_FFFF);
        // Internal sensor needs at least 17.1 us acquisition time. With the
        // board's ADC clock <=14 MHz, 239.5 ADC cycles suffice for both 16/17.
        reg_write(ADC1_SMPR1, reg_read(ADC1_SMPR1) | (0x3f << 18));
        self.initialized = true;
        Ok(())
    }

    unsafe fn prepare_internal_sensor(&self, channel: u8) -> u32 {
        // Keep TSVREFE latched once enabled. Returning to an external channel
        // must not turn the reference off or otherwise change ADC1's scale.
        let mut control = ADON | (reg_read(ADC1_CR2) & TSVREFE);
        if channel >= Self::TEMPERATURE_CHANNEL && control & TSVREFE == 0 {
            control |= TSVREFE;
            reg_write(ADC1_CR2, control);
            // Sensor startup: allow at least 10 us at the F103's 72 MHz
            // maximum system clock. The conversion starts on the next ADON
            // write, after TSVREFE has stabilized.
            #[cfg(target_arch = "arm")]
            cortex_m::asm::delay(1_000);
            #[cfg(not(target_arch = "arm"))]
            for _ in 0..1_000 {
                core::hint::spin_loop();
            }
        }
        control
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
        if channel > 9 && !matches!(channel, Self::TEMPERATURE_CHANNEL | Self::VREFINT_CHANNEL) {
            return Err(HalError::InvalidChannel);
        }
        if cfg!(feature = "qemu") {
            return Ok(match channel {
                Self::TEMPERATURE_CHANNEL => 1775, // typical VSENSE at 25 C
                Self::VREFINT_CHANNEL => 1489,     // 1.20 V at nominal 3.3 V
                _ => 2048,
            });
        }
        unsafe {
            self.ensure_init()?;
            match channel {
                0..=7 => config_crl_crh(GpioPort::A, channel, 0b0000), // Analog input mode
                8..=9 => config_crl_crh(GpioPort::B, channel - 8, 0b0000),
                _ => {} // Internal channels have no GPIO pin configuration.
            }
            let control = self.prepare_internal_sensor(channel);
            reg_write(ADC1_SR, 0); // do not consume a stale end-of-conversion flag
            reg_write(ADC1_SQR3, channel as u32);
            // Second write to ADON triggers single conversion on STM32F1
            reg_write(ADC1_CR2, control);
            let mut guard = 10_000u32;
            while (reg_read(ADC1_SR) & (1 << 1)) == 0 {
                if guard == 0 {
                    // The next caller may select a different channel. Stop a
                    // potentially unfinished conversion before releasing ADC1.
                    reg_write(ADC1_CR2, 0);
                    self.initialized = false;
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
        assert_eq!(adc.read_sample(15), Err(HalError::InvalidChannel));
        assert_eq!(adc.read_raw(Stm32Adc1::TEMPERATURE_CHANNEL), Ok(1775));
        assert_eq!(adc.read_raw(Stm32Adc1::VREFINT_CHANNEL), Ok(1489));
        assert_eq!(adc.read_sample(18), Err(HalError::InvalidChannel));
        assert_eq!(adc.read_millivolts(1), Ok(1650));
    }

    #[test]
    fn internal_channels_do_not_claim_a_gpio_pin() {
        let adc = Stm32Adc1::new();
        assert_eq!(adc.gpio_pin(Stm32Adc1::TEMPERATURE_CHANNEL), None);
        assert_eq!(adc.gpio_pin(Stm32Adc1::VREFINT_CHANNEL), None);
        assert_eq!(adc.gpio_pin(1), Some(1));
        assert_eq!(adc.gpio_pin(9), Some(17));
    }
}

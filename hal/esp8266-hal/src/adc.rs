//! ESP8266EX 10-bit SAR ADC (`TOUT` / NodeMCU `A0`, `0x6000_0D50`).
//!
//! - `channel 0`: Native `TOUT` pin voltage (`0..1023` raw, `0..1000 mV`)
//! - `channel 1`: NodeMCU / Wemos D1 Mini `A0` scaled divider (`220k + 100k` -> `0..3200 mV`)

use gienah_hal::{AdcController, HalError};

use crate::{reg_read, reg_write, PERIPH_BASE};

const SAR_CFG: usize = PERIPH_BASE + 0xD50;
const SAR_TIM2: usize = PERIPH_BASE + 0xD5C;
const SAR_CFG2: usize = PERIPH_BASE + 0xD60;
const SAR_DATA: usize = PERIPH_BASE + 0xD80;

#[derive(Debug, Clone, Copy, Default)]
pub struct Esp8266Adc;

impl Esp8266Adc {
    pub const fn new() -> Self {
        Self
    }

    fn millivolts(channel: u8, raw: u16) -> Result<u16, HalError> {
        let full_scale_mv = match channel {
            0 => 1_000u32, // Raw ESP8266 TOUT pin (0 .. 1.0 V)
            1 => 3_200u32, // NodeMCU / Wemos D1 Mini A0 voltage divider (0 .. 3.2 V)
            _ => return Err(HalError::InvalidChannel),
        };
        Ok(((u32::from(raw) * full_scale_mv) / 1023) as u16)
    }

    fn sample_sar_10bit() -> u16 {
        unsafe {
            // Enable SAR single conversion & wait with bounded loop so it never blocks indefinitely
            let cfg = reg_read(SAR_CFG);
            reg_write(SAR_CFG2, reg_read(SAR_CFG2) | 1);
            reg_write(SAR_TIM2, reg_read(SAR_TIM2) | (1 << 21));
            reg_write(SAR_CFG, (cfg & !0x1C) | 0x02);

            let mut guard = 1_000u32;
            while ((reg_read(SAR_CFG) >> 24) & 0x07) != 0 && guard > 0 {
                guard -= 1;
                core::hint::spin_loop();
            }

            // ESP8266 SAR data register is 11-bit inverted relative to Vref (~1.0V)
            let raw11 = (reg_read(SAR_DATA) & 0x07FF) as u16;
            let inv = 2047u16.saturating_sub(raw11);
            (inv >> 1).min(1023)
        }
    }
}

impl AdcController for Esp8266Adc {
    #[inline]
    fn resolution_bits(&self) -> u8 {
        10
    }

    fn read_raw(&mut self, channel: u8) -> Result<u16, HalError> {
        if channel > 1 {
            return Err(HalError::InvalidChannel);
        }
        Ok(Self::sample_sar_10bit())
    }

    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError> {
        self.read_sample(channel).map(|(_, millivolts)| millivolts)
    }

    fn read_sample(&mut self, channel: u8) -> Result<(u16, u16), HalError> {
        let raw = self.read_raw(channel)?;
        Ok((raw, Self::millivolts(channel, raw)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adc_millivolts_preserve_both_channel_scales() {
        for (channel, half_mv, full_mv) in [(0, 500, 1000), (1, 1601, 3200)] {
            assert_eq!(Esp8266Adc::millivolts(channel, 0), Ok(0));
            assert_eq!(Esp8266Adc::millivolts(channel, 512), Ok(half_mv));
            assert_eq!(Esp8266Adc::millivolts(channel, 1023), Ok(full_mv));
        }
        assert_eq!(
            Esp8266Adc::millivolts(2, 512),
            Err(HalError::InvalidChannel)
        );
        assert_eq!(
            Esp8266Adc::new().read_sample(2),
            Err(HalError::InvalidChannel)
        );
    }
}

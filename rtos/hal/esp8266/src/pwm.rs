//! ESP8266EX Zero-Jitter Hardware Sigma-Delta PWM Controller (`0x6000_0368`).
//!
//! Routes the on-chip Sigma-Delta pulse generator to any valid GPIO (`0..=5`, `12..=15`),
//! handling `0%` (`0` permille) and `100%` (`1000` permille) as solid digital DC outputs.

use gienah_hal::{HalError, OutputPin, PwmController};

use crate::gpio::{
    gpio_func_index, iomux_func_bits, GpioPin, GPIO_ENABLE_W1TS, GPIO_PIN_BASE, IOMUX_PIN_ADDR,
};
use crate::{reg_read, reg_write, PERIPH_BASE};

const GPIO_SIGMA_DELTA: usize = PERIPH_BASE + 0x368;
const SD_ENABLE_BIT: u32 = 1 << 16;

pub struct Esp8266Pwm {
    active: [Option<(u32, u16)>; 16],
}

impl Esp8266Pwm {
    pub const fn new() -> Self {
        Self { active: [None; 16] }
    }

    #[inline]
    const fn valid_pwm_pin(ch: u8) -> bool {
        matches!(ch, 0..=5 | 12..=15)
    }
}

impl PwmController for Esp8266Pwm {
    #[inline]
    fn max_channel(&self) -> u8 {
        15
    }

    fn set_pwm(&mut self, channel: u8, freq_hz: u32, duty_permille: u16) -> Result<(), HalError> {
        if !Self::valid_pwm_pin(channel) || freq_hz == 0 {
            return Err(HalError::InvalidChannel);
        }
        let clamped = duty_permille.min(1_000);
        let idx = channel as usize;

        // Every non-DC pin is driven by the same sigma-delta generator.
        // Reprogramming it while another pin uses a different waveform
        // would silently change that pin's output.
        if clamped > 0
            && clamped < 1_000
            && self.active.iter().enumerate().any(|(i, active)| {
                i != idx
                    && active.is_some_and(|(freq, duty)| {
                        duty > 0 && duty < 1_000 && (freq, duty) != (freq_hz, clamped)
                    })
            })
        {
            return Err(HalError::Busy);
        }

        unsafe {
            // Ensure IO_MUX selects GPIO function and output driver is enabled
            let iomux = IOMUX_PIN_ADDR[idx];
            let cur_mux = reg_read(iomux) & !((1 << 8) | (3 << 4));
            reg_write(iomux, cur_mux | iomux_func_bits(gpio_func_index(channel)));
            reg_write(GPIO_ENABLE_W1TS, 1u32 << channel);

            let pin_ctrl_addr = GPIO_PIN_BASE + idx * 4;
            if clamped == 0 || clamped == 1_000 {
                // Disconnect Sigma-Delta source (bit 0 = 0 -> GPIO_DATA) and drive exact DC rail
                reg_write(pin_ctrl_addr, reg_read(pin_ctrl_addr) & !1);
                let mut gp = GpioPin::into_output(channel, clamped == 1_000);
                gp.set_level(clamped == 1_000);
            } else {
                // 80 MHz / 256 = 312.5 kHz base carrier divided by (prescale + 1)
                let prescale = (312_500u32 / freq_hz).saturating_sub(1).min(255);
                let target = ((clamped as u32 * 255) / 1_000).clamp(1, 254);
                reg_write(GPIO_SIGMA_DELTA, SD_ENABLE_BIT | (prescale << 8) | target);
                // Connect pin source to Sigma-Delta (GPC bit 0 = 1) in push-pull mode (bit 2 = 0)
                reg_write(pin_ctrl_addr, (reg_read(pin_ctrl_addr) & !(1 << 2)) | 1);
            }
        }

        self.active[idx] = Some((freq_hz, clamped));
        if !self
            .active
            .iter()
            .flatten()
            .any(|&(_, duty)| duty > 0 && duty < 1_000)
        {
            unsafe {
                reg_write(GPIO_SIGMA_DELTA, 0);
            }
        }
        Ok(())
    }

    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError> {
        if !Self::valid_pwm_pin(channel) {
            return Err(HalError::InvalidChannel);
        }
        let idx = channel as usize;
        unsafe {
            let pin_ctrl_addr = GPIO_PIN_BASE + idx * 4;
            reg_write(pin_ctrl_addr, reg_read(pin_ctrl_addr) & !1);
        }
        let _ = GpioPin::into_output(channel, false);
        self.active[idx] = None;
        if !self
            .active
            .iter()
            .flatten()
            .any(|&(_, duty)| duty > 0 && duty < 1_000)
        {
            unsafe {
                reg_write(GPIO_SIGMA_DELTA, 0);
            }
        }
        Ok(())
    }

    fn get_pwm(&self, channel: u8) -> Result<Option<(u32, u16)>, HalError> {
        if !Self::valid_pwm_pin(channel) {
            return Err(HalError::InvalidChannel);
        }
        Ok(self.active[channel as usize])
    }
}

//! Multi-channel Onboard IO Controller Traits (`GpioController`, `PwmController`, `AdcController`).

use crate::HalError;

/// Runtime digital GPIO pin configuration mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinMode {
    InputFloating,
    InputPullUp,
    OutputPushPull,
    OutputOpenDrain,
}

/// Dynamic multi-pin GPIO controller enabling runtime pin reconfiguration and Shell `gpio` commands.
pub trait GpioController {
    /// Return `true` if `pin` is safe and available for general-purpose I/O on this SoC/board.
    fn is_pin_valid(&self, pin: u8) -> bool;

    /// Map a controller-local pin number into this board's resource
    /// namespace. A GPIO expander can use a distinct range.
    fn gpio_pin(&self, pin: u8) -> Option<u8> {
        Some(pin)
    }

    /// Configure `pin` electrical mode.
    fn set_pin_mode(&mut self, pin: u8, mode: PinMode) -> Result<(), HalError>;

    /// Drive output `pin` high (`true`) or low (`false`).
    fn write_pin(&mut self, pin: u8, high: bool) -> Result<(), HalError>;

    /// Sample input/current logic level on `pin`.
    fn read_pin(&self, pin: u8) -> Result<bool, HalError>;

    /// Toggle output `pin`, returning the new logic level.
    fn toggle_pin(&mut self, pin: u8) -> Result<bool, HalError>;
}

/// Multi-channel Pulse-Width Modulation (PWM) controller (`0 ..= 1000` permille duty cycle).
///
/// Using integer permille (`0` = 0.0%, `500` = 50.0%, `1000` = 100.0%) avoids soft-float overhead
/// on FPU-less microcontrollers like ESP8266 (LX106) and STM32F103 (Cortex-M3).
pub trait PwmController {
    /// Number of logical/pin PWM channels supported.
    fn max_channel(&self) -> u8;

    /// Virtual GPIO number used by this PWM channel (if it drives a GPIO).
    fn gpio_pin(&self, channel: u8) -> Option<u8> {
        Some(channel)
    }

    /// Configure PWM output on `channel` at `freq_hz` with `duty_permille` (`0..=1000`).
    fn set_pwm(&mut self, channel: u8, freq_hz: u32, duty_permille: u16) -> Result<(), HalError>;

    /// Stop PWM output on `channel` and return it to idle low level.
    fn disable_pwm(&mut self, channel: u8) -> Result<(), HalError>;

    /// Query last configured `(freq_hz, duty_permille)` on `channel`, if active.
    fn get_pwm(&self, channel: u8) -> Result<Option<(u32, u16)>, HalError>;
}

/// Analog-to-Digital Converter (ADC) controller.
pub trait AdcController {
    /// Native ADC bit resolution (e.g. `10` bits on ESP8266 `0..1023`, `12` bits on STM32 `0..4095`).
    fn resolution_bits(&self) -> u8;

    /// Virtual GPIO number reconfigured into analog mode for a conversion.
    fn gpio_pin(&self, _channel: u8) -> Option<u8> {
        None
    }

    /// Sample raw integer count on `channel`.
    fn read_raw(&mut self, channel: u8) -> Result<u16, HalError>;

    /// Sample calibrated/approximated voltage in millivolts (`mV`) on `channel`.
    fn read_millivolts(&mut self, channel: u8) -> Result<u16, HalError>;

    /// Return `(raw, millivolts)` from the same ADC conversion.
    ///
    /// Implement this when the raw sample can be converted to millivolts.
    /// Legacy drivers can keep their separate read methods. The default
    /// rejects paired readings instead of mixing two independent samples.
    fn read_sample(&mut self, _channel: u8) -> Result<(u16, u16), HalError> {
        Err(HalError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LegacyAdc {
        reads: u8,
    }

    // Existing implementations of just the two independent methods still
    // compile and work. A paired read must not silently sample twice.
    impl AdcController for LegacyAdc {
        fn resolution_bits(&self) -> u8 {
            10
        }

        fn read_raw(&mut self, _: u8) -> Result<u16, HalError> {
            self.reads += 1;
            Ok(512)
        }

        fn read_millivolts(&mut self, _: u8) -> Result<u16, HalError> {
            self.reads += 1;
            Ok(500)
        }
    }

    #[test]
    fn legacy_adc_has_no_implicit_double_sample() {
        let mut adc = LegacyAdc { reads: 0 };
        assert_eq!(adc.read_sample(0), Err(HalError::Unsupported));
        assert_eq!(adc.reads, 0);
        assert_eq!(adc.read_raw(0), Ok(512));
        assert_eq!(adc.read_millivolts(0), Ok(500));
        assert_eq!(adc.reads, 2);
    }
}

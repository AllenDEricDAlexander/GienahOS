//! Optional panel inputs. ADC and pin ownership remain with the board adapter;
//! the application consumes samples without depending on the STM32 HAL.

use gienah_os_core::hal::HalError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pa1Mode {
    #[default]
    Potentiometer,
    Touch,
    Off,
}

impl Pa1Mode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Potentiometer => "pot",
            Self::Touch => "touch",
            Self::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTemperature {
    /// Approximate MCU die temperature in hundredths of a degree Celsius.
    pub centi_c: i32,
    /// Estimated ADC reference voltage (VREF+ tied to VDDA on this board).
    pub vdda_mv: u16,
}

impl CpuTemperature {
    /// STM32F103 datasheet typical values: VREFINT = 1.20 V, VSENSE at
    /// 25 C = 1.43 V, magnitude of average slope = 4.3 mV/C. VREFINT and
    /// VSENSE must be acquired through the same leased ADC1 controller.
    pub fn from_raw(sense: u16, reference: u16) -> Result<Self, HalError> {
        if !(1..4095).contains(&sense) || !(1..4095).contains(&reference) {
            return Err(HalError::ProtocolError);
        }
        let reference = u32::from(reference);
        let vdda_mv = (1_200 * 4095 + reference / 2) / reference;
        // Allow tolerance in the nominal 1.20 V reference across the F103's
        // operating ADC supply range, while rejecting invalid conversions.
        if !(2_300..=3_750).contains(&vdda_mv) {
            return Err(HalError::ProtocolError);
        }
        // Compute the ratio directly to avoid early rounding to millivolts.
        let sense_uv =
            (1_200_000i64 * i64::from(sense) + i64::from(reference / 2)) / i64::from(reference);
        let delta = (1_430_000 - sense_uv) * 100;
        let centi_c = 2_500 + ((delta + delta.signum() * 2_150) / 4_300) as i32;
        if !(-10_000..=17_500).contains(&centi_c) {
            return Err(HalError::ProtocolError);
        }
        Ok(Self {
            centi_c,
            vdda_mv: vdda_mv as u16,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IrFrame {
    pub address: u16,
    pub command: u8,
    pub extended: bool,
    pub repeat: bool,
}

pub trait ExtraInputs: Send + 'static {
    fn pa1_mode(&self) -> Pa1Mode;
    fn set_pa1_mode(&mut self, mode: Pa1Mode) -> Result<(), HalError>;
    fn read_cpu_temperature(&mut self) -> Result<CpuTemperature, HalError>;
    fn read_potentiometer(&mut self) -> Result<u16, HalError>;
    fn read_touch(&mut self) -> Result<bool, HalError>;
    /// Last RC charge count and calibrated idle count, in CPU cycles. A zero
    /// baseline indicates that no valid calibration has been established.
    fn touch_diagnostics(&self) -> Option<(u32, u32)> {
        None
    }
    fn ir_online(&self) -> bool;
    fn poll_ir(&mut self) -> Option<IrFrame>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_temperature_tracks_reference_voltage_and_slope() {
        let sample = CpuTemperature::from_raw(1775, 1489).unwrap();
        assert!((sample.centi_c - 2500).abs() < 25);
        assert!((i32::from(sample.vdda_mv) - 3300).abs() <= 2);

        // Lower supply changes both channel counts; the temperature should
        // remain near 25 C. Rising temperature reduces VSENSE.
        let sample = CpuTemperature::from_raw(1952, 1638).unwrap();
        assert!((sample.centi_c - 2500).abs() < 25);
        assert_eq!(sample.vdda_mv, 3000);
        assert!(CpuTemperature::from_raw(1680, 1489).unwrap().centi_c > 4_000);
    }

    #[test]
    fn internal_temperature_rejects_invalid_and_implausible_adc_samples() {
        for (sense, reference) in [
            (0, 1489),
            (1, 1489),
            (1775, 0),
            (4095, 1489),
            (1775, 100),
            (1775, 4000),
        ] {
            assert_eq!(
                CpuTemperature::from_raw(sense, reference),
                Err(HalError::ProtocolError)
            );
        }
    }
}

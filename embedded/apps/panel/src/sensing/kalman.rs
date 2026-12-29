//! Six independent scalar random-walk Kalman filters for the 20 Hz display
//! stream. Estimates stay in physical units (Q8), not unit-length vectors.
//! Covariance is expressed as a ratio to the measurement variance R (Q10).
//! This avoids floating point and large squared angular rates on Cortex-M3.

use gienah_drivers::MotionSample;

const ONE: i32 = 1024;
const QUIET_Q: i32 = 8; // Q/R = 1/128, steady-state gain ~0.085
const MOVING_Q: i32 = 16 * ONE; // gain above 0.94 when the input changes rapidly

#[derive(Clone, Copy)]
struct Axis {
    estimate: i32,
    variance: i32,
}

impl Axis {
    const EMPTY: Self = Self {
        estimate: 0,
        variance: 0,
    };

    fn update(&mut self, input: i32, threshold: i32) -> i32 {
        // Even the extreme gyro values including offset are < 2,020,000 mdps.
        let observation = input * 256;
        if self.variance == 0 {
            self.estimate = observation;
            self.variance = ONE;
            return input;
        }

        let innovation = observation - self.estimate;
        let process = if innovation.abs() > threshold * 256 {
            MOVING_Q
        } else {
            QUIET_Q
        };
        let predicted = self.variance + process;
        // K = P'/(P' + R). For a scalar direct observation, P/R = K.
        let gain = (predicted * ONE + (predicted + ONE) / 2) / (predicted + ONE);
        self.variance = gain;
        self.estimate += ((i64::from(innovation) * i64::from(gain) + 512) >> 10) as i32;
        (self.estimate + 128) >> 8
    }
}

pub(super) struct Kalman {
    accel: [Axis; 3],
    gyro: [Axis; 3],
}

impl Kalman {
    pub const fn new() -> Self {
        Self {
            accel: [Axis::EMPTY; 3],
            gyro: [Axis::EMPTY; 3],
        }
    }

    pub fn update(&mut self, mut sample: MotionSample) -> MotionSample {
        // Innovations several times larger than the measured noise floor
        // (~2 mg, ~30 mdps) indicate motion. Temperature is not a motion axis.
        for i in 0..3 {
            sample.accel_mg[i] = self.accel[i].update(sample.accel_mg[i], 10);
            sample.gyro_mdps[i] = self.gyro[i].update(sample.gyro_mdps[i], 180);
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooths_noise_without_normalizing_acceleration_or_hiding_motion() {
        let mut filter = Kalman::new();
        let mut sample = MotionSample {
            accel_mg: [0, 0, 850],
            gyro_mdps: [0; 3],
            temp_centi_c: 2115,
        };
        assert_eq!(filter.update(sample), sample);
        for i in 0..80 {
            let sign = if i % 2 == 0 { 1 } else { -1 };
            sample.accel_mg[2] = 850 + sign * 3;
            sample.gyro_mdps[1] = sign * 61;
            let out = filter.update(sample);
            if i > 25 {
                assert!((out.accel_mg[2] - 850).abs() <= 1);
                assert!(out.gyro_mdps[1].abs() <= 5);
            }
        }
        sample.accel_mg[2] = 1400;
        sample.gyro_mdps[1] = -67000;
        sample.temp_centi_c = 2234;
        let out = filter.update(sample);
        assert!(out.accel_mg[2] > 1360 && out.gyro_mdps[1] < -62000);
        assert_eq!(out.temp_centi_c, 2234);
        assert_eq!(out.gyro_mdps[0], 0);
    }

    #[test]
    fn full_scale_reversal_and_slow_change_do_not_overflow_or_stick() {
        let mut axis = Axis::EMPTY;
        assert_eq!(axis.update(2_020_000, 180), 2_020_000);
        assert!(axis.update(-2_020_000, 180) < -1_750_000);
        for _ in 0..200 {
            axis.update(0, 180);
        }
        for _ in 0..60 {
            axis.update(-1, 180);
        }
        assert_eq!(axis.update(-1, 180), -1);
    }
}

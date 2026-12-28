//! Anti-jitter 200 Hz balance controller synchronized to DMP body-frame pose.
//!
//! Preserves the official 0327 body-frame DMP quaternion + calibrated gyro
//! phase alignment (no raw chip-frame register mixing, no extra software gyro
//! filter phase lag, and no zero-crossing deadzone gain spike) while fixing
//! the physical limit-cycle vibration sources on YB-BST01:
//! 1. High-stiffness upright PD (`Kp=165.0`, `Kd=0.215`) with gentle
//!    progressive stiffening on larger leans (`+2.8%/deg` up to `10°`).
//! 2. 8-substep linear interpolation of the 40 ms velocity/position PI output
//!    across every 5 ms tick, eliminating the 25 Hz square-wave torque hammer.
//! 3. Automatic single-encoder forward-dropout symmetry compensation + 3S
//!    battery voltage gain normalization (`11.35 V / V_bat`, clamped `±10%`).

use crate::stock::{Command, Gains, Pose};

/// Tuned default gains for SmoothLoop (`Kp=165.0`, `Kd=0.215`, `Vp=6.20`, `Vi=0.085`, `zero=0.00°`).
pub const SMOOTH_GAINS: [i16; 5] = [1650, 215, 620, 85, 0];

const NOMINAL_BATTERY_MV: f32 = 11_350.0;
const NONLINEAR_KP_PER_DEG: f32 = 0.028;
const NONLINEAR_CAP_DEG: f32 = 10.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct SmoothOutput {
    pub duties: [i16; 2],
    pub inhibited: bool,
}

#[derive(Default)]
pub struct SmoothLoop {
    count: u8,
    pulses_r: i32,
    pulses_l: i32,
    filtered: f32,
    position: f32,
    speed_prev: f32,
    speed_target: f32,
}

impl SmoothLoop {
    pub fn hold_here(&mut self, vp: f32) {
        self.position = 0.0;
        let v_term = self.filtered * vp;
        self.speed_prev = v_term;
        self.speed_target = v_term;
    }

    pub(crate) fn on_imu_dropout(&mut self) {
        self.reset_integrators();
    }

    pub(crate) fn on_transient_pause(&mut self) {}

    fn reset_integrators(&mut self) {
        self.count = 0;
        self.pulses_r = 0;
        self.pulses_l = 0;
        self.filtered = 0.0;
        self.position = 0.0;
        self.speed_prev = 0.0;
        self.speed_target = 0.0;
    }

    /// Execute one 5 ms (200 Hz) control step using pure DMP body-frame pose.
    /// `wheel_forward` carries `[m1_right, m2_left]` signed forward encoder counts.
    pub fn step(
        &mut self,
        pose: Pose,
        wheel_forward: [i16; 2],
        cmd: Command,
        gains: Gains,
        battery_mv: u16,
    ) -> SmoothOutput {
        let angle = pose.roll - gains.zero;
        let stopflag = angle.abs() > 50.0;
        let inhibited = !pose.valid() || pose.pitch.abs() > 10.0 || stopflag;

        if inhibited {
            self.reset_integrators();
            return SmoothOutput {
                duties: [0; 2],
                inhibited: true,
            };
        }

        // MPU6050 CONFIG=0x02 already applies a hardware 42 Hz DLPF before DMP
        // decimation; use DMP body-frame gyro_x directly with zero extra phase lag.
        let kp_eff = gains.kp * (1.0 + NONLINEAR_KP_PER_DEG * angle.abs().min(NONLINEAR_CAP_DEG));
        let angle_out = angle * kp_eff + f32::from(pose.gyro_x) * gains.kd;

        self.pulses_r += i32::from(wheel_forward[0]);
        self.pulses_l += i32::from(wheel_forward[1]);

        let frac = f32::from(self.count + 1) * 0.125;
        let speed_used = self.speed_prev + (self.speed_target - self.speed_prev) * frac;

        let mut common = angle_out + speed_used;
        if battery_mv >= 6500 {
            let v_scale = (NOMINAL_BATTERY_MV / f32::from(battery_mv)).clamp(0.90, 1.10);
            common *= v_scale;
        }

        let left = (common + cmd.direction).clamp(-1000.0, 1000.0) as i16;
        let right = (common - cmd.direction).clamp(-1000.0, 1000.0) as i16;

        self.count += 1;
        if self.count == 8 {
            self.count = 0;
            let pr = core::mem::take(&mut self.pulses_r);
            let pl = core::mem::take(&mut self.pulses_l);
            let max_abs = pr.abs().max(pl.abs());
            let min_abs = pr.abs().min(pl.abs());
            let sum = if cmd.direction.abs() < 1.0
                && pr * pl >= 0
                && max_abs >= 2
                && min_abs * 3 < max_abs
            {
                2 * if pr.abs() >= pl.abs() { pr } else { pl }
            } else {
                pr + pl
            };
            self.filtered = self.filtered * 0.7 + (sum as f32) * 0.3;
            self.position =
                (self.position + self.filtered + cmd.speed + cmd.sonar).clamp(-3000.0, 3000.0);
            self.speed_prev = self.speed_target;
            self.speed_target = self.filtered * gains.vp + self.position * gains.vi;
        }

        SmoothOutput {
            // Connector order: M1 (right wheel), M2 (left wheel).
            duties: [right, left],
            inhibited: false,
        }
    }
}

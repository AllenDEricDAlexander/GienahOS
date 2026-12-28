//! 200 Hz inner attitude PD + chassis-tilt-decoupled 200 Hz outer velocity PI
//! for the physical YB-BST01 vehicle.
//!
//! Why raw chassis-mounted encoders caused delayed collapse as shaking quieted:
//! 1. On YB-BST01, the GB37 motor housings tilt with the chassis while the
//!    shafts roll with the wheels, so the quadrature encoders measure relative
//!    angle `Δenc = Δx/R - Δθ_body` rather than pure ground translation `Δx/R`.
//!    When initial kinetic dither dies down and the wheels enter static
//!    stiction (`Δx = 0`), a small forward body lean `Δθ > 0` produces negative
//!    encoder counts (`-7.33 counts/deg`), causing a naive velocity loop to
//!    push backward against `AngleControl` right at standstill.
//! 2. Adding `CHASSIS_TILT_COUNTS_PER_DEG * Δθ_40ms` (`2 * 1320 / 360°`) cancels
//!    the body-tilt term so the outer loop sees pure ground axle translation
//!    while avoiding 40 ms ZOH staircase kicks that excite 12.5 Hz resonance.
//! 3. Degraded single-wheel Hall-B symmetry (`2 * healthy_wheel`) is latched on
//!    the positive activity envelope so velocity gain never drops by 50% as
//!    movement settles to zero, with `±4800` position range (`±2.5°` CG trim).

use crate::stock::{Command, Gains, Pose};

/// 200 Hz upright PD + chassis-tilt-decoupled velocity PI gains
/// (`Kp=191.3`, `Kd=0.185` phase-matched to 100 Hz DMP hold, `Vp=7.00`, `Vi=0.100`).
pub const SMOOTH_GAINS: [i16; 5] = [1913, 185, 700, 100, 0];

const NOMINAL_BATTERY_MV: f32 = 11_350.0;
const POSITION_LIMIT: f32 = 4_800.0;
/// Two-wheel quadrature counts per degree of chassis pitch/roll (`2 * 1320 / 360°`).
const CHASSIS_TILT_COUNTS_PER_DEG: f32 = 2.0 * 1320.0 / 360.0;
/// 200 Hz IIR alpha matching official `0.7` retention over 8 ticks (`(1 - 0.0436)^8 ≈ 0.70`).
const SPEED_LPF_ALPHA_5MS: f32 = 0.0436;
/// Per-5ms integration scale matching once-per-40ms integration (`1 / 8`).
const INTEGRATOR_SCALE_5MS: f32 = 0.125;
const PICKUP_SPIN_COUNTS: i32 = 180;
const PICKUP_CONFIRM_TICKS: u8 = 16;
const PICKUP_SETTLE_TICKS: u8 = 30;
const REENGAGE_RAMP_TICKS: u8 = 20;
const MAX_DIR_STEP: f32 = 25.0;
const MAX_SPEED_STEP: f32 = 60.0;

#[inline(never)]
fn slew(current: f32, target: f32, max_step: f32) -> f32 {
    let diff = target - current;
    if diff > max_step {
        current + max_step
    } else if diff < -max_step {
        current - max_step
    } else {
        target
    }
}

#[inline(never)]
fn clamp_sym(val: f32, limit: f32) -> f32 {
    if val > limit {
        limit
    } else if val < -limit {
        -limit
    } else {
        val
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SmoothOutput {
    pub duties: [i16; 2],
    pub inhibited: bool,
}

#[derive(Default)]
pub struct SmoothLoop {
    win_idx: u8,
    win_buf: [[i16; 2]; 8],
    win_r: i32,
    win_l: i32,
    roll_hist: [f32; 8],
    roll_seeded: bool,
    act_r: f32,
    act_l: f32,
    degraded_wheel: Option<u8>,
    filtered: f32,
    position: f32,
    speed_ramped: f32,
    dir_ramped: f32,
    releasing_position: bool,
    pickup_spin: u8,
    pickup_settle: u8,
    pickup_standby: bool,
    was_inhibited: bool,
    ramp_ticks: u8,
    prev_duties: [i16; 2],
}

impl SmoothLoop {
    pub fn hold_here(&mut self, _vp: f32) {
        self.releasing_position = true;
        self.speed_ramped = 0.0;
    }

    pub(crate) fn on_imu_dropout(&mut self) {
        self.prev_duties = [0; 2];
    }

    pub(crate) fn on_transient_pause(&mut self) {
        self.prev_duties = [0; 2];
    }

    fn enter_inhibited(&mut self) -> SmoothOutput {
        self.reset_integrators();
        self.was_inhibited = true;
        self.ramp_ticks = 0;
        SmoothOutput {
            duties: [0; 2],
            inhibited: true,
        }
    }

    fn reset_integrators(&mut self) {
        self.win_idx = 0;
        self.win_buf = [[0; 2]; 8];
        self.win_r = 0;
        self.win_l = 0;
        self.roll_hist = [0.0; 8];
        self.roll_seeded = false;
        self.act_r = 0.0;
        self.act_l = 0.0;
        self.filtered = 0.0;
        self.position = 0.0;
        self.speed_ramped = 0.0;
        self.dir_ramped = 0.0;
        self.releasing_position = false;
        self.pickup_spin = 0;
        self.prev_duties = [0; 2];
    }

    /// Execute one 5 ms (200 Hz) control step using pure DMP body-frame pose.
    /// `wheel_forward` carries `[m1_right, m2_left]` signed forward encoder counts.
    #[inline(never)]
    pub fn step(
        &mut self,
        pose: Pose,
        wheel_forward: [i16; 2],
        cmd: Command,
        gains: Gains,
        battery_mv: u16,
    ) -> SmoothOutput {
        let angle = pose.roll - gains.zero;
        if !pose.valid() || pose.pitch.abs() > 10.0 || angle.abs() > 50.0 {
            self.pickup_settle = 0;
            return self.enter_inhibited();
        }

        if self.pickup_standby {
            let quiet_wheels = wheel_forward[0].abs() <= 2 && wheel_forward[1].abs() <= 2;
            let near_upright =
                angle.abs() <= 8.0 && pose.pitch.abs() <= 8.0 && pose.gyro_x.unsigned_abs() <= 500;
            if quiet_wheels && near_upright {
                self.pickup_settle = self.pickup_settle.saturating_add(1);
                if self.pickup_settle >= PICKUP_SETTLE_TICKS {
                    self.pickup_standby = false;
                    self.pickup_settle = 0;
                }
            } else {
                self.pickup_settle = 0;
            }
            if self.pickup_standby {
                return self.enter_inhibited();
            }
        }

        if self.was_inhibited {
            self.was_inhibited = false;
            self.ramp_ticks = REENGAGE_RAMP_TICKS;
        }

        if !self.roll_seeded {
            self.roll_hist = [angle; 8];
            self.roll_seeded = true;
        }
        let idx = usize::from(self.win_idx);
        let old_angle = self.roll_hist[idx];
        self.roll_hist[idx] = angle;
        let d_angle_40ms = angle - old_angle;

        let old_enc = self.win_buf[idx];
        self.win_r += i32::from(wheel_forward[0]) - i32::from(old_enc[0]);
        self.win_l += i32::from(wheel_forward[1]) - i32::from(old_enc[1]);
        self.win_buf[idx] = wheel_forward;
        self.win_idx = (self.win_idx + 1) & 7;

        let dominant_win = if self.win_r.abs() >= self.win_l.abs() {
            self.win_r
        } else {
            self.win_l
        };
        let max_abs = dominant_win.abs();
        let same_side_or_zero = angle.abs() < 0.25
            || (angle >= 1.5 && dominant_win > 0)
            || (angle <= -1.5 && dominant_win < 0);
        let not_pitching_back = dominant_win.signum() * i32::from(pose.gyro_x) > -100
            && pose.gyro_x.unsigned_abs() < 250;
        if max_abs >= PICKUP_SPIN_COUNTS && same_side_or_zero && not_pitching_back {
            self.pickup_spin = self.pickup_spin.saturating_add(1);
            if self.pickup_spin >= PICKUP_CONFIRM_TICKS {
                self.pickup_standby = true;
                self.pickup_settle = 0;
                return self.enter_inhibited();
            }
        } else {
            self.pickup_spin = 0;
        }

        if cmd.speed != 0.0 {
            self.releasing_position = false;
        }
        self.speed_ramped = slew(self.speed_ramped, cmd.speed, MAX_SPEED_STEP);
        self.dir_ramped = slew(self.dir_ramped, cmd.direction, MAX_DIR_STEP);

        self.act_r = self.act_r * 0.96 + f32::from(wheel_forward[0].abs());
        self.act_l = self.act_l * 0.96 + f32::from(wheel_forward[1].abs());
        if self.dir_ramped.abs() < 1.0 {
            if self.act_l >= 18.0 && self.act_r < self.act_l * 0.78 {
                self.degraded_wheel = Some(0);
            } else if self.act_r >= 18.0 && self.act_l < self.act_r * 0.78 {
                self.degraded_wheel = Some(1);
            } else if self.act_l >= 25.0
                && self.act_r >= 25.0
                && self.act_r.min(self.act_l) >= self.act_r.max(self.act_l) * 0.88
            {
                self.degraded_wheel = None;
            }
        }

        let raw_sum = if self.dir_ramped.abs() < 1.0 {
            match self.degraded_wheel {
                Some(0) => 2 * self.win_l,
                Some(1) => 2 * self.win_r,
                _ => self.win_r + self.win_l,
            }
        } else {
            self.win_r + self.win_l
        };
        let ground_sum = (raw_sum as f32) + CHASSIS_TILT_COUNTS_PER_DEG * d_angle_40ms;
        self.filtered =
            self.filtered * (1.0 - SPEED_LPF_ALPHA_5MS) + ground_sum * SPEED_LPF_ALPHA_5MS;
        if self.releasing_position {
            self.position *= 0.94;
            if self.position.abs() < 0.5 {
                self.position = 0.0;
                self.releasing_position = false;
            }
        }
        self.position = clamp_sym(
            self.position + (self.filtered + self.speed_ramped + cmd.sonar) * INTEGRATOR_SCALE_5MS,
            POSITION_LIMIT,
        );

        let angle_out = angle * gains.kp + f32::from(pose.gyro_x) * gains.kd;
        let speed_used = self.filtered * gains.vp + self.position * gains.vi;
        let mut common = angle_out + speed_used;
        if battery_mv >= 6500 {
            let raw_scale = NOMINAL_BATTERY_MV / f32::from(battery_mv);
            let v_scale = if raw_scale < 0.90 {
                0.90
            } else if raw_scale > 1.10 {
                1.10
            } else {
                raw_scale
            };
            common *= v_scale;
        }

        let mut left = clamp_sym(common + self.dir_ramped, 1000.0) as i32;
        let mut right = clamp_sym(common - self.dir_ramped, 1000.0) as i32;
        if self.ramp_ticks > 0 {
            let num = 19 + 3 * i32::from(REENGAGE_RAMP_TICKS - self.ramp_ticks);
            left = left * num / 76;
            right = right * num / 76;
            self.ramp_ticks -= 1;
        }

        let mut duties = [right as i16, left as i16];
        for i in 0..2 {
            let mut duty = duties[i];
            let prev = self.prev_duties[i];
            if duty.abs() <= 1 || (duty.abs() <= 2 && prev != 0 && duty.signum() != prev.signum()) {
                duty = 0;
            }
            self.prev_duties[i] = duty;
            duties[i] = duty;
        }

        SmoothOutput {
            // Connector order: M1 (right wheel), M2 (left wheel).
            duties,
            inhibited: false,
        }
    }
}

//! 200 Hz phase-lead inner attitude controller + 20 ms low-lag outer velocity
//! PI for the physical YB-BST01 vehicle.
//!
//! Calibrated against nonlinear hardware plant & Flight telemetry on YB-BST01:
//! 1. `Kp=191.3, Kd=0.220` with 200 Hz inter-sample gyro roll prediction,
//!    clamped 100 Hz DMP angular-acceleration lead (`+0.055`), and passive
//!    high-pass rate lead (`-0.095 * gyro_low`) boosts phase margin across
//!    gearbox backlash and 100 Hz DMP FIFO sample-and-hold delay while keeping
//!    DC static stiffness at exact `191.3`.
//! 2. Dual-tap 8-slot encoder ring buffer tracks both a 4-tick (`20 ms * 2`)
//!    low-lag velocity window (`Vp=6.80, Vi=0.115`) and an 8-tick (`40 ms`)
//!    unloaded free-spin pickup window, with latched single-wheel Hall-B
//!    symmetry reconstruction.
//! 3. Pure axle-space `±4500` position integral (`±517.5‰` = `±2.7°`) holds
//!    residual static CG offsets without shifting the attitude setpoint, and
//!    `hold_here` bleeds dynamic drive windup back toward `pos_dc` in a
//!    strictly bounded 36-tick (180 ms) window.

use crate::stock::{Command, Gains, Pose};

/// 200 Hz phase-lead attitude + 20 ms outer velocity PI gains
/// (`Kp=191.3`, `Kd=0.220`, `Vp=6.80`, `Vi=0.115`, `zero=0.00°`).
pub const SMOOTH_GAINS: [i16; 5] = [1913, 220, 680, 115, 0];

const NOMINAL_BATTERY_MV: f32 = 11_350.0;
const POSITION_LIMIT: f32 = 4_500.0;
const DRIVE_POSITION_LIMIT: f32 = 2_600.0;
const MAX_DRIVE_VEL: f32 = 135.0;
const MAX_DRIVE_DIR: f32 = 320.0;
const MAX_ARC_DIR: f32 = 190.0;
const SPEED_LPF_ALPHA_5MS: f32 = 0.048;
/// Per-5ms integration scale matching once-per-40ms integration (`1 / 8`).
const INTEGRATOR_SCALE_5MS: f32 = 0.125;
const GYRO_LOW_ALPHA_5MS: f32 = 0.075;
const GYRO_LOW_SUB_GAIN: f32 = 0.095;
const GYRO_ACC_GAIN: f32 = 0.055;
const GYRO_ACC_CAP: f32 = 260.0;
const RELEASE_BLEED_TICKS: u8 = 36;
const PICKUP_SPIN_COUNTS: i32 = 180;
const DRIVE_PICKUP_SPIN_COUNTS: i32 = 360;
const PICKUP_CONFIRM_TICKS: u8 = 16;
const PICKUP_SETTLE_TICKS: u8 = 30;
const REENGAGE_RAMP_TICKS: u8 = 20;
const MAX_DIR_STEP: f32 = 25.0;
const MAX_VEL_ACCEL: f32 = 3.5;
const MAX_VEL_DECEL: f32 = 3.0;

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
    vel_r: i32,
    vel_l: i32,
    fwd_r: f32,
    fwd_l: f32,
    rev_r: f32,
    rev_l: f32,
    degraded_wheel: Option<u8>,
    prev_roll: Option<f32>,
    prev_gyro_x: Option<i16>,
    gyro_acc_f: f32,
    gyro_low: f32,
    filtered: f32,
    position: f32,
    pos_dc: f32,
    speed_ramped: f32,
    dir_ramped: f32,
    heading_int: f32,
    release_ticks: u8,
    pickup_spin: u8,
    pickup_settle: u8,
    pickup_standby: bool,
    was_inhibited: bool,
    ramp_ticks: u8,
    prev_duties: [i16; 2],
}

impl SmoothLoop {
    #[cfg(test)]
    pub(crate) fn degraded_wheel(&self) -> Option<u8> {
        self.degraded_wheel
    }

    #[cfg(test)]
    pub(crate) fn release_ticks(&self) -> u8 {
        self.release_ticks
    }

    pub fn hold_here(&mut self, _vp: f32) {
        self.release_ticks = RELEASE_BLEED_TICKS;
    }

    pub(crate) fn on_imu_dropout(&mut self) {
        self.prev_duties = [0; 2];
    }

    pub(crate) fn on_transient_pause(&mut self) {
        self.prev_duties = [0; 2];
    }

    pub(crate) fn prepare_reengage(&mut self) {
        self.reset_integrators();
        self.pickup_standby = false;
        self.pickup_settle = 0;
        self.was_inhibited = true;
        self.ramp_ticks = 0;
    }

    pub(crate) fn current_trim(&self) -> f32 {
        0.0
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
        self.vel_r = 0;
        self.vel_l = 0;
        self.fwd_r = 0.0;
        self.fwd_l = 0.0;
        self.rev_r = 0.0;
        self.rev_l = 0.0;
        self.prev_roll = None;
        self.prev_gyro_x = None;
        self.gyro_acc_f = 0.0;
        self.gyro_low = 0.0;
        self.filtered = 0.0;
        self.position = 0.0;
        self.pos_dc = 0.0;
        self.speed_ramped = 0.0;
        self.dir_ramped = 0.0;
        self.heading_int = 0.0;
        self.release_ticks = 0;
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
        self.step_dmp_with_yaw(pose, 0, wheel_forward, cmd, gains, battery_mv, true)
    }

    /// Execute one 5 ms (200 Hz) control step with DMP Z-axis yaw rate (`16.4 LSB/(°/s)`,
    /// `+Z` pointing up so counter-clockwise / leftward veer gives `gyro_z > 0`).
    #[inline(never)]
    pub fn step_with_yaw(
        &mut self,
        pose: Pose,
        gyro_z: i16,
        wheel_forward: [i16; 2],
        cmd: Command,
        gains: Gains,
        battery_mv: u16,
    ) -> SmoothOutput {
        self.step_dmp_with_yaw(pose, gyro_z, wheel_forward, cmd, gains, battery_mv, true)
    }

    /// Execute one 5 ms (200 Hz) control step with explicit 100 Hz DMP packet
    /// freshness so held inter-sample ticks predict roll forward via `gyro_x`
    /// without differentiating zero-order-held gyro repeats.
    #[inline(never)]
    pub fn step_dmp_with_yaw(
        &mut self,
        pose: Pose,
        gyro_z: i16,
        wheel_forward: [i16; 2],
        cmd: Command,
        gains: Gains,
        battery_mv: u16,
        fresh_dmp: bool,
    ) -> SmoothOutput {
        let raw_angle = pose.roll - gains.zero;
        if !pose.valid() || pose.pitch.abs() > 10.0 || raw_angle.abs() > 50.0 {
            self.pickup_standby = false;
            self.pickup_settle = 0;
            return self.enter_inhibited();
        }

        if self.pickup_standby {
            let quiet_wheels = wheel_forward[0].abs() <= 2 && wheel_forward[1].abs() <= 2;
            let near_upright = raw_angle.abs() <= 8.0
                && pose.pitch.abs() <= 8.0
                && pose.gyro_x.unsigned_abs() <= 500;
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

        let eff_roll = if !fresh_dmp && self.prev_roll.is_some() {
            raw_angle + (f32::from(pose.gyro_x) / 16.4) * 0.005
        } else {
            raw_angle
        };
        self.prev_roll = Some(raw_angle);
        let angle = eff_roll;

        let raw_d_gyro = match self.prev_gyro_x {
            None => {
                self.prev_gyro_x = Some(pose.gyro_x);
                0.0
            }
            Some(prev_gx) if fresh_dmp || pose.gyro_x != prev_gx => {
                self.prev_gyro_x = Some(pose.gyro_x);
                clamp_sym(f32::from(pose.gyro_x) - f32::from(prev_gx), GYRO_ACC_CAP)
            }
            Some(_) => self.gyro_acc_f * 0.70,
        };
        self.gyro_acc_f = self.gyro_acc_f * 0.60 + raw_d_gyro * 0.40;
        self.gyro_low = self.gyro_low * (1.0 - GYRO_LOW_ALPHA_5MS)
            + f32::from(pose.gyro_x) * GYRO_LOW_ALPHA_5MS;

        let idx = usize::from(self.win_idx);
        let old_8 = self.win_buf[idx];
        let old_4 = self.win_buf[(idx + 4) & 7];
        self.win_r += i32::from(wheel_forward[0]) - i32::from(old_8[0]);
        self.win_l += i32::from(wheel_forward[1]) - i32::from(old_8[1]);
        self.vel_r += i32::from(wheel_forward[0]) - i32::from(old_4[0]);
        self.vel_l += i32::from(wheel_forward[1]) - i32::from(old_4[1]);
        self.win_buf[idx] = wheel_forward;
        self.win_idx = (self.win_idx + 1) & 7;

        let target_vel = clamp_sym(cmd.speed * 0.35, MAX_DRIVE_VEL);
        let dir_cap = if target_vel.abs() > 1.0 {
            MAX_ARC_DIR
        } else {
            MAX_DRIVE_DIR
        };
        let target_dir = clamp_sym(cmd.direction, dir_cap);
        if target_vel != 0.0 {
            self.release_ticks = 0;
        }
        let vel_step = if target_vel != 0.0 {
            MAX_VEL_ACCEL
        } else {
            MAX_VEL_DECEL
        };
        self.speed_ramped = slew(self.speed_ramped, target_vel, vel_step);
        self.dir_ramped = slew(self.dir_ramped, target_dir, MAX_DIR_STEP);
        let active_drive = target_vel.abs() > 0.5 || self.speed_ramped.abs() > 1.0;

        let dominant_win = if self.win_r.abs() >= self.win_l.abs() {
            self.win_r
        } else {
            self.win_l
        };
        let max_abs = dominant_win.abs();
        let spin_limit = if active_drive {
            DRIVE_PICKUP_SPIN_COUNTS
        } else {
            PICKUP_SPIN_COUNTS
        };
        let same_side_or_zero = angle.abs() < 0.25
            || (angle >= 1.5 && dominant_win > 0)
            || (angle <= -1.5 && dominant_win < 0);
        let not_pitching_back = dominant_win.signum() * i32::from(pose.gyro_x) > -100
            && pose.gyro_x.unsigned_abs() < 250;
        if max_abs >= spin_limit && same_side_or_zero && not_pitching_back {
            self.pickup_spin = self.pickup_spin.saturating_add(1);
            if self.pickup_spin >= PICKUP_CONFIRM_TICKS {
                self.pickup_standby = true;
                self.pickup_settle = 0;
                return self.enter_inhibited();
            }
        } else {
            self.pickup_spin = 0;
        }

        // Track forward and reverse Hall pulse envelopes separately during
        // straight-line balance so a wheel that drops forward edges (+5/+84)
        // while retaining reverse edges (-72/-88) stays latched across reverse
        // swings instead of rectifying micro-oscillations into one-way drift.
        if self.dir_ramped.abs() < 5.0 {
            if wheel_forward[0] > 0 || wheel_forward[1] > 0 {
                self.fwd_r = self.fwd_r * 0.96 + f32::from(wheel_forward[0].max(0));
                self.fwd_l = self.fwd_l * 0.96 + f32::from(wheel_forward[1].max(0));
            }
            if wheel_forward[0] < 0 || wheel_forward[1] < 0 {
                let neg_r = (-i32::from(wheel_forward[0])).max(0) as u16;
                let neg_l = (-i32::from(wheel_forward[1])).max(0) as u16;
                self.rev_r = self.rev_r * 0.96 + f32::from(neg_r);
                self.rev_l = self.rev_l * 0.96 + f32::from(neg_l);
            }
            let r_drop = (self.fwd_l >= 18.0 && self.fwd_r < self.fwd_l * 0.72)
                || (self.rev_l >= 18.0 && self.rev_r < self.rev_l * 0.72);
            let l_drop = (self.fwd_r >= 18.0 && self.fwd_l < self.fwd_r * 0.72)
                || (self.rev_r >= 18.0 && self.rev_l < self.rev_r * 0.72);
            if r_drop && !l_drop {
                self.degraded_wheel = Some(0);
            } else if l_drop && !r_drop {
                self.degraded_wheel = Some(1);
            } else if self.fwd_l >= 25.0
                && self.fwd_r >= 25.0
                && self.rev_l >= 25.0
                && self.rev_r >= 25.0
                && self.fwd_r.min(self.fwd_l) >= self.fwd_r.max(self.fwd_l) * 0.88
                && self.rev_r.min(self.rev_l) >= self.rev_r.max(self.rev_l) * 0.88
            {
                self.degraded_wheel = None;
            }
        }

        // Reconstruct true center-of-axle longitudinal wheel sum over a 20 ms
        // (4-tick) low-lag window scaled ×2 to match 40 ms pulse units.
        let diff_est = (0.36 * self.dir_ramped) as i32;
        let raw_sum = match self.degraded_wheel {
            Some(0) => 4 * self.vel_l - diff_est,
            Some(1) => 4 * self.vel_r + diff_est,
            _ => 2 * (self.vel_r + self.vel_l),
        };
        self.filtered =
            self.filtered * (1.0 - SPEED_LPF_ALPHA_5MS) + (raw_sum as f32) * SPEED_LPF_ALPHA_5MS;
        if !active_drive && self.release_ticks == 0 && self.filtered.abs() < 25.0 {
            self.pos_dc = self.pos_dc * 0.985 + self.position * 0.015;
        }
        if self.release_ticks > 0 {
            self.position = self.pos_dc + (self.position - self.pos_dc) * 0.92;
            self.release_ticks -= 1;
        }
        if !active_drive && self.dir_ramped.abs() >= 10.0 {
            self.position = self.pos_dc + (self.position - self.pos_dc) * 0.99;
        }
        let pos_limit = if active_drive {
            DRIVE_POSITION_LIMIT
        } else {
            POSITION_LIMIT
        };
        let speed_err = self.filtered - self.speed_ramped;
        self.position = clamp_sym(
            self.position + (speed_err + cmd.sonar) * INTEGRATOR_SCALE_5MS,
            pos_limit,
        );

        let kd_scale = if gains.kd > 0.0 { gains.kd / 0.220 } else { 0.0 };
        let d_term = f32::from(pose.gyro_x) * gains.kd
            + (self.gyro_acc_f * GYRO_ACC_GAIN - self.gyro_low * GYRO_LOW_SUB_GAIN) * kd_scale;
        let angle_out = eff_roll * gains.kp + d_term;
        let speed_used =
            (self.filtered - 0.85 * self.speed_ramped) * gains.vp + self.position * gains.vi;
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

        // Straight-line yaw-rate & heading lock using DMP calibrated Z gyro:
        // counteracts left/right motor friction asymmetry during forward/backward
        // straight-line driving while staying zeroed during commanded turns.
        let yaw_hold = if target_dir == 0.0 && self.dir_ramped.abs() < 2.0 {
            let gz = if gyro_z.unsigned_abs() <= 10 {
                0
            } else {
                gyro_z
            };
            if active_drive {
                let d_deg = (f32::from(gz) / 16.4) * 0.005;
                self.heading_int = clamp_sym(self.heading_int + d_deg, 25.0);
                clamp_sym(f32::from(gz) * 0.075 + self.heading_int * 14.0, 120.0)
            } else {
                self.heading_int *= 0.90;
                clamp_sym(f32::from(gz) * 0.045, 45.0)
            }
        } else {
            self.heading_int = 0.0;
            0.0
        };
        let dir_eff = self.dir_ramped + yaw_hold;

        let mut left = clamp_sym(common + dir_eff, 1000.0) as i32;
        let mut right = clamp_sym(common - dir_eff, 1000.0) as i32;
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

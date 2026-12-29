//! 200 Hz inner attitude PD + 200 Hz sliding-window outer velocity PI for the
//! physical YB-BST01 vehicle.
//!
//! Calibrated against live Flight black-box telemetry on YB-BST01:
//! 1. `Kp=191.3, Kd=0.185` preserves full official upright stiffness while
//!    matching phase margin to the 100 Hz DMP FIFO sample-and-hold cadence.
//! 2. Latched single-wheel Hall-B symmetry (`2 * healthy_wheel`) eliminates
//!    forward DC rectification when M1 drops forward pulses (`5/84` forward vs
//!    `-72/-88` reverse), while `Vp=5.80, Vi=0.095` scales velocity damping to
//!    the reconstructed symmetric two-wheel pulse amplitude so hand-release
//!    does not overshoot into ±1000‰ plug-braking oscillations.
//! 3. `±6800` position integrator range (`±646‰` = `±3.38°`) holds uneven
//!    chassis/battery center-of-gravity offsets continuously in place.

use crate::stock::{Command, Gains, Pose};

/// 200 Hz upright PD + symmetric outer velocity PI gains
/// (`Kp=191.3`, `Kd=0.185`, `Vp=5.80`, `Vi=0.095`, `zero=0.00°`).
pub const SMOOTH_GAINS: [i16; 5] = [1913, 185, 580, 95, 0];

const NOMINAL_BATTERY_MV: f32 = 11_350.0;
const POSITION_LIMIT: f32 = 4_800.0;
const DRIVE_POSITION_LIMIT: f32 = 2_800.0;
const MAX_DRIVE_VEL: f32 = 135.0;
const MAX_DRIVE_DIR: f32 = 320.0;
const MAX_ARC_DIR: f32 = 190.0;
/// 200 Hz IIR alpha matching official `0.7` retention over 8 ticks (`(1 - 0.0436)^8 ≈ 0.70`).
const SPEED_LPF_ALPHA_5MS: f32 = 0.0436;
/// Per-5ms integration scale matching once-per-40ms integration (`1 / 8`).
const INTEGRATOR_SCALE_5MS: f32 = 0.125;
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
    fwd_r: f32,
    fwd_l: f32,
    rev_r: f32,
    rev_l: f32,
    degraded_wheel: Option<u8>,
    filtered: f32,
    position: f32,
    cg_trim: f32,
    avg_common: f32,
    avg_speed: f32,
    quiet_ticks: u8,
    sprint_cooldown: u16,
    speed_ramped: f32,
    dir_ramped: f32,
    heading_int: f32,
    releasing_position: bool,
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
    pub(crate) fn cg_trim(&self) -> f32 {
        self.cg_trim
    }

    pub fn hold_here(&mut self, _vp: f32) {
        self.releasing_position = true;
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
        self.cg_trim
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
        self.fwd_r = 0.0;
        self.fwd_l = 0.0;
        self.rev_r = 0.0;
        self.rev_l = 0.0;
        self.filtered = 0.0;
        self.position = 0.0;
        self.avg_common = 0.0;
        self.avg_speed = 0.0;
        self.quiet_ticks = 0;
        self.sprint_cooldown = 0;
        self.speed_ramped = 0.0;
        self.dir_ramped = 0.0;
        self.heading_int = 0.0;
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
        self.step_with_yaw(pose, 0, wheel_forward, cmd, gains, battery_mv)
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
        let raw_angle = pose.roll - gains.zero;
        if !pose.valid() || pose.pitch.abs() > 10.0 || raw_angle.abs() > 50.0 {
            self.pickup_standby = false;
            self.pickup_settle = 0;
            return self.enter_inhibited();
        }
        let mut angle = raw_angle - self.cg_trim;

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

        let idx = usize::from(self.win_idx);
        let old_enc = self.win_buf[idx];
        self.win_r += i32::from(wheel_forward[0]) - i32::from(old_enc[0]);
        self.win_l += i32::from(wheel_forward[1]) - i32::from(old_enc[1]);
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
            self.releasing_position = false;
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

        // Reconstruct true center-of-axle longitudinal wheel sum even during
        // differential steering: left = common + dir_ramped, right = common - dir_ramped,
        // so (win_l - win_r_true) ≈ 0.36 * dir_ramped.
        let diff_est = (0.36 * self.dir_ramped) as i32;
        let raw_sum = match self.degraded_wheel {
            Some(0) => 2 * self.win_l - diff_est,
            Some(1) => 2 * self.win_r + diff_est,
            _ => self.win_r + self.win_l,
        };
        self.filtered =
            self.filtered * (1.0 - SPEED_LPF_ALPHA_5MS) + (raw_sum as f32) * SPEED_LPF_ALPHA_5MS;
        if self.releasing_position {
            self.position *= 0.92;
            if self.position.abs() < 0.5 && self.speed_ramped.abs() < 0.5 {
                self.position = 0.0;
                self.releasing_position = false;
            }
        }
        if !active_drive && self.dir_ramped.abs() >= 10.0 {
            self.position *= 0.99;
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

        if angle.abs() > 9.5 || (!active_drive && self.filtered.abs() > 235.0) {
            self.sprint_cooldown = 500;
        } else if self.sprint_cooldown > 0 {
            self.sprint_cooldown -= 1;
        }

        let mut angle_out = angle * gains.kp + f32::from(pose.gyro_x) * gains.kd;
        let speed_used =
            (self.filtered - 0.85 * self.speed_ramped) * gains.vp + self.position * gains.vi;
        let mut common = angle_out + speed_used;
        self.avg_common = self.avg_common * 0.90 + common * 0.10;
        self.avg_speed = self.avg_speed * 0.90 + self.filtered * 0.10;

        // Active CG equilibrium & anti-walk auto-trim: whenever uncommanded
        // and displaced from origin with angle opposing position, trim toward
        // the true gravitational equilibrium both when hovering displaced AND
        // when residual CG tilt (>3.4°) would otherwise cause steady walking.
        let pos_sign = if self.position >= 0.0 { 1.0 } else { -1.0 };
        let not_returning = pos_sign * self.avg_speed >= -8.0;
        let not_hand_held = self.position.abs() >= 450.0 || self.avg_common.abs() <= 130.0;
        let can_trim = self.sprint_cooldown == 0
            && !active_drive
            && cmd.sonar == 0.0
            && self.dir_ramped.abs() < 1.0
            && !self.releasing_position
            && raw_angle.abs() <= 12.0
            && self.position.abs() >= 220.0
            && angle * self.position < 0.0
            && not_returning
            && not_hand_held;
        if can_trim {
            if self.quiet_ticks < 40 {
                self.quiet_ticks += 1;
            }
            if self.quiet_ticks >= 8 {
                let step_deg = clamp_sym(angle * 0.009, 0.012);
                self.cg_trim = clamp_sym(self.cg_trim + step_deg, 9.5);
                angle = raw_angle - self.cg_trim;
                angle_out = angle * gains.kp + f32::from(pose.gyro_x) * gains.kd;
                common = angle_out + speed_used;
            }
        } else if self.quiet_ticks > 0 {
            self.quiet_ticks -= 1;
        }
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

//! Anti-jitter 200 Hz balance controller synchronized to DMP body-frame pose.
//!
//! Preserves the official 0327 body-frame DMP quaternion + calibrated gyro
//! phase alignment (no raw chip-frame register mixing, no extra software gyro
//! filter phase lag, and no zero-crossing deadzone gain spike) while fixing
//! the physical limit-cycle vibration sources on YB-BST01:
//! 1. Phase-margin-matched upright PD (`Kp=176.0`, `Kd=0.180`) with zero
//!    nonlinear large-angle gain inflation, preventing 10 Hz D-term delay
//!    limit-cycle shaking across asynchronous 100 Hz DMP packet phases.
//! 2. Zero-lag 200 Hz 8-tick sliding-window velocity/position PI (`Vp=6.20`,
//!    `Vi=0.085`) with bumpless exponential decay on stop/release and slew limiting.
//! 3. Per-wheel quadrature health tracking for asymmetric Hall-B dropout + 3S
//!    battery voltage gain normalization (`11.35 V / V_bat`, clamped `±10%`).

use crate::stock::{Command, Gains, Pose};

/// Phase-margin-matched 200 Hz default gains for SmoothLoop (`Kp=176.0`, `Kd=0.180`, `Vp=6.20`, `Vi=0.085`, `zero=0.00°`).
pub const SMOOTH_GAINS: [i16; 5] = [1760, 180, 620, 85, 0];

const NOMINAL_BATTERY_MV: f32 = 11_350.0;
const NONLINEAR_KP_PER_DEG: f32 = 0.0;
const NONLINEAR_CAP_DEG: f32 = 10.0;
const PICKUP_SPIN_COUNTS: i32 = 160;
const PICKUP_CONFIRM_TICKS: u8 = 24;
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
    ring_r: [i16; 8],
    ring_l: [i16; 8],
    ring_idx: u8,
    win_r: i32,
    win_l: i32,
    ticks_seen: u8,
    prev_wheel: [i16; 2],
    act_r: f32,
    act_l: f32,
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
        self.ring_r = [0; 8];
        self.ring_l = [0; 8];
        self.ring_idx = 0;
        self.win_r = 0;
        self.win_l = 0;
        self.ticks_seen = 0;
        self.prev_wheel = [0; 2];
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

        let idx = usize::from(self.ring_idx & 7);
        self.win_r += i32::from(wheel_forward[0]) - i32::from(self.ring_r[idx]);
        self.win_l += i32::from(wheel_forward[1]) - i32::from(self.ring_l[idx]);
        self.ring_r[idx] = wheel_forward[0];
        self.ring_l[idx] = wheel_forward[1];
        self.ring_idx = (self.ring_idx + 1) & 7;
        self.ticks_seen = self.ticks_seen.saturating_add(1).min(8);

        let dominant_win = if self.win_r.abs() >= self.win_l.abs() {
            self.win_r
        } else {
            self.win_l
        };
        let max_abs = dominant_win.abs();
        let same_side_or_zero = angle.abs() < 0.25
            || (angle >= 1.5 && dominant_win > 0)
            || (angle <= -1.5 && dominant_win < 0);
        let not_pitching_back = dominant_win.signum() * i32::from(pose.gyro_x) > -150
            && pose.gyro_x.unsigned_abs() < 650;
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

        if self.was_inhibited {
            self.was_inhibited = false;
            self.ramp_ticks = REENGAGE_RAMP_TICKS;
        }

        if cmd.speed != 0.0 {
            self.releasing_position = false;
        }
        self.speed_ramped = slew(self.speed_ramped, cmd.speed, MAX_SPEED_STEP);
        self.dir_ramped = slew(self.dir_ramped, cmd.direction, MAX_DIR_STEP);

        let pair_r = (i32::from(wheel_forward[0]) + i32::from(self.prev_wheel[0])).abs() as f32;
        let pair_l = (i32::from(wheel_forward[1]) + i32::from(self.prev_wheel[1])).abs() as f32;
        self.prev_wheel = wheel_forward;
        if self.dir_ramped.abs() < 1.0 {
            self.act_r = self.act_r * 0.96 + pair_r;
            self.act_l = self.act_l * 0.96 + pair_l;
        }
        // Track per-wheel quadrature health via leaky 2-tick pair activity so a
        // degraded Hall channel (e.g. -1..0 chatter forward, 75% counts reverse)
        // stays locked to 2 * healthy_wheel across full oscillation cycles
        // (including zero-crossings), eliminating rectified position drift while
        // preserving <=2-count gear backlash and healthy dual-wheel twists.
        let sum = if self.dir_ramped.abs() < 1.0 {
            if self.act_l >= 18.0 && self.act_r < self.act_l * 0.82 {
                2 * self.win_l
            } else if self.act_r >= 18.0 && self.act_l < self.act_r * 0.82 {
                2 * self.win_r
            } else {
                self.win_r + self.win_l
            }
        } else {
            self.win_r + self.win_l
        };

        if self.ticks_seen >= 1 {
            self.filtered = self.filtered * 0.9564 + (sum as f32) * 0.0436;
            self.position = clamp_sym(
                self.position + (self.filtered + self.speed_ramped + cmd.sonar) * 0.125,
                3000.0,
            );
        }
        if self.releasing_position {
            self.position *= 0.94;
            if self.position.abs() < 0.5 {
                self.position = 0.0;
                self.releasing_position = false;
            }
        }
        let speed_used = self.filtered * gains.vp + self.position * gains.vi;

        // MPU6050 CONFIG=0x02 already applies a hardware 42 Hz DLPF before DMP
        // decimation; use DMP body-frame gyro_x directly with zero extra phase lag.
        let abs_angle = angle.abs();
        let cap_angle = if abs_angle > NONLINEAR_CAP_DEG {
            NONLINEAR_CAP_DEG
        } else {
            abs_angle
        };
        let kp_eff = gains.kp * (1.0 + NONLINEAR_KP_PER_DEG * cap_angle);
        let angle_out = angle * kp_eff + f32::from(pose.gyro_x) * gains.kd;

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

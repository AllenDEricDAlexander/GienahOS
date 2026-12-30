//! GienahOS safety and command boundary for the direct 0327 balance build.
//! The recovery build is a different selection and cannot be reached by
//! sending its old command to a vehicle using this control law.
use super::{
    calibration::Calibration,
    smooth::{SmoothLoop, SMOOTH_GAINS},
    stock::{self, DmpPacket, Pose},
    wire::AsciiRemote,
    Controller, Fault, Output, Sample, State,
};

/// Deadman timeout for state-latched `$...#` Bluetooth mobile app commands in
/// case the phone disconnects while a direction button is held down.
pub(super) const ASCII_REMOTE_TIMEOUT_MS: u32 = 4_000;

/// Maximum age of the latest DMP packet before declaring an IMU stream fault.
/// At 100 Hz (10 ms nominal), 40 ms tolerates 1–2 transient motor-EMI packet
/// recoveries while still cutting motor drive promptly on genuine sensor loss.
pub const DMP_TIMEOUT_MS: u32 = 40;

/// DMP packet freshness timeout for 200 Hz `SmoothLoop` control.
/// Rides through 1–2 delayed or recovered 100 Hz packets (up to 30 ms age)
/// holding the previous valid pose at full torque, drops output to `[0, 0]`
/// at 35 ms, and latches `Fault::Imu` after 8 consecutive invalid ticks (40 ms).
pub const SMOOTH_DMP_TIMEOUT_MS: u32 = 35;

/// Consecutive healthy upright 5 ms ticks (350 ms) required to automatically
/// re-arm `SmoothLoop` autonomous balance after a recoverable fault (such as
/// 18650 battery-holder spring bounce or motor-EMI glitch on floor impact) or
/// power-switch contact bounce at boot.
const SMOOTH_REARM_TICKS: u8 = 70;

#[derive(Default)]
pub(super) struct Direct {
    control: stock::Loop,
    pub(super) smooth: Option<SmoothLoop>,
    last: Option<(u32, DmpPacket)>,
    pub(super) pose: Pose,
    driving: bool,
    inhibited: bool,
    automatic_bias: bool,
    calibration: Calibration,
    pub(super) autonomous: bool,
    auto_rearm: bool,
    rearm_ticks: u8,
    drive_synced: bool,
    pub(super) ascii_remote: AsciiRemote,
    pub(super) ascii_until_ms: Option<u32>,
    v_init: bool,
    v_fast_mv: u16,
    v_norm_mv: u16,
    load_sag_mv: u16,
    last_peak_pwm: u16,
    bad_timing: u8,
    bad_imu: u8,
    bad_vdrop: u8,
    bad_ov: u8,
    vdrop_pause: bool,
}

impl Direct {
    pub(super) fn transient_paused(&self) -> bool {
        self.bad_timing != 0 || self.bad_imu != 0 || self.vdrop_pause
    }

    fn update_voltage(&mut self, raw_mv: u16) {
        if !self.v_init {
            if raw_mv > 0 {
                self.v_fast_mv = raw_mv;
                self.v_norm_mv = raw_mv;
                self.v_init = true;
            }
        } else {
            self.v_fast_mv = ((3 * u32::from(self.v_fast_mv) + u32::from(raw_mv) + 2) / 4) as u16;
            self.v_norm_mv = ((15 * u32::from(self.v_norm_mv) + u32::from(raw_mv) + 8) / 16) as u16;
        }
    }

    fn hold_here(&mut self, vp: i16) {
        let vp_scaled = f32::from(vp) / 100.;
        if let Some(smooth) = self.smooth.as_mut() {
            smooth.hold_here(vp_scaled);
        } else {
            self.control.hold_here(vp_scaled);
        }
    }

    pub(super) fn set_motion(&mut self, moving: bool, vp: i16) {
        if self.autonomous && core::mem::replace(&mut self.driving, moving) && !moving {
            self.hold_here(vp);
        }
    }

    pub(super) fn restart_calibration(&mut self) {
        self.calibration = Calibration::default();
    }

    // 0x83 byte 11. Mode 5 indicates posture-inhibited autonomous standby
    // (|Roll - zero| > 50° or |Pitch| > 10°); mode 4 is active autonomous
    // closed-loop balance; mode 2 is manual / locked.
    pub(super) fn marker(&self) -> u8 {
        if self.autonomous && self.inhibited {
            5
        } else if self.autonomous {
            4
        } else {
            2
        }
    }

    // Keep bit 2 low while posture-inhibited and throughout neutral
    // resynchronization so a remote peer invalidates any held joystick input.
    pub(super) fn drive_link_ready(&self) -> bool {
        !self.inhibited && (!self.autonomous || self.drive_synced)
    }

    pub(super) fn lose_link(&mut self, vp: i16) {
        self.drive_synced = false;
        self.ascii_remote.reset();
        self.ascii_until_ms = None;
        if !self.autonomous || core::mem::replace(&mut self.driving, false) {
            self.hold_here(vp);
        }
    }

    // A new remote must establish its own neutral heartbeats before it
    // can steer the already balancing car. No remote is required to stand.
    pub(super) fn accept_drive(&mut self, target: [i16; 2], neutral: bool) -> bool {
        if !self.autonomous {
            return true;
        }
        if self.inhibited {
            self.drive_synced = false;
            return target == [0; 2];
        }
        if target == [0; 2] && neutral {
            self.drive_synced = true;
        }
        target == [0; 2] || self.drive_synced
    }

    #[inline(never)]
    pub(super) fn disarm_manual(&mut self) {
        self.auto_rearm = false;
        self.clear();
    }

    #[inline(never)]
    pub(super) fn clear(&mut self) {
        self.autonomous = false;
        self.rearm_ticks = 0;
        self.drive_synced = false;
        self.ascii_remote.reset();
        self.ascii_until_ms = None;
        self.control = stock::Loop::default();
        if let Some(smooth) = self.smooth.as_mut() {
            if self.auto_rearm {
                smooth.prepare_reengage();
            } else {
                *smooth = SmoothLoop::default();
            }
        }
        self.driving = false;
        self.inhibited = false;
        self.bad_timing = 0;
        self.bad_imu = 0;
        self.bad_vdrop = 0;
        self.bad_ov = 0;
        self.vdrop_pause = false;
        self.load_sag_mv = 0;
        self.last_peak_pwm = 0;
    }
}

impl Controller {
    pub(super) fn effective_gains(&self) -> [i16; 5] {
        self.config.gains
    }

    pub(super) fn waiting_for_pickup(&self) -> bool {
        self.direct
            .as_ref()
            .is_some_and(|d| d.autonomous && d.inhibited)
    }

    /// Select the official 0327 law with automatic battery startup.
    /// The first control step samples VM and processes the actual FIFO packet.
    pub fn direct_0327() -> Self {
        Self::direct_boot(true, true)
    }

    pub fn direct_with_automatic_bias() -> Self {
        Self::direct_boot(false, true)
    }

    fn boot_with(
        bias_written: bool,
        power_on: bool,
        gains: Option<[i16; 5]>,
        smooth: Option<SmoothLoop>,
    ) -> Self {
        let mut ctrl = Self::default();
        ctrl.config.flags = 0x08;
        if let Some(g) = gains {
            ctrl.config.gains = g;
        }
        let auto_rearm = power_on && smooth.is_some();
        ctrl.direct = Some(Direct {
            smooth,
            automatic_bias: !bias_written,
            autonomous: power_on,
            auto_rearm,
            ..Direct::default()
        });
        ctrl
    }

    /// Fault resets (such as watchdog or software resets) pass `power_on = false`
    /// to stay locked. Cold power-on and clean hardware pin resets pass `true`.
    pub fn direct_boot(bias_written: bool, power_on: bool) -> Self {
        Self::boot_with(bias_written, power_on, None, None)
    }

    /// 200 Hz phase-lead attitude + anti-drift outer PI balance controller used on the
    /// physical YB-BST01 vehicle (`Kp=191.3`, `Kd=0.220`, `Vp=6.80`, `Vi=0.115`).
    pub fn smooth_boot(bias_written: bool, power_on: bool) -> Self {
        Self::boot_with(
            bias_written,
            power_on,
            Some(SMOOTH_GAINS),
            Some(SmoothLoop::default()),
        )
    }

    /// PC13 shows the live state without a connected remote. The control
    /// task owns the LED and never blocks to time the flashes.
    pub fn status_led(&self, now_ms: u32) -> bool {
        match self.state {
            State::Calibrating => now_ms % 1000 < 500,
            State::Balancing | State::LinkLost => true,
            State::Fault if self.waiting_for_pickup() => {
                matches!(now_ms % 1000, 0..=99 | 200..=299 | 400..=499)
            }
            State::Fault => matches!(now_ms % 1000, 0..=99 | 200..=299),
            _ => false,
        }
    }

    #[inline(never)]
    fn take_dmp_pose(
        &mut self,
        sample: &mut Sample,
        fresh: Option<DmpPacket>,
        timeout_ms: u32,
        clear_stale: bool,
    ) -> Option<Pose> {
        let Some(d) = self.direct.as_mut() else {
            sample.imu_ok = false;
            return None;
        };
        if let Some(frame) = fresh {
            d.last = Some((sample.now_ms, frame));
        }
        if !sample.imu_ok {
            d.last = None;
        }
        if let Some((_, frame)) = d
            .last
            .filter(|(at, _)| sample.now_ms.wrapping_sub(*at) < timeout_ms)
        {
            sample.accel_mg = frame.accel.map(|n| i32::from(n) * 1000 / 16384);
            sample.gyro_mdps = frame.gyro.map(|n| i32::from(n) * 10_000 / 164);
            Some(frame.pose)
        } else {
            if clear_stale {
                d.last = None;
            }
            sample.imu_ok = false;
            None
        }
    }

    /// A new DMP packet is produced every other control tick (100 Hz).
    /// A missing stream beyond `DMP_TIMEOUT_MS` stops motor drive.
    pub fn step_dmp(
        &mut self,
        mut sample: Sample,
        fresh: Option<DmpPacket>,
        bytes: &[u8],
    ) -> Output {
        if self.direct.as_ref().is_some_and(|d| d.smooth.is_some()) {
            return self.step_smooth_dmp(sample, fresh, bytes);
        }
        if self.direct.is_none() {
            sample.imu_ok = false;
            return self.step(sample, bytes);
        }
        let pose = self.take_dmp_pose(&mut sample, fresh, DMP_TIMEOUT_MS, false);
        self.step_inner(sample, pose, bytes)
    }

    /// Dedicated static-dispatch 200 Hz entry point for `SmoothLoop` hardware
    /// builds. Never references legacy `Loops::run`, `Attitude::update`,
    /// `recovery_control`, or `stock::Loop::step` so LTO can prune them.
    pub fn step_smooth_dmp(
        &mut self,
        mut sample: Sample,
        fresh: Option<DmpPacket>,
        bytes: &[u8],
    ) -> Output {
        let pose = self.take_dmp_pose(&mut sample, fresh, SMOOTH_DMP_TIMEOUT_MS, true);
        let (previous, dt) = self.begin_tick(&sample);
        let valid = self.update_direct(&sample, pose);

        let (v_init, v_comp_mv, v_norm_mv, high_load, supply_ready) =
            if let Some(d) = self.direct.as_mut() {
                if !valid {
                    d.last = None;
                }
                d.update_voltage(sample.battery_mv);
                // Estimate motor I*R terminal voltage sag across the 3S 18650
                // holder/BMS/switch during high-duty catches and plug-braking
                // reversals (±1000‰ draws 3-5 A and sags a 11.1 V pack below
                // 8.5-9.8 V for 150+ ms, which previously false-tripped
                // Fault::Power code=3 mid-catch).
                let base_sag = d.last_peak_pwm.min(220);
                let high_sag = d.last_peak_pwm.saturating_sub(220).saturating_mul(5);
                let instant_sag = base_sag.saturating_add(high_sag);
                d.load_sag_mv = ((u32::from(d.load_sag_mv) * 31 / 32) as u16).max(instant_sag);
                let comp = if previous.is_none() {
                    d.v_fast_mv
                } else {
                    d.v_fast_mv.saturating_add(d.load_sag_mv)
                };
                let ready = d.v_init && comp >= 10200 && d.v_fast_mv <= 13350;
                (d.v_init, comp, d.v_norm_mv, d.load_sag_mv >= 1500, ready)
            } else {
                (false, 0, 0, false, false)
            };

        let on_time = self.mid_tick(
            &sample,
            previous.is_none(),
            dt,
            valid,
            v_init,
            v_comp_mv,
            supply_ready,
            bytes,
        );

        let powered_or_standby = self.state.powered() || self.waiting_for_pickup();
        let vdrop_floor_mv: u16 = if high_load { 4800 } else { 6500 };
        let vdrop_limit: u8 = if high_load { 8 } else { 4 };
        let raw_vdrop = sample.battery_mv < vdrop_floor_mv;
        let (bad_timing, bad_imu, power_fault, autonomous) = if let Some(d) = self.direct.as_mut() {
            d.bad_timing = if on_time {
                0
            } else {
                d.bad_timing.saturating_add(1)
            };
            d.bad_imu = if valid {
                0
            } else {
                d.bad_imu.saturating_add(1)
            };
            if powered_or_standby {
                d.bad_vdrop = if !d.v_init || d.v_fast_mv < vdrop_floor_mv {
                    d.bad_vdrop.saturating_add(1)
                } else {
                    0
                };
                d.bad_ov = if d.v_init && d.v_fast_mv > 13350 {
                    d.bad_ov.saturating_add(1)
                } else {
                    0
                };
                d.vdrop_pause = raw_vdrop;
            } else {
                d.bad_vdrop = 0;
                d.bad_ov = 0;
                d.vdrop_pause = false;
            }
            let pf = d.bad_vdrop >= vdrop_limit || d.bad_ov >= 6 || self.low_voltage >= 20;
            (d.bad_timing, d.bad_imu, pf, d.autonomous)
        } else {
            (3, 8, true, false)
        };

        let mut transient_pause = false;
        if previous.is_none() && !valid {
            self.trip(Fault::Imu);
        } else if bad_timing >= 3 {
            self.trip(Fault::Timing);
        } else if bad_imu >= 8 {
            self.trip(Fault::Imu);
        } else if powered_or_standby && power_fault {
            self.trip(Fault::Power);
        } else if powered_or_standby && self.wheels.fast && !autonomous {
            self.trip(Fault::Wheels);
        } else if powered_or_standby && self.imu.fallen && !autonomous {
            self.trip(Fault::Fallen);
        } else if !valid || !on_time || (powered_or_standby && raw_vdrop) {
            if let Some(smooth) = self.direct.as_mut().and_then(|d| d.smooth.as_mut()) {
                if !valid {
                    smooth.on_imu_dropout();
                } else {
                    smooth.on_transient_pause();
                }
            }
            transient_pause = true;
        }

        if !transient_pause
            && !self.state.powered()
            && !self.waiting_for_pickup()
            && self.fault != Fault::Emergency
        {
            let zero = f32::from(self.config.gains[4]) / 100.0;
            let quiet_wheels = self.wheels.delta[0].abs() <= 3 && self.wheels.delta[1].abs() <= 3;
            let rearmed = if let Some(d) = self.direct.as_mut() {
                let trim = d.smooth.as_ref().map_or(0.0, SmoothLoop::current_trim);
                let raw_rel = d.pose.roll - zero;
                let upright = (raw_rel - trim).abs() <= 12.0
                    && raw_rel.abs() <= 15.0
                    && d.pose.pitch.abs() <= 9.5
                    && d.pose.gyro_x.unsigned_abs() <= 900;
                if d.auto_rearm
                    && valid
                    && on_time
                    && supply_ready
                    && !raw_vdrop
                    && upright
                    && quiet_wheels
                {
                    d.rearm_ticks = d.rearm_ticks.saturating_add(1);
                    if d.rearm_ticks >= SMOOTH_REARM_TICKS {
                        d.autonomous = true;
                        d.inhibited = false;
                        d.rearm_ticks = 0;
                        d.bad_timing = 0;
                        d.bad_imu = 0;
                        d.bad_vdrop = 0;
                        d.bad_ov = 0;
                        d.vdrop_pause = false;
                        if let Some(smooth) = d.smooth.as_mut() {
                            smooth.prepare_reengage();
                        }
                        true
                    } else {
                        false
                    }
                } else {
                    d.rearm_ticks = 0;
                    false
                }
            } else {
                false
            };
            if rearmed {
                self.low_voltage = 0;
                self.fault = Fault::None;
                self.state = State::Balancing;
            }
        }

        let motors = if transient_pause {
            [0; 2]
        } else if self.state == State::Pulse {
            self.jog_output(sample)
        } else if self.state.balancing() || self.waiting_for_pickup() {
            self.smooth_control(sample.now_ms, v_norm_mv)
        } else {
            [0; 2]
        };
        if let Some(d) = self.direct.as_mut() {
            d.last_peak_pwm = motors[0].unsigned_abs().max(motors[1].unsigned_abs());
        }

        self.finish_tick(&sample, motors)
    }

    #[inline(never)]
    fn direct_inputs(&self) -> (stock::Gains, stock::Command, [i16; 2]) {
        let [p, g, v, i, z] = self.effective_gains().map(f32::from);
        let cfg = self.config;
        let gains = stock::Gains {
            kp: p / 10.,
            kd: g / 1000.,
            vp: v / 100.,
            vi: i / 1000.,
            zero: z / 100.,
        };
        let cmd = stock::Command {
            speed: f32::from(self.loops.target[0]) * 0.8,
            direction: f32::from(self.loops.target[1]) * 0.3 * cfg.sign(6) as f32,
            sonar: 0.,
        };
        let [a, b] = self.wheels.delta;
        (gains, cmd, [a as i16, b as i16])
    }

    #[inline(never)]
    fn apply_direct_output(&mut self, request: [i16; 2], inhibited: bool) -> [i16; 2] {
        let Some(d) = self.direct.as_mut() else {
            return [0; 2];
        };
        let cfg = self.config;
        let electrical = [0, 1].map(|k| request[k] * cfg.sign(k) as i16);
        if inhibited {
            if d.autonomous {
                // Match official SetMotorVoltageAndDirection: zero motor PWM
                // while outside ±50° Roll / ±10° Pitch without permanently
                // latching off, so returning within bounds immediately resumes
                // closed-loop balance. Expose Fault::Fallen while inhibited so
                // telemetry and the flight recorder capture the excursion.
                d.inhibited = true;
                d.lose_link(cfg.gains[2]);
                self.link.expire();
                self.loops.stop_motion();
                self.fault = Fault::Fallen;
                self.state = State::Fault;
                return [0; 2];
            }
            self.trip(Fault::Fallen);
            return [0; 2];
        }
        if d.inhibited {
            d.inhibited = false;
            self.state = State::Balancing;
            self.fault = Fault::None;
            self.link.expire();
        }
        if self.state.balancing() {
            electrical
        } else {
            [0; 2]
        }
    }

    fn smooth_control(&mut self, now_ms: u32, v_norm_mv: u16) -> [i16; 2] {
        let (gains, mut cmd, wheel_forward) = self.direct_inputs();
        // SmoothLoop omits the harsh ±85 step deadzone so upright hover stays
        // silent; give steering enough differential PWM authority (~23% at the
        // Mac app's default 35% slider, capped at MAX_DRIVE_DIR = 320‰) to
        // pivot cleanly against gearbox and tire static friction.
        cmd.direction = f32::from(self.loops.target[1]) * 0.65 * self.config.sign(6) as f32;
        let yaw_sign = self.config.sign(6) as i16;
        let Some((request, inhibited)) = self.direct.as_mut().and_then(|d| {
            let fresh_dmp = d.last.is_some_and(|(at, _)| at == now_ms);
            let gyro_z = d
                .last
                .map(|(_, f)| f.gyro[2].saturating_mul(yaw_sign))
                .unwrap_or(0);
            let out = d.smooth.as_mut()?.step_dmp_with_yaw(
                d.pose,
                gyro_z,
                wheel_forward,
                cmd,
                gains,
                v_norm_mv,
                fresh_dmp,
            );
            Some((out.duties, out.inhibited))
        }) else {
            return [0; 2];
        };
        self.apply_direct_output(request, inhibited)
    }

    #[inline(never)]
    pub(super) fn update_direct(&mut self, s: &Sample, pose: Option<Pose>) -> bool {
        let Some(mut pose) = pose.filter(|p| s.imu_ok && p.valid()) else {
            return false;
        };
        if self.config.flags & 0x10 != 0 {
            pose.roll = -pose.roll;
            pose.gyro_x = pose.gyro_x.saturating_neg();
        }
        let Some(d) = self.direct.as_mut() else {
            return false;
        };
        d.pose = pose;
        let attitude = &mut self.imu;
        attitude.tilt_md = (pose.roll * 1000.0) as i32;
        attitude.rate = i32::from(pose.gyro_x) * 10_000 / 164;
        let relative = pose.roll - f32::from(self.config.gains[4]) / 100.0;
        // Use the same axes and thresholds as SetMotorVoltageAndDirection.
        attitude.fallen = relative.abs() > 50.0 || pose.pitch.abs() > 10.0;
        attitude.upright =
            relative.abs() <= 4.0 && pose.pitch.abs() <= 6.0 && attitude.rate.abs() < 10_000;
        // Measure stability for diagnostics and manual commands. The vendor
        // loop uses the DMP pose directly, including during auto-bias.
        if !attitude.calibrated() {
            let fresh = d.last.is_some_and(|(at, _)| at == s.now_ms);
            if let Some(count) =
                d.calibration
                    .update(*s, pose, self.wheels.still, fresh, d.automatic_bias)
            {
                attitude.count = count;
            }
        }
        true
    }

    pub(super) fn direct_control(&mut self, _now: u32, battery_mv: u16) -> [i16; 2] {
        let (gains, cmd, [a, b]) = self.direct_inputs();
        let Some(d) = self.direct.as_mut() else {
            return [0; 2];
        };
        let (request, inhibited) = if let Some(smooth) = d.smooth.as_mut() {
            let out = smooth.step(d.pose, [a, b], cmd, gains, battery_mv);
            (out.duties, out.inhibited)
        } else {
            // Reconstruct the two timer arguments in the convention expected
            // by GetMotorPulse: C performs the TIM4 negation inside the loop.
            let output = d.control.step(d.pose, [a, b.wrapping_neg()], cmd, gains);
            (output.duties(), output.inhibited)
        };
        self.apply_direct_output(request, inhibited)
    }
}

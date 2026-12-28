//! GienahOS safety and command boundary for the direct 0327 balance build.
//! The recovery build is a different selection and cannot be reached by
//! sending its old command to a vehicle using this control law.
use super::{
    calibration::Calibration,
    smooth::{SmoothLoop, SMOOTH_GAINS},
    stock::{self, DmpPacket, Pose},
    Controller, Fault, Output, Sample, State,
};

/// Maximum age of the latest DMP packet before declaring an IMU stream fault.
/// At 100 Hz (10 ms nominal), 40 ms tolerates 1–2 transient motor-EMI packet
/// recoveries while still cutting motor drive promptly on genuine sensor loss.
pub const DMP_TIMEOUT_MS: u32 = 40;

#[derive(Default)]
pub(super) struct Direct {
    control: stock::Loop,
    smooth: Option<SmoothLoop>,
    last: Option<(u32, DmpPacket)>,
    pub(super) pose: Pose,
    driving: bool,
    inhibited: bool,
    automatic_bias: bool,
    calibration: Calibration,
    pub(super) autonomous: bool,
    drive_synced: bool,
}

impl Direct {
    pub(super) fn set_motion(&mut self, moving: bool, vp: i16) {
        if self.autonomous && core::mem::replace(&mut self.driving, moving) && !moving {
            let vp_scaled = f32::from(vp) / 100.;
            self.control.hold_here(vp_scaled);
            if let Some(smooth) = self.smooth.as_mut() {
                smooth.hold_here(vp_scaled);
            }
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
        if self.autonomous {
            self.set_motion(false, vp);
        } else {
            let vp_scaled = f32::from(vp) / 100.;
            self.control.hold_here(vp_scaled);
            if let Some(smooth) = self.smooth.as_mut() {
                smooth.hold_here(vp_scaled);
            }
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

    pub(super) fn clear(&mut self) {
        self.autonomous = false;
        self.drive_synced = false;
        self.control = stock::Loop::default();
        if let Some(smooth) = self.smooth.as_mut() {
            *smooth = SmoothLoop::default();
        }
        self.driving = false;
        self.inhibited = false;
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

    /// Fault resets (such as watchdog or software resets) pass `power_on = false`
    /// to stay locked. Cold power-on and clean hardware pin resets pass `true`.
    pub fn direct_boot(bias_written: bool, power_on: bool) -> Self {
        let mut ctrl = Self::default();
        ctrl.config.flags = 0x08;
        ctrl.direct = Some(Direct {
            automatic_bias: !bias_written,
            autonomous: power_on,
            ..Direct::default()
        });
        ctrl
    }

    /// Upgraded anti-jitter 200 Hz balance controller used on the physical
    /// YB-BST01 vehicle (`Kp=165.0`, `Kd=0.215`, `Vp=6.20`, `Vi=0.085`).
    pub fn smooth_boot(bias_written: bool, power_on: bool) -> Self {
        let mut ctrl = Self::direct_boot(bias_written, power_on);
        ctrl.config.gains = SMOOTH_GAINS;
        if let Some(d) = ctrl.direct.as_mut() {
            d.smooth = Some(SmoothLoop::default());
        }
        ctrl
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

    /// A new DMP packet is produced every other control tick (100 Hz).
    /// A missing stream beyond `DMP_TIMEOUT_MS` stops motor drive.
    pub fn step_dmp(
        &mut self,
        mut sample: Sample,
        fresh: Option<DmpPacket>,
        bytes: &[u8],
    ) -> Output {
        let Some(d) = self.direct.as_mut() else {
            sample.imu_ok = false;
            return self.step(sample, bytes);
        };
        if let Some(frame) = fresh {
            d.last = Some((sample.now_ms, frame));
        }
        if !sample.imu_ok {
            d.last = None;
        }
        let pose = if let Some((_, frame)) = d
            .last
            .filter(|(at, _)| sample.now_ms.wrapping_sub(*at) < DMP_TIMEOUT_MS)
        {
            sample.accel_mg = frame.accel.map(|n| i32::from(n) * 1000 / 16384);
            sample.gyro_mdps = frame.gyro.map(|n| i32::from(n) * 10_000 / 164);
            Some(frame.pose)
        } else {
            sample.imu_ok = false;
            None
        };
        self.step_inner(sample, pose, bytes)
    }

    pub(super) fn update_direct(&mut self, s: Sample, pose: Option<Pose>) -> bool {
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
                    .update(s, pose, self.wheels.still, fresh, d.automatic_bias)
            {
                attitude.count = count;
            }
        }
        true
    }

    pub(super) fn direct_control(&mut self, _now: u32, battery_mv: u16) -> [i16; 2] {
        let [p, g, v, i, z] = self.effective_gains().map(f32::from);
        let Some(d) = self.direct.as_mut() else {
            return [0; 2];
        };
        let cfg = self.config;
        let gains = stock::Gains {
            kp: p / 10.,
            kd: g / 1000.,
            vp: v / 100.,
            vi: i / 1000.,
            zero: z / 100.,
        };
        // The speed command is added to position exactly as in CarStateOut.
        let cmd = stock::Command {
            speed: f32::from(self.loops.target[0]) * 0.8,
            direction: f32::from(self.loops.target[1]) * 0.3 * cfg.sign(6) as f32,
            sonar: 0.,
        };
        // Wheels.delta already applies the configurable encoder signs.
        let [a, b] = self.wheels.delta;
        let (request, inhibited) = if let Some(smooth) = d.smooth.as_mut() {
            let out = smooth.step(d.pose, [a as i16, b as i16], cmd, gains, battery_mv);
            (out.duties, out.inhibited)
        } else {
            // Reconstruct the two timer arguments in the convention expected
            // by GetMotorPulse: C performs the TIM4 negation inside the loop.
            let output =
                d.control
                    .step(d.pose, [a as i16, (b as i16).wrapping_neg()], cmd, gains);
            (output.duties(), output.inhibited)
        };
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
}

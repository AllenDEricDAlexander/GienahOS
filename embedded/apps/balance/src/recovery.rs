//! Explicit single-attempt wheel-assisted recovery. A stationary inclined
//! IMU cannot prove ground contact: require an operator and measure progress
//! while the wheels start. No command arms an automatic retry after a fall.
use super::{wire::crc16, Controller, Fault, Loops, PhaseCounts, Sample, State, Wheels};

const PROBE: u8 = 1;
const RISE: u8 = 2;
const SHORT: u8 = 3;
const START_WINDOW_MD: i32 = 40_000;
const MIN_LIFT_MD: i32 = 6_000;
const LIFT_MS: u32 = 450;
const TIMEOUT_MS: u32 = 1500;
const COOLDOWN_MS: u32 = 5000;
const DIAGNOSTIC_DUTY: i32 = 160;
const SYNC_DUTY: i32 = 60;
const SYNC_MS: u32 = 40;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum WheelStop {
    #[default]
    None,
    Limit,
    Reversed,
    Mismatch,
    NotSynchronized,
    Evidence,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Sync {
    #[default]
    Unused,
    Checking,
    Passed,
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
enum Step {
    #[default]
    Idle,
    Lift,
    Capture,
    Confirm,
    Done,
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
enum ResultCode {
    #[default]
    None,
    LiftDetected,
    Balanced,
    ShortComplete,
    NoLift,
    WrongWay,
    Wheels,
    Posture,
    Power,
    Cancel,
    Timeout,
    Protection,
    NoProbeResponse,
    Pins,
}

#[derive(Default)]
pub(super) struct Recovery {
    pub(super) token: u16,
    stage: Step,
    result: ResultCode,
    seq: u8,
    mode: u8,
    stable: u8,
    ready: u8,
    since: Option<u32>,
    elapsed: u32,
    initial: i32,
    best: i32,
    peak: i32,
    toward: i32,
    progress_ms: u32,
    progress_md: i32,
    initial_ticks: [u16; 2],
    travel: [i32; 2],
    evidence: PhaseCounts,
    last_edges: u32,
    verified: u8,
    limit_steps: u8,
    sync: Sync,
    paired_motion: bool,
    phase_before: PhaseCounts,
    sync_error: i32,
    window: [i16; 2],
    deviation_ms: Option<u32>,
    peak_duty: u16,
    wheel_stop: WheelStop,
    diagnostics_after: Option<u16>,
    dirty: bool,
    skip: u8,
    reported_profile: u8,
}

impl Recovery {
    fn active(&self) -> bool {
        matches!(self.stage, Step::Lift | Step::Capture | Step::Confirm)
    }

    pub(super) fn cooled(&self, now: u32) -> bool {
        self.since
            .map_or(true, |start| now.wrapping_sub(start) >= COOLDOWN_MS)
    }

    fn finish(&mut self, code: ResultCode) {
        if code == ResultCode::Wheels && self.wheel_stop == WheelStop::None {
            self.wheel_stop = WheelStop::Limit;
        }
        self.stage = Step::Done;
        self.result = code;
        self.dirty = true;
        self.stable = 0;
        self.ready = 0;
    }

    // The first nonzero 40 ms window can include the breakaway of just
    // one motor. Allow one *bounded* comparison, never a blind delay.
    fn check_capture(
        &mut self,
        wheels: &Wheels,
        trim: i32,
        error: i32,
        rate: i32,
        m2_sign: i32,
    ) -> Result<(), WheelStop> {
        let initial = self.initial - trim;
        let dir = initial.signum();
        let [l, r] = wheels.speed.map(i32::from);
        let high = l.abs().max(r.abs());
        let low = l.abs().min(r.abs());
        if self.sync == Sync::Checking {
            let age = self.elapsed - self.deviation_ms.unwrap_or(0);
            if age > SYNC_MS
                || (age == SYNC_MS && !wheels.updated)
                || error.abs() > self.sync_error + 350
                || rate * dir > 8000
                || self.travel.iter().any(|n| n.abs() > 36)
            {
                return Err(WheelStop::NotSynchronized);
            }
            if !wheels.updated {
                return Ok(());
            }
            if l * dir < 0 || r * dir < 0 {
                return Err(WheelStop::Reversed);
            }
            // No motion, one dead channel or two canceling phases cannot
            // clear an earlier mismatch merely by dropping below 8 counts.
            if low < 3 || high > 16 || low * 2 < high {
                return Err(WheelStop::NotSynchronized);
            }
            if !self.evidence.confirms_delta(self.phase_before, r * m2_sign) {
                return Err(WheelStop::Evidence);
            }
            self.sync = Sync::Passed;
            return Ok(());
        }
        if !wheels.updated {
            return Ok(());
        }
        if high < 8 || (low * 2 >= high && l.signum() == r.signum()) {
            self.paired_motion |= low >= 3 && l.signum() == r.signum();
            return Ok(());
        }
        self.deviation_ms.get_or_insert(self.elapsed);
        if l * r < 0 {
            return Err(WheelStop::Reversed);
        }
        if self.sync != Sync::Unused
            || self.paired_motion
            || self.mode != RISE
            || self.stage != Step::Capture
            || self.initial.abs() >= MIN_LIFT_MD
            || initial.abs() >= MIN_LIFT_MD
            || self.elapsed > 120
            || high > 12
            || l * dir < 0
            || r * dir < 0
            || error * dir <= 0
            || initial.abs() - error.abs() < 500
            || !(6500..=65000).contains(&(-rate * dir))
            || self.travel.iter().any(|n| n.abs() > 18)
            || self.evidence.edges() > 24
        {
            return Err(WheelStop::Mismatch);
        }
        self.sync = Sync::Checking;
        self.phase_before = self.evidence;
        self.sync_error = error.abs();
        Ok(())
    }

    pub(super) fn cancel(&mut self, fault: Fault) {
        if self.active() {
            self.finish(match fault {
                Fault::None | Fault::Emergency => ResultCode::Cancel,
                Fault::Power => ResultCode::Power,
                Fault::Wheels => ResultCode::Wheels,
                Fault::Fallen => ResultCode::Posture,
                Fault::MotorOutput => ResultCode::Pins,
                _ => ResultCode::Protection,
            });
        }
        self.stable = 0;
        self.ready = 0;
    }
}

impl Controller {
    pub fn recovering(&self) -> bool {
        self.state == State::Recovering
    }

    pub fn recovery_pins_failed(&mut self) {
        self.recovery.finish(ResultCode::Pins);
        self.trip(Fault::MotorOutput);
    }

    // The observer is independent of the normal timer count. In particular,
    // both inputs on a bad encoder can toggle while the net count stays zero.
    pub fn recovery_phase(&mut self, counts: PhaseCounts) {
        if self.recovering() {
            self.recovery.evidence = counts;
        }
    }

    fn transverse(&self, s: Sample) -> u32 {
        s.accel_mg[usize::from(self.config.flags & 32 != 0)].unsigned_abs()
    }

    pub(super) fn update_recovery_entry(&mut self, s: Sample, healthy: bool) {
        let angle = self.imu.tilt_md.abs();
        let [x, y, z] = s.accel_mg;
        let level = healthy
            && self.state == State::Locked
            && self.fault == Fault::None
            && self.imu.calibrated()
            && self.wheels.still
            && !self.wheels.fast
            && self.wheels.speed == [0; 2]
            && self.transverse(s) < 100
            && z >= 700
            && angle <= START_WINDOW_MD
            && self.imu.rate.abs() <= 4000
            && s.gyro_mdps.iter().all(|r| r.unsigned_abs() <= 6000)
            && (900 * 900..=1100 * 1100).contains(&(x * x + y * y + z * z));
        let r = &mut self.recovery;
        r.stable = if level { r.stable.saturating_add(1) } else { 0 };
        r.ready = if r.stable >= 80 {
            2 | u8::from(angle >= MIN_LIFT_MD)
                | (u8::from(
                    self.imu.upright
                        && (self.imu.tilt_md - i32::from(self.config.gains[4]) * 10).abs() <= 1500,
                ) << 2)
        } else {
            0
        };
    }

    pub(super) fn recovery_permissions(&self, now: u32) -> u8 {
        if self.direct.is_none()
            && self.state == State::Locked
            && self.fault == Fault::None
            && self.recovery.cooled(now)
            && self.link.neutral(now)
            && self.jog.as_ref().map_or(true, |j| j.ready(now))
        {
            self.recovery.ready
        } else {
            0
        }
    }

    pub(super) fn start_recovery(&mut self, s: Sample, seq: u8, mode: u8) {
        let initial = self.imu.tilt_md;
        self.loops = Loops::default();
        self.settled = 0;
        self.recovery = Recovery {
            token: self.recovery.token,
            initial,
            best: initial,
            seq,
            mode,
            initial_ticks: s.encoders,
            stage: if mode == SHORT || initial.abs() < MIN_LIFT_MD {
                Step::Capture
            } else {
                Step::Lift
            },
            since: Some(s.now_ms),
            dirty: true,
            ..Recovery::default()
        };
        self.state = State::Recovering;
    }

    /// The normal 30° fall limit is unchanged in balancing, jogging, and
    /// capture. Only the selected lift can start beyond it, never sideways.
    pub(super) fn permitted_rise_angle(&self, s: Sample) -> bool {
        let r = &self.recovery;
        self.recovering()
            && r.stage == Step::Lift
            && r.elapsed <= LIFT_MS
            && self.imu.tilt_md.abs() <= 42_000
            && self.imu.tilt_md.signum() == r.initial.signum()
            && self.transverse(s) < 230
            && s.accel_mg[2] > 480
            && self.imu.rate.abs() < 240_000
    }

    fn end_recovery(&mut self, code: ResultCode) -> [i16; 2] {
        self.recovery.finish(code);
        self.lock();
        [0; 2]
    }

    fn stop_wheels(&mut self, reason: WheelStop) -> [i16; 2] {
        self.recovery.wheel_stop = reason;
        self.end_recovery(ResultCode::Wheels)
    }

    pub(super) fn recovery_control(&mut self, s: Sample, dt: i32) -> [i16; 2] {
        let angle = self.imu.tilt_md;
        let rate = self.imu.rate;
        let trim = i32::from(self.config.gains[4]) * 10;
        let cross = self.transverse(s);
        let r = &mut self.recovery;
        let Some(start) = r.since else {
            return self.end_recovery(ResultCode::Protection);
        };
        r.elapsed = s.now_ms.wrapping_sub(start);
        if r.deviation_ms.is_none() {
            r.window = self.wheels.speed;
        }
        if angle.abs() < r.best.abs() {
            r.best = angle;
        }
        r.peak = r.peak.max(rate.abs());
        let dir = r.initial.signum();
        r.toward = r.toward.max(-dir * rate);
        for i in 0..2 {
            r.travel[i] = i32::from(s.encoders[i].wrapping_sub(r.initial_ticks[i]) as i16)
                * self.config.sign(i + 2);
        }
        if !self
            .link
            .heartbeat
            .is_some_and(|t| s.now_ms.wrapping_sub(t) < 150)
        {
            return self.end_recovery(ResultCode::Cancel);
        }
        if !(10500..=12900).contains(&s.battery_mv) {
            return self.end_recovery(ResultCode::Power);
        }
        if cross >= 230
            || s.accel_mg[2] <= 480
            || angle.abs() > 42_000
            || rate.abs() >= 240_000
            || s.gyro_mdps[2].unsigned_abs() > 65_000
            || s.gyro_mdps[usize::from(self.config.flags & 32 == 0)].unsigned_abs() > 85_000
        {
            return self.end_recovery(ResultCode::Posture);
        }
        let edges = r.evidence.edges();
        let displacement = if r.mode == SHORT {
            100
        } else if r.mode == PROBE {
            110
        } else {
            380
        };
        if r.evidence.overflow
            || edges < r.last_edges
            || edges - r.last_edges > 48
            || r.travel.iter().any(|d| d.abs() > displacement)
            || self.wheels.speed.iter().any(|v| v.unsigned_abs() > 95)
        {
            return self.end_recovery(ResultCode::Wheels);
        }
        r.last_edges = edges;
        if r.elapsed >= TIMEOUT_MS {
            return self.end_recovery(ResultCode::Timeout);
        }
        // Compute the SAME angle PD + speed PI sum from the first tick
        // through the catch. Explicit probe and short test stay low power.
        let raw = self
            .loops
            .demand(&self.imu, &self.wheels, self.config, dt, true);
        let cap = if r.mode == RISE {
            let launch = r.elapsed < 10 && r.stage == Step::Lift && raw.signum() == dir;
            self.wheels.duty_budget(raw, s.battery_mv, launch)
        } else {
            DIAGNOSTIC_DUTY.min(1_800_000 / i32::from(s.battery_mv))
        };
        let mut drive = None;
        if r.stage == Step::Lift {
            let gain = r.initial.abs() - dir * angle;
            if gain < -1200 || dir * rate > 22_000 || r.best.abs() + 2300 < angle.abs() {
                return self.end_recovery(ResultCode::WrongWay);
            }
            if r.travel[0] * dir < -6 || r.travel[1] * dir < -6 {
                return self.stop_wheels(WheelStop::Reversed);
            }
            let moving = gain >= 500 && r.toward >= 6500;
            // An IMU kick while the axle is blocked is not evidence of lift.
            if r.elapsed >= 90 && moving && (r.travel[0].abs() < 3 || edges < 3) {
                return self.stop_wheels(WheelStop::Evidence);
            }
            let predicted = dir * (angle + rate * 42 / 1000);
            let approach = dir * angle < 6000 || (dir * angle < 18000 && predicted < 5500);
            if r.mode == PROBE && (r.elapsed >= 100 || approach || gain > 4500 || r.toward > 70000)
            {
                return self.end_recovery(if moving {
                    ResultCode::LiftDetected
                } else {
                    ResultCode::NoProbeResponse
                });
            }
            if r.mode == RISE && r.elapsed >= 90 && !moving {
                return self.end_recovery(ResultCode::NoLift);
            }
            if r.elapsed >= 100 && (r.travel[0].abs() < 5 || edges < 5 || r.travel[1].abs() < 3) {
                return self.stop_wheels(WheelStop::Evidence);
            }
            // A single initial twitch must not keep the wheels turning:
            // the measured v2 trial made 1.18 degrees then stalled.
            if gain >= r.progress_md + 500 {
                r.progress_ms = r.elapsed;
                r.progress_md = gain;
            }
            if r.mode == RISE && r.elapsed.saturating_sub(r.progress_ms) >= 90 {
                return self.end_recovery(ResultCode::NoLift);
            }
            if r.elapsed >= LIFT_MS
                || (r.elapsed >= 300 && (gain * 2 < r.initial.abs() || -dir * rate < 15000))
            {
                return self.end_recovery(ResultCode::Timeout);
            }
            if approach {
                r.stage = Step::Capture;
            } else if r.mode == PROBE {
                drive = Some(dir * (60 + r.elapsed as i32 * 4).min(cap));
            } else {
                // Never request an opposite launch during a large lean.
                // Allow the rate term to unload the motors before capture.
                drive = Some(dir * (raw * dir).clamp(0, cap));
            }
        }
        if r.stage == Step::Capture || r.stage == Step::Confirm {
            let e = angle - trim;
            if e.abs() > if r.mode == SHORT { 7000 } else { 18500 }
                || (r.mode == SHORT && rate.abs() > 70000)
                || (r.stage == Step::Confirm && e.abs() > 6000)
            {
                return self.end_recovery(ResultCode::Posture);
            }
            if r.mode == SHORT && r.elapsed >= 500 {
                return self.end_recovery(ResultCode::ShortComplete);
            }
            if let Err(reason) = r.check_capture(&self.wheels, trim, e, rate, self.config.sign(3)) {
                return self.stop_wheels(reason);
            }
            let checking = r.sync == Sync::Checking;
            // The short comparison actually requests at most 60 permille.
            // It has its own 40 ms expiry, not full-output saturation.
            r.limit_steps = if !checking && raw.abs() >= cap {
                r.limit_steps.saturating_add(1)
            } else {
                0
            };
            if r.limit_steps >= 24 {
                return self.end_recovery(ResultCode::Timeout);
            }
            let near = !checking
                && e.abs() <= 1500
                && raw.abs() < cap
                && rate.abs() <= 8000
                && self.imu.upright
                && self.wheels.speed.iter().all(|v| v.unsigned_abs() <= 3);
            r.verified = if near {
                r.verified.saturating_add(1)
            } else {
                0
            };
            if near {
                r.stage = Step::Confirm;
            }
            if r.mode == RISE && r.verified >= 60 {
                if (r.initial.abs() >= MIN_LIFT_MD
                    || r.sync != Sync::Unused
                    || edges >= 12
                    || r.travel.iter().any(|n| n.abs() >= 8))
                    && (!r.evidence.usable_pair()
                        || r.travel[0].abs() < 5
                        || r.travel[1].abs() < 5
                        || r.travel[0].signum() != r.travel[1].signum()
                        || (r.travel[0] - r.travel[1]).abs() * 2
                            > r.travel[0].abs().max(r.travel[1].abs()))
                {
                    return self.stop_wheels(WheelStop::Evidence);
                }
                r.finish(ResultCode::Balanced);
                self.state = State::Balancing;
            }
            // Continue tracking the IMU, never hold a stale motor direction.
            let cap = if checking { cap.min(SYNC_DUTY) } else { cap };
            drive = Some(if raw.abs() < 5 {
                0
            } else {
                raw.clamp(-cap, cap)
            });
        }
        let Some(duty) = drive else {
            return self.end_recovery(ResultCode::Protection);
        };
        r.peak_duty = r.peak_duty.max(duty.unsigned_abs() as u16);
        [0usize, 1].map(|i| (duty * self.config.sign(i)) as i16)
    }

    /// Paired with an ordinary telemetry token; never grants a lease.
    pub fn recovery_report(&mut self) -> Option<[u8; 24]> {
        let allowed = self.recovery_permissions(self.last_ms?);
        let marker = self.direct.as_ref().map_or(0, |d| d.marker());
        let r = &mut self.recovery;
        if r.reported_profile != marker {
            r.reported_profile = marker;
            r.skip = 0;
        }
        if !r.dirty && !r.active() && r.skip > 0 {
            r.skip -= 1;
            return None;
        }
        r.skip = 4;
        if r.dirty && r.stage == Step::Done {
            r.diagnostics_after = Some(r.token);
        }
        r.dirty = false;
        let mut b = [0u8; 24];
        b[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x83, r.seq, r.mode]);
        b[6..8].copy_from_slice(&r.token.to_le_bytes());
        b[8] = r.stage as u8;
        b[9] = r.result as u8;
        b[10] = allowed;
        b[11] = marker;
        for (dst, n) in b[12..22].chunks_exact_mut(2).zip([
            r.initial / 10,
            r.best / 10,
            r.peak / 100,
            r.elapsed.min(65535) as i32,
            r.travel[0],
        ]) {
            dst.copy_from_slice(&(n as i16).to_le_bytes());
        }
        let crc = crc16(&b[..22]);
        b[22..].copy_from_slice(&crc.to_le_bytes());
        Some(b)
    }

    /// Optional post-mortem in a later telemetry slot. Never compete with
    /// a mandatory report, extend a lease, or retransmit a motion request.
    pub fn recovery_diagnostics(&mut self) -> Option<[u8; 24]> {
        let r = &mut self.recovery;
        let advance = r.token.wrapping_sub(r.diagnostics_after?);
        if advance == 0 || r.stage != Step::Done {
            return None;
        }
        r.diagnostics_after = None;
        if advance > 6 {
            return None;
        }
        let mut b = [0u8; 24];
        b[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x84, r.seq, r.mode]);
        b[6..8].copy_from_slice(&r.token.to_le_bytes());
        b[8] = r.wheel_stop as u8;
        b[9] = r.sync as u8;
        for (dest, value) in b[10..22].chunks_exact_mut(2).zip([
            r.window[0] as u16,
            r.window[1] as u16,
            r.travel[1] as i16 as u16,
            r.evidence.edges().min(u16::MAX as u32) as u16,
            r.peak_duty,
            r.deviation_ms.unwrap_or(0) as u16,
        ]) {
            dest.copy_from_slice(&value.to_le_bytes());
        }
        let crc = crc16(&b[..22]);
        b[22..].copy_from_slice(&crc.to_le_bytes());
        Some(b)
    }
}

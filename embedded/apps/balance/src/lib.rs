//! One control step per 5 ms period. The board owns the clock, IRQ queues and
//! physical outputs. This crate is also run unchanged in the host tests.
#![no_std]

pub const TELEMETRY_LEN: usize = 40;

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub now_ms: u32,
    pub accel_mg: [i32; 3],
    pub gyro_mdps: [i32; 3],
    /// Free-running TIM3 (M1) and TIM4 (M2), without sign corrections.
    pub encoders: [u16; 2],
    pub battery_mv: u16,
    pub imu_ok: bool,
    pub timing_ok: bool,
    pub link_error: bool,
}

pub struct Output {
    /// Signed duty in per mille for M1 (bridge B) and M2 (bridge A).
    pub motors: [i16; 2],
    pub telemetry: Option<[u8; TELEMETRY_LEN]>,
}

mod calibration;
mod control;
mod direct;
mod flight;
pub use flight::Flight;
mod jog;
mod phase;
mod recovery;
pub mod smooth;
pub mod stock;
pub use phase::PhaseCounts;
mod wire;

use control::{Attitude, Loops, Wheels, CAL_SAMPLES};
use wire::{Action, Command, Config, Session};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
enum State {
    #[default]
    Calibrating,
    Locked,
    Balancing,
    Fault,
    LinkLost,
    Pulse,
    Recovering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
enum Fault {
    #[default]
    None,
    Imu,
    Timing,
    Power,
    Fallen,
    Emergency,
    Wheels,
    Saturated,
    Serial,
    MotorOutput,
    Observation,
}

impl State {
    fn balancing(self) -> bool {
        matches!(self, Self::Balancing | Self::LinkLost)
    }

    fn powered(self) -> bool {
        self.balancing() || matches!(self, Self::Pulse | Self::Recovering)
    }
}

/// The sole owner of motion authority. The 0327 direct profile can enter
/// balance at the first tick on battery power-on. No warm reset, reconnect or
/// command can recreate that opportunity until a new power-on.
#[derive(Default)]
pub struct Controller {
    state: State,
    fault: Fault,
    config: Config,
    imu: Attitude,
    wheels: Wheels,
    loops: Loops,
    direct: Option<direct::Direct>,
    link: Session,
    last_ms: Option<u32>,
    last_tx: Option<u32>,
    settled: u8,
    low_voltage: u8,
    jog: Option<jog::Jog>,
    recovery: recovery::Recovery,
}

impl Controller {
    pub fn new() -> Self {
        Self::default()
    }

    /// Only active balance uses the factory direction levels at zero duty.
    pub fn balancing(&self) -> bool {
        self.state.balancing()
            && !self
                .direct
                .as_ref()
                .is_some_and(direct::Direct::transient_paused)
    }

    #[inline(never)]
    fn lock(&mut self) {
        self.recovery.cancel(self.fault);
        if let Some(d) = self.direct.as_mut() {
            d.clear();
        }
        self.loops = Loops::default();
        self.settled = 0;
        if self.fault == Fault::None {
            self.state = if self.imu.calibrated() {
                State::Locked
            } else {
                State::Calibrating
            };
        }
    }

    #[inline(never)]
    fn trip(&mut self, fault: Fault) {
        // Preserve the primary failure until it is explicitly acknowledged.
        if self.fault == Fault::None || fault == Fault::Emergency || self.waiting_for_pickup() {
            self.fault = fault;
        }
        self.state = State::Fault;
        self.lock();
    }

    fn calibrate(&mut self) {
        self.fault = Fault::None;
        self.imu = Attitude::default();
        if let Some(d) = &mut self.direct {
            d.restart_calibration();
        }
        self.wheels = Wheels::default();
        self.lock();
    }

    #[inline(never)]
    fn permissions(&self, now: u32) -> u8 {
        let heartbeat = self.link.online(now)
            && self
                .direct
                .as_ref()
                .map_or(true, direct::Direct::drive_link_ready);
        let mut bits = 0x18 | (u8::from(heartbeat) << 2);
        if self.settled >= 40 && self.link.neutral(now) && self.recovery.cooled(now) {
            if matches!(self.state, State::Locked | State::LinkLost)
                && (self.imu.tilt_md - i32::from(self.config.gains[4]) * 10).abs() <= 1500
                && self.imu.rate.abs() <= 5000
            {
                bits |= 1;
            }
            if self.state == State::Locked && self.jog.as_ref().map_or(true, |j| j.ready(now)) {
                bits |= 2;
            }
        }
        bits
    }

    fn handle(&mut self, cmd: Command, s: &Sample) -> bool {
        let now = s.now_ms;
        let fresh = self.link.consume(cmd, now);
        if matches!(cmd.action, Action::Lock | Action::Emergency) {
            // A stop is always effective, even before the first report or
            // after a reconnect. A stale stop never rewinds the sequence.
            self.link.expire();
            if fresh {
                self.link.accepted(cmd, now);
            }
        } else if !fresh {
            return false;
        }
        match cmd.action {
            Action::Emergency => {
                if let Some(d) = self.direct.as_mut() {
                    d.disarm_manual();
                }
                self.trip(Fault::Emergency);
            }
            Action::Lock => {
                if let Some(d) = self.direct.as_mut() {
                    d.disarm_manual();
                }
                self.lock();
            }
            Action::Drive(target) => {
                if self.state == State::Balancing {
                    if let Some(d) = &mut self.direct {
                        if !d.accept_drive(target, self.link.neutral(now)) {
                            return false;
                        }
                        d.ascii_until_ms = None;
                        d.set_motion(target != [0; 2], self.config.gains[2]);
                    }
                    self.loops.set_target(target);
                } else if target != [0, 0] {
                    if self.recovering() {
                        self.lock();
                    }
                    return false;
                }
            }
            Action::Arm if self.permissions(now) & 1 != 0 => {
                if self.state == State::Locked {
                    self.loops = Loops::default();
                }
                self.state = State::Balancing;
            }
            Action::Recalibrate if !self.state.powered() && self.link.neutral(now) => {
                if let Some(d) = self.direct.as_mut() {
                    d.disarm_manual();
                }
                self.calibrate();
            }
            Action::Configure {
                config: mut cfg,
                include_ki,
            } if self.state == State::Locked && self.link.neutral(now) => {
                if self.direct.is_some()
                    && (cfg.angle_ki != 0 || cfg.flags & 32 != 0 || !cmd.direct_config)
                {
                    return false;
                }
                if !include_ki {
                    cfg.angle_ki = self.config.angle_ki;
                }
                let changed = cfg.flags != self.config.flags;
                self.config = cfg;
                self.settled = 0;
                if changed {
                    self.calibrate();
                }
            }
            Action::Recover(mode) if self.recovery_permissions(now) & (1 << (mode - 1)) != 0 => {
                self.start_recovery(*s, cmd.seq, mode);
            }
            Action::Pulse {
                index,
                sign,
                profile,
            } if self.permissions(now) & 2 != 0 => {
                let direction = sign * self.config.sign(index) as i16;
                self.jog = Some(jog::Jog::new(profile, cmd.seq, index, direction, *s));
                self.state = State::Pulse;
            }
            _ => return false,
        }
        if !matches!(cmd.action, Action::Lock | Action::Emergency) {
            self.link.accepted(cmd, now);
        }
        true
    }

    #[inline(never)]
    fn receive(&mut self, s: &Sample, bytes: &[u8]) {
        if s.link_error || bytes.len() > 32 {
            self.link.decoder = wire::Decoder::default();
            if let Some(d) = self.direct.as_mut() {
                d.ascii_remote.reset();
            }
            self.link.rejected = self.link.rejected.saturating_add(1);
            let smooth_tolerate = bytes.len() <= 32
                && self
                    .direct
                    .as_ref()
                    .is_some_and(|d| d.smooth.is_some() && d.autonomous);
            if !smooth_tolerate {
                self.link.expire();
                if let Some(d) = self
                    .direct
                    .as_mut()
                    .filter(|d| d.autonomous && bytes.len() <= 32)
                {
                    // USART3 is an optional source of motion targets. Losing a
                    // byte revokes steering immediately, including any previous
                    // neutral handshake. Keep the local feedback loop running.
                    d.lose_link(self.config.gains[2]);
                    self.loops.stop_motion();
                } else {
                    if self.state.powered() || self.waiting_for_pickup() {
                        self.trip(Fault::Serial);
                    }
                    return;
                }
            }
            // The UART drops the damaged byte and everything before it.
            // Parse fresh bytes after the gap so the next STOP isn't lost.
        }
        for &byte in bytes {
            let in_binary = self.link.decoder.in_frame();
            match self.link.decoder.push(byte) {
                Ok(None) => {}
                Ok(Some(cmd)) if self.handle(cmd, s) => continue,
                _ => {
                    self.link.rejected = self.link.rejected.saturating_add(1);
                    continue;
                }
            }
            if !in_binary && !self.link.decoder.in_frame() {
                let ascii_target = self
                    .direct
                    .as_mut()
                    .filter(|d| d.smooth.is_some() && d.autonomous)
                    .and_then(|d| d.ascii_remote.push(byte));
                if let Some(target) = ascii_target {
                    if self.state == State::Balancing && !self.link.online(s.now_ms) {
                        if let Some(d) = self.direct.as_mut() {
                            d.ascii_until_ms = (target != [0, 0]).then(|| {
                                s.now_ms.wrapping_add(direct::ASCII_REMOTE_TIMEOUT_MS)
                            });
                            d.set_motion(target != [0, 0], self.config.gains[2]);
                        }
                        self.loops.set_target(target);
                    }
                }
            }
        }
    }

    fn control(&mut self, s: Sample, dt_ms: i32) -> [i16; 2] {
        if self.recovering() {
            return self.recovery_control(s, dt_ms);
        }
        if self.state == State::Pulse {
            return self.jog_output(s);
        }
        if !self.state.balancing() && !self.waiting_for_pickup() {
            return [0; 2];
        }
        if self.direct.is_some() {
            return self.direct_control(s.now_ms, s.battery_mv);
        }
        let motors = self
            .loops
            .run(&self.imu, &self.wheels, self.config, dt_ms, s.battery_mv);
        if self.loops.saturated >= 30 {
            self.trip(Fault::Saturated);
        } else if self.loops.feedback_fault()
            || self.loops.stalled.iter().any(|n| *n >= 40)
            || self.loops.no_feedback.iter().any(|n| *n >= 120)
        {
            self.trip(Fault::Wheels);
        }
        if self.state.balancing() {
            motors
        } else {
            [0; 2]
        }
    }

    /// Supply one bounded, fresh sample, plus at most 32 bytes drained
    /// from the Bluetooth RX queue. Never block the next step on telemetry.
    pub fn step(&mut self, s: Sample, bytes: &[u8]) -> Output {
        self.step_inner(s, None, bytes)
    }

    #[inline(never)]
    pub(crate) fn begin_tick(&mut self, s: &Sample) -> (Option<u32>, u32) {
        let now = s.now_ms;
        let previous = self.last_ms.replace(now);
        let dt = previous.map_or(5, |t| now.wrapping_sub(t));
        if self.link.heartbeat.is_some() && !self.link.online(now) {
            self.link.expire();
            if self.state == State::Balancing {
                let autonomous = self.direct.as_ref().is_some_and(|d| d.autonomous);
                if let Some(d) = &mut self.direct {
                    d.lose_link(self.config.gains[2]);
                }
                self.loops.stop_motion();
                if !autonomous {
                    self.state = State::LinkLost;
                }
            } else if self.state == State::Pulse || self.recovering() {
                self.lock();
            }
        } else if !self.link.online(now) {
            let expired_ascii = self.direct.as_mut().is_some_and(|d| {
                if d.ascii_until_ms
                    .is_some_and(|until| (now.wrapping_sub(until) as i32) >= 0)
                {
                    d.ascii_until_ms = None;
                    d.set_motion(false, self.config.gains[2]);
                    true
                } else {
                    false
                }
            });
            if expired_ascii {
                self.loops.stop_motion();
            }
        }
        self.wheels.update(s.encoders, self.config);
        (previous, dt)
    }

    #[inline(never)]
    pub(crate) fn mid_tick(
        &mut self,
        s: &Sample,
        first_tick: bool,
        dt: u32,
        valid: bool,
        has_vm: bool,
        vm_mv: u16,
        supply_ready: bool,
        bytes: &[u8],
    ) -> bool {
        if first_tick {
            if let Some(d) = &mut self.direct {
                d.autonomous &= supply_ready;
                if d.autonomous {
                    self.state = State::Balancing;
                }
            }
        }
        self.low_voltage = if has_vm && vm_mv < 10200 {
            self.low_voltage.saturating_add(1)
        } else {
            0
        };
        let on_time = s.timing_ok && dt >= 4 && dt <= 6;
        let steady = if self.state == State::LinkLost {
            self.wheels.slow && self.wheels.speed.iter().all(|v| v.unsigned_abs() <= 3)
        } else {
            self.wheels.still
        };
        self.settled = if valid
            && on_time
            && supply_ready
            && steady
            && !self.wheels.fast
            && self.imu.calibrated()
            && self.imu.upright
        {
            self.settled.saturating_add(1)
        } else {
            0
        };
        if self.state == State::Calibrating && self.imu.calibrated() {
            self.state = State::Locked;
        }
        self.receive(s, bytes);
        on_time
    }

    #[inline(never)]
    pub(crate) fn finish_tick(&mut self, s: &Sample, motors: [i16; 2]) -> Output {
        let now = s.now_ms;
        let telemetry = if self.last_tx.map_or(true, |t| now.wrapping_sub(t) >= 100) {
            self.last_tx = Some(now);
            Some(self.telemetry(s, motors))
        } else {
            None
        };
        Output { motors, telemetry }
    }

    fn step_inner(&mut self, s: Sample, pose: Option<stock::Pose>, bytes: &[u8]) -> Output {
        let (previous, dt) = self.begin_tick(&s);
        let valid = if self.direct.is_some() {
            self.update_direct(&s, pose)
        } else {
            self.imu
                .update(s, self.config, dt.clamp(4, 6) as i32, self.wheels.still)
        };
        // USB alone can power logic with VM absent. Allow diagnostics but
        // require a valid 3S pack before any motor output. Direct 0327 mode
        // allows up to ADC full-scale (13.3 V) for freshly charged 3S packs
        // and component tolerances.
        let is_direct = self.direct.is_some();
        let supply_ready = if is_direct {
            s.battery_mv >= 10200 && s.battery_mv <= 13350
        } else {
            s.battery_mv >= 10500 && s.battery_mv <= 12900
        };
        let on_time = s.timing_ok && dt >= 4 && dt <= 6;
        if self.direct.is_none() {
            self.update_recovery_entry(s, valid && on_time && supply_ready);
        }
        let on_time = self.mid_tick(
            &s,
            previous.is_none(),
            dt,
            valid,
            true,
            s.battery_mv,
            supply_ready,
            bytes,
        );
        let autonomous = self.direct.as_ref().is_some_and(|d| d.autonomous);
        if !on_time {
            self.trip(Fault::Timing);
        } else if !valid {
            self.trip(Fault::Imu);
        } else if self.state.powered() || self.waiting_for_pickup() {
            let power_fault = if is_direct {
                // Debounce transient motor-reversal current sags and ignore
                // H-bridge regenerative voltage spikes up to ADC full-scale,
                // while cutting immediately if battery power is switched off.
                s.battery_mv < 6500 || s.battery_mv > 13350 || self.low_voltage >= 20
            } else {
                s.battery_mv < 9500 || s.battery_mv > 12900 || self.low_voltage >= 20
            };
            if power_fault {
                self.trip(Fault::Power);
            } else if self.wheels.fast && !autonomous {
                self.trip(Fault::Wheels);
            } else if self.imu.fallen && !autonomous && !self.permitted_rise_angle(s) {
                self.trip(Fault::Fallen);
            }
        }
        let motors = self.control(s, dt.clamp(4, 6) as i32);
        self.finish_tick(&s, motors)
    }

    #[inline(never)]
    fn telemetry(&mut self, s: &Sample, motors: [i16; 2]) -> [u8; TELEMETRY_LEN] {
        let mut data = self.link.header(self.config.flags);
        self.recovery.token = u16::from_le_bytes([data[6], data[7]]);
        data[8] = self.state as u8;
        data[9] = self.fault as u8;
        data[10..12].copy_from_slice(&s.battery_mv.to_le_bytes());
        let g = self.effective_gains();
        let words = [
            (self.imu.tilt_md / 10) as i16,
            (self.imu.rate / 100) as i16,
            self.wheels.speed[0],
            self.wheels.speed[1],
            motors[0],
            motors[1],
            g[0],
            g[1],
            g[2],
            g[3],
            g[4],
        ];
        for i in 0..11 {
            let [lo, hi] = words[i].to_le_bytes();
            data[12 + i * 2] = lo;
            data[13 + i * 2] = hi;
        }
        data[34] = (self.imu.count * 100 / CAL_SAMPLES) as u8;
        // Slot 0 was the legacy firmware. Slots 1..7 encode 0..12 in steps of two.
        data[35] = self.permissions(s.now_ms) | ((1 + self.config.angle_ki / 2) << 5);
        let crc = wire::crc16(&data[..38]);
        data[38..].copy_from_slice(&crc.to_le_bytes());
        data
    }
}

#[cfg(test)]
mod tests;

//! One-shot bench commands. Their duration and duty are fixed locally.
//! A report is diagnostic only and can never grant motion authority.
use super::{wire::crc16, Controller, Fault, PhaseCounts, Sample, State};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Profile {
    Standard,
    StartTest,
    Observation,
}

impl Profile {
    fn duty(self) -> i16 {
        match self {
            Self::Standard => 120,
            Self::StartTest | Self::Observation => 240,
        }
    }

    fn duration_ms(self) -> u32 {
        match self {
            Self::Standard => 100,
            Self::StartTest => 150,
            Self::Observation => 3000,
        }
    }

    fn cooldown_ms(self) -> u32 {
        match self {
            Self::Standard => 1000,
            Self::StartTest => 2000,
            Self::Observation => 6000,
        }
    }
}

pub(crate) struct Jog {
    profile: Profile,
    seq: u8,
    index: usize,
    target: i16,
    start: u32,
    initial: [u16; 2],
    min_vm: u16,
    checked: u16,
    cycles: u16,
    expired: bool,
    pending: bool,
    last_edge: u32,
    edges: u32,
}

impl Jog {
    pub fn new(profile: Profile, seq: u8, index: usize, sign: i16, s: Sample) -> Self {
        Self {
            profile,
            seq,
            index,
            target: profile.duty() * sign,
            start: s.now_ms,
            initial: s.encoders,
            min_vm: s.battery_mv,
            checked: 0,
            cycles: 0,
            expired: false,
            pending: true,
            last_edge: s.now_ms,
            edges: 0,
        }
    }

    pub fn ready(&self, now: u32) -> bool {
        now.wrapping_sub(self.start) >= self.profile.cooldown_ms()
    }

    fn report(&self, s: Sample, zero: bool) -> [u8; 24] {
        let mut data = [0u8; 24];
        data[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x81, self.seq, self.index as u8 + 1]);
        let ms = s.now_ms.wrapping_sub(self.start).min(u16::MAX as u32) as u16;
        for (dest, n) in data[6..20].chunks_exact_mut(2).zip([
            self.target as u16,
            ms,
            s.encoders[0].wrapping_sub(self.initial[0]),
            s.encoders[1].wrapping_sub(self.initial[1]),
            self.checked,
            self.cycles,
            self.min_vm,
        ]) {
            dest.copy_from_slice(&n.to_le_bytes());
        }
        data[20] = u8::from(zero) | (u8::from(self.expired) << 1);
        let crc = crc16(&data[..22]);
        data[22..].copy_from_slice(&crc.to_le_bytes());
        data
    }
}

impl Controller {
    /// Only the observation profile needs the separate EXTI capture.
    pub fn phase_target(&self) -> Option<usize> {
        self.jog
            .as_ref()
            .filter(|j| self.state == State::Pulse && j.profile == Profile::Observation)
            .map(|j| j.index)
    }

    /// Snapshot before the next control step. A single phase can show
    /// motion even when the signed timer count cancels out. This test is
    /// open loop: neither encoder can increase the requested duty.
    pub fn sample_phase(&mut self, now: u32, counts: PhaseCounts) {
        if self.phase_target().is_none() {
            return;
        }
        if let Some(jog) = self.jog.as_mut() {
            let edges = counts.edges();
            if counts.overflow || edges < jog.edges || edges - jog.edges > 48 {
                self.trip(Fault::Observation);
            } else if edges != jog.edges {
                jog.last_edge = now;
                jog.edges = edges;
            }
        }
    }

    pub(super) fn jog_output(&mut self, s: Sample) -> [i16; 2] {
        let now = s.now_ms;
        if let Some(index) = self.phase_target() {
            // A longer pulse must continuously receive fresh neutral drive
            // frames. A lost controller must not coast on the normal timeout.
            if !self
                .link
                .heartbeat
                .is_some_and(|t| now.wrapping_sub(t) < 150)
            {
                self.lock();
                return [0; 2];
            }
            let other = 1 - index;
            let transverse = if self.config.flags & 32 == 0 { 0 } else { 1 };
            let stalled = self.jog.as_ref().is_some_and(|j| {
                now.wrapping_sub(j.last_edge) >= 150
                    || (s.encoders[other].wrapping_sub(j.initial[other]) as i16).unsigned_abs() > 8
            });
            if stalled
                || self.imu.tilt_md.abs() > 8000
                || self.imu.rate.abs() > 45000
                || s.accel_mg[transverse].unsigned_abs() > 240
                || s.battery_mv < 10200
            {
                self.trip(Fault::Observation);
                return [0; 2];
            }
        }
        if self.link.online(now) {
            if let Some(jog) = self.jog.as_mut() {
                if now.wrapping_sub(jog.start) < jog.profile.duration_ms() {
                    let mut output = [0; 2];
                    output[jog.index] = jog.target;
                    return output;
                }
                jog.expired = true;
            }
        }
        self.lock();
        [0; 2]
    }

    /// True during a pulse and on the first step that turns it off.
    pub fn checking_jog(&self) -> bool {
        self.jog.as_ref().is_some_and(|j| j.pending)
    }

    /// Called after the BSP safety gate and GPIO readback with this step's
    /// sample. Raw free-running counts include every interval up to cutoff,
    /// without the orientation sign or the 40 ms telemetry sampling gaps.
    pub fn observe_jog(&mut self, s: Sample, pins_match: bool) -> Option<[u8; 24]> {
        let jog = self.jog.as_mut().filter(|j| j.pending)?;
        jog.min_vm = jog.min_vm.min(s.battery_mv);
        if self.state == State::Pulse {
            jog.cycles = jog.cycles.saturating_add(1);
            if pins_match {
                jog.checked = jog.checked.saturating_add(1);
            } else {
                self.trip(Fault::MotorOutput);
            }
            return None;
        }
        jog.pending = false;
        let report = jog.report(s, pins_match);
        if !pins_match {
            self.trip(Fault::MotorOutput);
        }
        Some(report)
    }
}

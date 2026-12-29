//! Fixed-capacity flight recorder for the direct balance controller.
//! Normal control records every 5 ms. A fault freezes the most recent
//! half-second, which can then be replayed over ordinary telemetry.

use super::{wire::crc16, Controller, State};

const SAMPLES: usize = 100;
const REPORTS: usize = 25;
const STRIDE: usize = 4;
const _: () = assert!(SAMPLES > (REPORTS - 1) * STRIDE);

#[derive(Default)]
pub struct Flight {
    prior: [i16; 2],
    // Group the ring as small arrays so Default is available in no_std.
    // Each entry contains seven words; no allocation or timestamp per entry.
    samples: [[[i16; 7]; REPORTS]; STRIDE],
    next: usize,
    len: usize,
    last_at: Option<u32>,
    fault: u8,
    report_index: usize,
}

const _: () = assert!(core::mem::size_of::<Flight>() <= 1550);

impl Flight {
    /// Called after the motor update. On a trip, save the previous command
    /// together with the sample that caused the trip (not the stopped PWM).
    pub fn observe(&mut self, ctrl: &Controller, now: u32, applied: [i16; 2]) {
        let Some(d) = ctrl.direct.as_ref() else {
            return;
        };
        if !ctrl.state.balancing() && ctrl.state != State::Fault {
            self.clear();
            return;
        }
        let fault = ctrl.fault as u8;
        if self.fault != 0 {
            if fault == self.fault {
                return;
            }
            self.clear();
        }
        let pwm = if fault == 0 { applied } else { self.prior };
        let values = [
            (ctrl.imu.tilt_md / 10) as i16,
            (d.pose.pitch * 100.) as i16,
            (ctrl.imu.rate / 100) as i16,
            ctrl.wheels.speed[0],
            ctrl.wheels.speed[1],
            pwm[0],
            pwm[1],
        ];
        if fault == 0 {
            self.record(now, values);
        } else {
            self.freeze(now, fault, values);
        }
        self.prior = applied;
    }

    /// Use only unused 24-byte extension slots, never delay control or
    /// consume the mode announcement used by every remote.
    pub fn next_report(&mut self, ctrl: &mut Controller) -> Option<[u8; 24]> {
        ctrl.recovery_report()
            .or_else(|| self.report(ctrl.recovery.token))
    }

    pub(super) fn record(&mut self, now: u32, values: [i16; 7]) {
        if self.fault == 0 {
            self.append(now, values);
        }
    }

    pub(super) fn freeze(&mut self, now: u32, fault: u8, values: [i16; 7]) {
        if self.fault != 0 || !(1..=10).contains(&fault) {
            return;
        }
        self.append(now, values);
        self.fault = fault;
        self.report_index = 0;
    }

    pub(super) fn report(&mut self, token: u16) -> Option<[u8; 24]> {
        if self.fault == 0 || self.len == 0 {
            return None;
        }
        let sequence = self.report_index;
        let distance = sequence * STRIDE;
        let index = (self.next + SAMPLES - 1 - distance) % SAMPLES;
        let values = self.samples[index / REPORTS][index % REPORTS];

        let mut data = [0u8; 24];
        data[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x85, self.fault, sequence as u8]);
        data[6..8].copy_from_slice(&token.to_le_bytes());
        for (dest, value) in data[8..22].chunks_exact_mut(2).zip(values) {
            dest.copy_from_slice(&value.to_le_bytes());
        }
        let crc = crc16(&data[..22]);
        data[22..].copy_from_slice(&crc.to_le_bytes());

        let count = (self.len - 1) / STRIDE + 1;
        self.report_index = (sequence + 1) % count;
        Some(data)
    }

    pub fn clear(&mut self) {
        self.prior = [0; 2];
        self.next = 0;
        self.len = 0;
        self.last_at = None;
        self.fault = 0;
        self.report_index = 0;
    }

    fn append(&mut self, now: u32, values: [i16; 7]) {
        if let Some(previous) = self.last_at {
            let elapsed = now.wrapping_sub(previous);
            if elapsed == 0 {
                // The control path may record the sample and then trip
                // during the same tick. The fault's values take precedence.
                let previous_index = (self.next + SAMPLES - 1) % SAMPLES;
                self.samples[previous_index / REPORTS][previous_index % REPORTS] = values;
                return;
            }
            if !(4..=6).contains(&elapsed) {
                // A gap is not a 5 ms sample. Only advertise uninterrupted
                // history with the report's implicit 20 ms spacing.
                self.next = 0;
                self.len = 0;
            }
        }
        self.samples[self.next / REPORTS][self.next % REPORTS] = values;
        self.next = (self.next + 1) % SAMPLES;
        self.len = (self.len + 1).min(SAMPLES);
        self.last_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(n: i16) -> [i16; 7] {
        [n, -n, n + 16, n - 16, -300, 400, i16::MIN]
    }

    fn check(flight: &mut Flight, token: u16, fault: u8, sequence: u8, expected: [i16; 7]) {
        let frame = flight.report(token).expect("frozen sample");
        assert_eq!(&frame[..6], &[0xa5, 0x5a, 1, 0x85, fault, sequence]);
        assert_eq!(u16::from_le_bytes([frame[6], frame[7]]), token);
        for (word, expected) in frame[8..22].chunks_exact(2).zip(expected) {
            assert_eq!(i16::from_le_bytes([word[0], word[1]]), expected);
        }
        assert_eq!(
            u16::from_le_bytes([frame[22], frame[23]]),
            crc16(&frame[..22])
        );
    }

    #[test]
    fn freeze_first_sample_and_ignore_later_records() {
        let mut flight = Flight::default();
        assert!(flight.report(1).is_none());
        flight.freeze(100, 4, values(1));
        flight.record(105, values(2));
        flight.freeze(110, 7, values(3));
        check(&mut flight, 0x1234, 4, 0, values(1));
        check(&mut flight, 0xabcd, 4, 0, values(1));
    }

    #[test]
    fn same_tick_fault_replaces_latest_sample() {
        let mut flight = Flight::default();
        for i in 0..=8 {
            flight.record(i as u32 * 5, values(i));
        }
        flight.freeze(40, 6, values(100));
        check(&mut flight, 1, 6, 0, values(100));
        check(&mut flight, 2, 6, 1, values(4));
        check(&mut flight, 3, 6, 2, values(0));
        check(&mut flight, 4, 6, 0, values(100));
    }

    #[test]
    fn full_ring_wraps_in_time_and_storage() {
        let mut flight = Flight::default();
        let start = u32::MAX - 40;
        for i in 0..124 {
            flight.record(start.wrapping_add(i as u32 * 5), values(i));
        }
        flight.freeze(start.wrapping_add(124 * 5), 7, values(124));
        for sequence in 0..25 {
            check(
                &mut flight,
                0xffff - u16::from(sequence),
                7,
                sequence,
                values(124 - i16::from(sequence) * 4),
            );
        }
        check(&mut flight, 5, 7, 0, values(124));
    }

    #[test]
    fn clear_discards_all_frozen_and_old_history() {
        let mut flight = Flight::default();
        for i in 0..12 {
            flight.record(i as u32 * 5, values(i));
        }
        flight.freeze(60, 2, values(12));
        check(&mut flight, 1, 2, 0, values(12));
        flight.clear();
        assert!(flight.report(2).is_none());
        flight.record(500, values(50));
        flight.freeze(505, 1, values(51));
        check(&mut flight, 3, 1, 0, values(51));
        check(&mut flight, 4, 1, 0, values(51));
    }

    #[test]
    fn jitter_is_allowed_but_missing_samples_are_never_fabricated() {
        let mut flight = Flight::default();
        for (time, n) in [(0, 0), (4, 1), (10, 2), (14, 3), (20, 4)] {
            flight.record(time, values(n));
        }
        flight.freeze(20, 3, values(5));
        check(&mut flight, 1, 3, 0, values(5));
        check(&mut flight, 2, 3, 1, values(0));
        flight.clear();
        for (time, n) in [(0, 0), (5, 1), (10, 2), (15, 3), (20, 4)] {
            flight.record(time, values(n));
        }
        flight.freeze(45, 2, values(9));
        check(&mut flight, 1, 2, 0, values(9));
        check(&mut flight, 2, 2, 0, values(9));
    }
}

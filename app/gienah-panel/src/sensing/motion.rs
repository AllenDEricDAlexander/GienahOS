//! Calibrate unfiltered measurements. Never normalize a live vector to 1 g:
//! that would remove linear acceleration. Opposite faces independently give
//! the midpoint (offset) and half-span (sensitivity) of each axis.

use super::{kalman::Kalman, storage::Record, PERIOD_TICKS};
use gienah_drivers::MotionSample;

const ZERO_SAMPLES: u8 = 60;
const FACE_SAMPLES: u8 = 40;
const ALL: u8 = 0x3f;
const NAMES: [&str; 6] = ["X+", "X-", "Y+", "Y-", "Z+", "Z-"];

fn rounded(n: i32, d: i32) -> i32 {
    (n + n.signum() * (d / 2)) / d
}

fn correct(value: i32, negative: i16, positive: i16) -> i32 {
    let (lo, hi) = (i32::from(negative), i32::from(positive));
    rounded((2 * value - lo - hi) * 1000, hi - lo)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Boot,
    Zero,
    Six,
    Idle,
}

// Check the range over the entire window, not just neighboring differences:
// a slow tilt must not be mistaken for a stationary board.
struct Window {
    count: u8,
    min: [i32; 6],
    max: [i32; 6],
    sum: [i32; 6],
}

impl Window {
    const fn new() -> Self {
        Self {
            count: 0,
            min: [i32::MAX; 6],
            max: [i32::MIN; 6],
            sum: [0; 6],
        }
    }

    fn add(&mut self, s: MotionSample) {
        for (i, v) in s.accel_mg.into_iter().chain(s.gyro_mdps).enumerate() {
            self.min[i] = self.min[i].min(v);
            self.max[i] = self.max[i].max(v);
            if self.max[i] - self.min[i] > if i < 3 { 32 } else { 1200 } {
                *self = Self::new();
                return;
            }
            self.sum[i] += v;
        }
        self.count += 1;
    }

    fn mean(&self, first: usize) -> [i16; 3] {
        core::array::from_fn(|i| rounded(self.sum[first + i], self.count.into()) as i16)
    }
}

struct Faces {
    mask: u8,
    means: [[i16; 3]; 6],
}

impl Faces {
    const fn new() -> Self {
        Self {
            mask: 0,
            means: [[0; 3]; 6],
        }
    }

    fn endpoint(&self, axis: usize) -> (i16, i16) {
        (self.means[2 * axis + 1][axis], self.means[2 * axis][axis])
    }

    fn aligned(&self, v: [i32; 3], axis: usize) -> bool {
        (0..3).all(|i| {
            if i == axis {
                return true;
            }
            // Until both ends of a transverse axis are known, allow a
            // substantial DC offset. Recheck *every* face after fitting.
            let pair = 3 << (2 * i);
            if self.mask & pair != pair {
                v[i].abs() <= 300
            } else {
                let (lo, hi) = self.endpoint(i);
                correct(v[i], lo, hi).abs() <= 125
            }
        })
    }

    fn identify(&self, v: [i32; 3]) -> Option<usize> {
        let i = (0..3).find(|&i| (650..=1350).contains(&v[i].abs()))?;
        self.aligned(v, i).then_some(2 * i + usize::from(v[i] < 0))
    }

    fn accept(&mut self, face: usize, mean: [i16; 3], gyro: [i16; 3]) -> Option<Record> {
        self.means[face] = mean;
        self.mask |= 1 << face;
        // A bad pair must not become the reference for later alignments.
        let axis = face / 2;
        let pair = 3 << (2 * axis);
        let (lo, hi) = self.endpoint(axis);
        if self.mask & pair == pair && !Record::valid_pair(lo, hi) {
            self.mask &= !pair;
        }
        if self.mask != ALL {
            return None;
        }
        let record = Record {
            negative: core::array::from_fn(|i| self.endpoint(i).0),
            positive: core::array::from_fn(|i| self.endpoint(i).1),
            gyro,
        };
        // Discard only suspect pairs/poses; the previously active calibration
        // remains in use until a whole new set passes all checks.
        let mut reject = 0;
        for (index, v) in self.means.iter().enumerate() {
            if !self.aligned(v.map(i32::from), index / 2) {
                reject |= 1 << index;
            }
        }
        self.mask &= !reject;
        if self.mask != ALL {
            return None;
        }
        if !record.valid() {
            self.mask = 0;
            return None;
        }
        Some(record)
    }
}

pub(super) struct Processor {
    phase: Phase,
    last: Option<u32>,
    window: Window,
    faces: Faces,
    current: Option<usize>,
    bias: Option<[i16; 3]>,
    active: Option<Record>,
    filter: Kalman,
}

#[derive(Clone, Copy)]
pub(super) struct Status {
    phase: Phase,
    pub mask: u8,
    pub current: &'static str,
    pub stable: u8,
    pub bias: Option<[i16; 3]>,
    pub record: Option<Record>,
}

impl Status {
    pub fn gyro(&self) -> &'static str {
        if matches!(self.phase, Phase::Boot | Phase::Zero) {
            "waiting"
        } else if self.bias.is_some() {
            "ready"
        } else {
            "raw"
        }
    }

    pub fn accel(&self) -> &'static str {
        if self.phase == Phase::Six {
            "collecting"
        } else if self.record.is_some() {
            "ready"
        } else {
            "raw"
        }
    }

    pub fn busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn heading(&self) -> &'static str {
        match self.phase {
            Phase::Boot | Phase::Zero => "GYRO ZERO",
            Phase::Six => [
                "CAL 0/6", "CAL 1/6", "CAL 2/6", "CAL 3/6", "CAL 4/6", "CAL 5/6", "CAL 6/6",
            ][self.mask.count_ones() as usize],
            Phase::Idle if self.record.is_some() => "MPU6050 OK",
            Phase::Idle => "MPU6050",
        }
    }
}

impl Processor {
    pub const fn new() -> Self {
        Self {
            phase: Phase::Boot,
            last: None,
            window: Window::new(),
            faces: Faces::new(),
            current: None,
            bias: None,
            active: None,
            filter: Kalman::new(),
        }
    }

    pub fn restore(&mut self, record: Record) {
        // Use the saved bias while waiting for a fresh stationary window.
        self.active = Some(record);
        self.bias = Some(record.gyro);
    }

    pub fn status(&self) -> Status {
        let collecting = self.phase == Phase::Six;
        Status {
            phase: self.phase,
            mask: if collecting {
                self.faces.mask
            } else if self.active.is_some() {
                ALL
            } else {
                0
            },
            current: self.current.map_or("-", |i| NAMES[i]),
            stable: self.window.count,
            bias: self.bias,
            record: self.active,
        }
    }

    pub fn request(&mut self, command: &str) -> &'static str {
        let (phase, reply) = match command {
            "cancel" => (Phase::Idle, "calibration cancelled"),
            "zero" => (Phase::Zero, "zero started"),
            "six" if self.bias.is_some() && self.phase == Phase::Idle => {
                (Phase::Six, "six started")
            }
            _ => return "wait for gyro=ready or run sensors zero",
        };
        self.phase = phase;
        self.window = Window::new();
        self.faces = Faces::new();
        self.current = None;
        reply
    }

    pub fn interrupt(&mut self) {
        self.last = None;
        self.filter = Kalman::new();
        self.window = Window::new();
        self.current = None;
    }

    fn collect(&mut self, s: MotionSample) {
        let gyro = self.bias.unwrap_or([0; 3]);
        // Be conservative on automatic startup. An explicit stationary zero
        // can recover even if the saved bias no longer matches this sensor.
        // Do not train the bias continuously: constant yaw and a static offset
        // cannot be distinguished by an accelerometer alone.
        let still = (0..3).all(|i| {
            let rate = s.gyro_mdps[i];
            rate.abs() <= 20_000
                && match self.phase {
                    Phase::Zero => true,
                    Phase::Boot if self.bias.is_none() => rate.abs() <= 5000,
                    _ => (rate - i32::from(gyro[i])).abs() <= 1200,
                }
        });
        let norm2: i32 = s.accel_mg.iter().map(|x| x * x).sum();
        if !still || !(650 * 650..=1350 * 1350).contains(&norm2) {
            self.window = Window::new();
            self.current = None;
            return;
        }
        match self.phase {
            Phase::Boot | Phase::Zero => {
                self.window.add(s);
                if self.window.count == ZERO_SAMPLES {
                    let mean = self.window.mean(3);
                    self.bias = Some(mean);
                    if let Some(record) = &mut self.active {
                        record.gyro = mean;
                    }
                    self.phase = Phase::Idle;
                }
            }
            Phase::Six => {
                let next = self.faces.identify(s.accel_mg);
                if next != self.current {
                    self.window = Window::new();
                    self.current = next;
                }
                let Some(face) = next else { return };
                if self.faces.mask & (1 << face) != 0 {
                    return;
                }
                self.window.add(s);
                if self.window.count == FACE_SAMPLES {
                    if let Some(record) = self.faces.accept(face, self.window.mean(0), gyro) {
                        self.active = Some(record);
                        self.phase = Phase::Idle;
                    }
                    self.window = Window::new();
                }
            }
            Phase::Idle => return,
        }
        if self.phase == Phase::Idle {
            self.interrupt();
        }
    }

    pub fn update(&mut self, now: u32, mut raw: MotionSample) -> MotionSample {
        if self
            .last
            .is_some_and(|last| now.wrapping_sub(last) > PERIOD_TICKS * 2)
        {
            self.interrupt();
        }
        if self.phase != Phase::Idle {
            self.collect(raw);
        }
        self.last = Some(now);
        for i in 0..3 {
            if let Some(record) = self.active {
                raw.accel_mg[i] = correct(raw.accel_mg[i], record.negative[i], record.positive[i]);
            }
            if let Some(bias) = self.bias {
                raw.gyro_mdps[i] -= i32::from(bias[i]);
            }
        }
        self.filter.update(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIAS: [i32; 3] = [-2300, -430, -1200];
    const POSES: [[i32; 3]; 6] = [
        [1000, -30, -150],
        [-960, -30, -150],
        [20, 1000, -150],
        [20, -1060, -150],
        [20, -30, 850],
        [20, -30, -1150],
    ];

    fn sample(accel_mg: [i32; 3]) -> MotionSample {
        MotionSample {
            accel_mg,
            gyro_mdps: BIAS,
            temp_centi_c: 2200,
        }
    }

    fn run(p: &mut Processor, s: MotionSample, n: u8) -> MotionSample {
        let mut result = s;
        for _ in 0..n {
            let tick = p.last.unwrap_or(0).wrapping_add(PERIOD_TICKS);
            result = p.update(tick, s);
        }
        result
    }

    fn ready() -> Processor {
        let mut p = Processor::new();
        p.last = Some(u32::MAX - 500);
        let value = run(&mut p, sample(POSES[4]), ZERO_SAMPLES);
        assert_eq!(value.gyro_mdps, [0; 3]);
        assert_eq!(value.accel_mg, POSES[4]);
        assert_eq!(p.status().gyro(), "ready");
        p
    }

    #[test]
    fn no_zero_during_rotation_slow_tilt_or_interrupted_sampling() {
        let mut p = Processor::new();
        let mut moving = sample(POSES[4]);
        moving.gyro_mdps[0] = 67000;
        run(&mut p, moving, 90);
        assert_eq!(p.status().stable, 0);
        for i in 0..100 {
            let mut s = sample(POSES[4]);
            s.accel_mg[0] += i;
            run(&mut p, s, 1);
        }
        assert_eq!(p.status().bias, None);
        p.interrupt();
        let s = sample(POSES[4]);
        run(&mut p, s, ZERO_SAMPLES - 1);
        p.update(p.last.unwrap().wrapping_add(500), s);
        assert_eq!(p.status().stable, 1);
        assert_eq!(p.status().gyro(), "waiting");
        run(&mut p, s, ZERO_SAMPLES - 1);
        assert_eq!(p.status().gyro(), "ready");
        assert_eq!(run(&mut p, moving, 75).gyro_mdps[0], 69_300);
    }

    #[test]
    fn arbitrary_order_and_duplicates_do_not_change_the_six_face_fit() {
        let mut p = ready();
        assert_eq!(p.request("six"), "six started");
        run(&mut p, sample([700, 710, -150]), FACE_SAMPLES);
        assert_eq!(p.status().mask, 0);
        for index in [3, 3, 5, 1, 4, 2] {
            run(&mut p, sample(POSES[index]), FACE_SAMPLES);
        }
        assert_eq!(p.status().mask.count_ones(), 5);
        assert!(p.active.is_none());
        run(&mut p, sample(POSES[0]), FACE_SAMPLES);
        let record = p.active.unwrap();
        assert_eq!(record.positive, [1000, 1000, 850]);
        assert_eq!(record.negative, [-960, -1060, -1150]);
        for (i, v) in POSES.iter().enumerate() {
            p.interrupt();
            let mut expected = [0; 3];
            expected[i / 2] = if i % 2 == 0 { 1000 } else { -1000 };
            assert_eq!(run(&mut p, sample(*v), 1).accel_mg, expected);
        }
        p.interrupt();
        assert_eq!(
            run(&mut p, sample([510, -545, 1350]), 1).accel_mg,
            [500, -500, 1500]
        );
        p.request("six");
        run(&mut p, sample(POSES[0]), FACE_SAMPLES);
        p.request("cancel");
        assert_eq!(p.status().record, Some(record));
        assert_eq!(p.status().accel(), "ready");
    }

    #[test]
    fn invalid_pair_and_off_axis_samples_can_be_replaced() {
        let mut p = ready();
        p.request("six");
        for v in [[700, -30, -150], [-700, -30, -150]] {
            run(&mut p, sample(v), FACE_SAMPLES);
        }
        assert_eq!(p.status().mask, 0);
        // First face appears plausible until the Z offset is known.
        run(&mut p, sample([1000, -30, 40]), FACE_SAMPLES);
        for v in &POSES[1..] {
            run(&mut p, sample(*v), FACE_SAMPLES);
        }
        assert_eq!(p.status().mask, ALL & !1);
        assert!(p.active.is_none());
        run(&mut p, sample(POSES[0]), FACE_SAMPLES);
        assert!(p.active.unwrap().valid());
    }

    #[test]
    fn saved_bias_is_used_until_stationary_and_manual_zero_can_recover_large_drift() {
        let mut p = Processor::new();
        let old = Record {
            negative: [-960, -1060, -1150],
            positive: [1000, 1000, 850],
            gyro: [20_000, 0, 0],
        };
        p.restore(old);
        let mut s = sample(POSES[4]);
        s.gyro_mdps = [21_000, 0, 0];
        let before = run(&mut p, s, 90);
        assert_eq!(before.gyro_mdps, [1000, 0, 0]);
        assert_eq!(before.accel_mg, [0, 0, 1000]);
        assert_eq!(p.status().record, Some(old));
        p.request("zero");
        run(&mut p, s, 90);
        assert_eq!(p.status().stable, 0);
        run(&mut p, sample(POSES[4]), ZERO_SAMPLES);
        assert_eq!(p.status().bias, Some(BIAS.map(|v| v as i16)));
        assert!(p.active.unwrap().valid());
        assert_eq!(p.active.unwrap().positive, old.positive);
    }
}

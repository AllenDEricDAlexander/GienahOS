//! Qualification of the MPU6050's own bias estimate. This code observes
//! the DMP; it never subtracts another bias or learns an angle setpoint.
use super::{stock::Pose, Sample, CAL_SAMPLES};

const QUIET_MS: u32 = 1500;
const AUTO_BIAS_MS: u32 = 9000;
const MIN_FRAMES: u16 = 120; // 100 Hz nominal, allow a little sample jitter
const MAX_SPAN_DEG: f32 = 0.20;
const MAX_MEAN_ABS_MDPS: u32 = 500;

#[derive(Default)]
pub(super) struct Calibration {
    // The DMP can still be correcting gyro offsets at the end of its
    // nominal warmup. Never infer convergence from this timestamp alone.
    still_since: Option<u32>,
    window: Option<Window>,
}

struct Window {
    start: u32,
    frames: u16,
    low: [f32; 2],
    high: [f32; 2],
    sum: [u32; 3],
}

impl Window {
    fn new(now: u32, angles: [f32; 2]) -> Self {
        Self {
            start: now,
            frames: 0,
            low: angles,
            high: angles,
            sum: [0; 3],
        }
    }

    fn observe(&mut self, angles: [f32; 2], rates: [i32; 3]) -> bool {
        for (i, value) in angles.into_iter().enumerate() {
            self.low[i] = self.low[i].min(value);
            self.high[i] = self.high[i].max(value);
            if self.high[i] - self.low[i] > MAX_SPAN_DEG {
                return false;
            }
        }
        self.frames = self.frames.saturating_add(1);
        for (sum, rate) in self.sum.iter_mut().zip(rates) {
            *sum = sum.saturating_add(rate.unsigned_abs());
            if self.frames >= 10 && *sum > u32::from(self.frames) * MAX_MEAN_ABS_MDPS {
                return false;
            }
        }
        true
    }
}

pub(super) fn gravity_ok(accel: [i32; 3]) -> bool {
    // DMP FIFO acceleration is bounded by +/-2 g at this range.
    let [x, y, z] = accel;
    (850 * 850..=1150 * 1150).contains(&(x * x + y * y + z * z))
}

impl Calibration {
    // Return a progress value in the same units as Attitude::count.
    // Check motion every 5 ms, but only credit real FIFO samples.
    pub(super) fn update(
        &mut self,
        s: Sample,
        pose: Pose,
        still: bool,
        fresh: bool,
        auto_bias: bool,
    ) -> Option<i32> {
        if !still || !gravity_ok(s.accel_mg) || s.gyro_mdps.iter().any(|v| v.abs() > 5000) {
            *self = Self::default();
            return Some(0);
        }
        if !fresh {
            return None;
        }
        let now = s.now_ms;
        let elapsed = now.wrapping_sub(*self.still_since.get_or_insert(now));
        let angles = [pose.roll, pose.pitch];
        // Only warmup, not the final convergence window, can contain a
        // stationary 1.5 dps bias such as the one seen on this vehicle.
        let total = if auto_bias { AUTO_BIAS_MS } else { QUIET_MS };
        let warmup = total - QUIET_MS;
        if elapsed < warmup || s.gyro_mdps.iter().any(|v| v.abs() > 1000) {
            self.window = None;
        } else {
            let window = self.window.get_or_insert_with(|| Window::new(now, angles));
            if !window.observe(angles, s.gyro_mdps) {
                self.window = None;
            }
        }
        let credit = self.window.as_ref().map_or(0, |w| {
            let time = now.wrapping_sub(w.start).min(QUIET_MS);
            let evidence = u32::from(w.frames.min(MIN_FRAMES)) * QUIET_MS / u32::from(MIN_FRAMES);
            time.min(evidence)
        });
        let qualified = elapsed.min(warmup) + credit;
        Some((qualified * CAL_SAMPLES as u32 / total) as i32)
    }
}

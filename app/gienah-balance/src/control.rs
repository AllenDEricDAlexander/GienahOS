//! Fixed-point observer and 0327-style parallel PD + PI for the Cortex-M3.
use super::{wire::Config, Sample};

pub const CAL_SAMPLES: i32 = 300;
pub const DUTY_LIMIT: i32 = 650;

/// atan2 in millidegrees. On the near-upright branch use a cubic
/// correction instead of linking a software floating-point math library.
fn angle(y: i32, z: i32) -> i32 {
    let (a, b) = (y.abs(), z.abs());
    let r = a.min(b) * 1000 / a.max(b).max(1);
    // atan(x) ~= pi/4*x - x*(|x|-1)*(0.2447+0.0663*|x|).
    let first = 45 * r + ((r * (1000 - r) / 100) * (14020 + 38 * r / 10)) / 10000;
    let acute = if a <= b { first } else { 90000 - first };
    let magnitude = if z < 0 { 180000 - acute } else { acute };
    if y < 0 {
        -magnitude
    } else {
        magnitude
    }
}

#[derive(Default)]
pub(crate) struct Attitude {
    pub tilt_md: i32,
    pub rate: i32,
    pub count: i32,
    pub upright: bool,
    pub fallen: bool,
    sum: i32,
    bias: i32,
    min: i32,
    max: i32,
}

impl Attitude {
    pub fn calibrated(&self) -> bool {
        self.count == CAL_SAMPLES
    }

    pub fn update(&mut self, s: Sample, cfg: Config, dt: i32, still: bool) -> bool {
        if !s.imu_ok
            || s.accel_mg.iter().any(|a| a.unsigned_abs() > 2010)
            || s.gyro_mdps.iter().any(|w| w.unsigned_abs() > 2_010_000)
        {
            return false;
        }
        let [x, y, z] = s.accel_mg;
        // The factory DMP rotated X and Y by 180° about Z. Keep the
        // original X convention, and offer a Y-axis mount and polarity.
        let (lateral, transverse, gyro) = if cfg.flags & 32 == 0 {
            (-y, x, -s.gyro_mdps[0])
        } else {
            (x, y, -s.gyro_mdps[1])
        };
        let sign = cfg.sign(4);
        let accel = angle(lateral, z) * sign;
        let norm = x * x + y * y + z * z;
        if norm < 150 * 150 {
            return false;
        }
        if !self.calibrated() {
            self.tilt_md = accel;
            self.rate = gyro * sign;
            if self.count == 0 {
                self.min = gyro;
                self.max = gyro;
            }
            self.min = self.min.min(gyro);
            self.max = self.max.max(gyro);
            if !still
                || !(900 * 900..=1100 * 1100).contains(&norm)
                || s.gyro_mdps.iter().any(|w| w.abs() > 5000)
                || self.max - self.min > 2500
            {
                self.count = 0;
                self.sum = 0;
                return true;
            }
            self.count += 1;
            self.sum += gyro;
            if self.calibrated() {
                self.bias = self.sum / CAL_SAMPLES;
                self.rate = 0;
            }
        } else {
            self.rate = (gyro - self.bias) * sign;
            self.tilt_md += self.rate * dt / 1000;
            // Reduce the effect of linear acceleration on the gravity estimate.
            if (800 * 800..=1200 * 1200).contains(&norm) {
                let error = wrap(accel - self.tilt_md);
                self.tilt_md += error * dt / 350;
            }
            self.tilt_md = wrap(self.tilt_md);
        }
        let trim = i32::from(cfg.gains[4]) * 10;
        self.upright = (self.tilt_md - trim).abs() <= 4000
            && (accel - trim).abs() <= 6000
            && (900 * 900..=1100 * 1100).contains(&norm)
            && transverse.abs() < 120
            && self.rate.abs() < 10000;
        self.fallen = self.tilt_md.abs() > 30000
            || z < 250
            || transverse.abs() > 650
            || self.rate.abs() > 450000;
        true
    }
}

fn wrap(value: i32) -> i32 {
    if value > 180000 {
        value - 360000
    } else if value < -180000 {
        value + 360000
    } else {
        value
    }
}

#[derive(Default)]
pub(crate) struct Wheels {
    last: Option<[u16; 2]>,
    ticks: u8,
    sum: [i32; 2],
    pub speed: [i16; 2],
    pub still: bool,
    pub moved: [bool; 2],
    pub delta: [i32; 2],
    pub slow: bool,
    pub fast: bool,
    pub updated: bool,
}

impl Wheels {
    /// Limit the *commanded* voltage; there is no winding-current sensor.
    /// Extra rolling headroom requires fresh motion on BOTH encoders, in
    /// the commanded direction, in both the last sample and speed window.
    pub fn duty_budget(&self, request: i32, battery_mv: u16, launch: bool) -> i32 {
        let dir = request.signum();
        let [left, right] = self.speed.map(|v| i32::from(v) * dir);
        let fresh = self.delta.map(|v| v * dir);
        let rolling = if left.min(right) * 2 >= left.max(right) {
            left.min(right)
                .min(8 * fresh[0].min(fresh[1]))
                .clamp(0, 180)
        } else {
            0
        };
        // GB37: no-load 330 rpm, 1320 quadrature edges/revolution.
        // Derate the nominal 41 mV per 40 ms count to 24. Don't assume
        // rolling voltage during braking, an encoder dropout or startup.
        let mv = if launch { 3200 } else { 2100 + 24 * rolling };
        DUTY_LIMIT.min(mv * 1000 / i32::from(battery_mv.max(1)))
    }

    pub fn update(&mut self, raw: [u16; 2], cfg: Config) {
        let prev = self.last.replace(raw).unwrap_or(raw);
        self.still = true;
        self.slow = true;
        self.fast = false;
        self.ticks += 1;
        self.updated = self.ticks == 8;
        for i in 0..2 {
            let delta = raw[i].wrapping_sub(prev[i]) as i16 as i32 * cfg.sign(i + 2);
            self.delta[i] = delta;
            self.moved[i] = delta != 0;
            self.still &= delta == 0;
            self.slow &= delta.abs() <= 1;
            self.fast |= delta.abs() > 140;
            self.sum[i] += delta;
            if self.updated {
                self.fast |= self.sum[i].abs() > 500;
                self.speed[i] = self.sum[i].clamp(-32767, 32767) as i16;
                self.sum[i] = 0;
            }
        }
        if self.updated {
            self.ticks = 0;
        }
    }
}

/// Inner angle loop. All terms are computed in integer units. The D
/// branch uses measured gyro rate so setpoint changes cannot kick it.
#[derive(Default)]
struct AnglePid {
    filtered_rate: i32, // millidegrees / second
    integral: i32,      // millionths of one permille of duty
}

impl AnglePid {
    fn step(&mut self, error: i32, rate: i32, dt: i32, cfg: Config, holding: bool) -> i32 {
        let kp = i32::from(cfg.gains[0]);
        let kd = i32::from(cfg.gains[1]);
        let ki = i32::from(cfg.angle_ki);
        // Backward-Euler low-pass (5 ms). Blend to direct rate on fast
        // tilts, without delaying the unfiltered independent fall check.
        self.filtered_rate += (rate - self.filtered_rate) * dt / (5 + dt);
        let weight = ((rate.abs() - 20_000) / 100).clamp(0, 400);
        let damped = self.filtered_rate + (rate - self.filtered_rate) * weight / 400;
        // One permille = one TIM2 count. The 0327 gains use degrees and
        // the MPU's ±2000 dps scale (16.4 LSB/dps). Both signals here
        // already share the measured forward sign. Use centi-permille.
        let pd = (i64::from(kp) * i64::from(error) * 500 + i64::from(kd) * i64::from(damped) * 82)
            / 50_000;
        let pd = pd as i32;
        // Only trim a small static offset. Do not compete with the speed
        // integrator while travelling, steering or recovering a large tilt.
        if ki == 0 || !holding || error.abs() > 1500 || rate.abs() > 12_000 {
            self.integral = 0;
        } else {
            let mut candidate = self.integral;
            if error.abs() >= 60 {
                candidate = (candidate + error * dt * ki).clamp(-18_000_000, 18_000_000);
            } else {
                candidate -= candidate * dt / 1000;
            }
            if (pd + candidate / 10_000).abs() < DUTY_LIMIT * 100
                || candidate.abs() < self.integral.abs()
            {
                self.integral = candidate;
            }
        }
        (pd + self.integral / 10_000) / 100
    }
}

#[derive(Default)]
pub(crate) struct Loops {
    pub target: [i16; 2],
    speed: SpeedPi,
    heading: i32,
    angle: AnglePid,
    previous: [i32; 2],
    inconsistent: u8,
    pub saturated: u8,
    pub stalled: [u8; 2],
    pub no_feedback: [u8; 2],
}

fn approach(value: i32, target: i32, step: i32) -> i32 {
    value + (target - value).clamp(-step, step)
}

/// Both encoders are positive towards the front. Values are milli-counts
/// so the 0.7/0.3 filter retains fractional pulses at low speed.
#[derive(Default)]
struct SpeedPi {
    filtered: i32,
    position: i32,
    output: i32,
}

impl SpeedPi {
    fn update(&mut self, sum: i32, command: i16, integrate: bool, cfg: Config) {
        self.filtered = (7 * self.filtered + 3000 * sum) / 10;
        // The command goes into the position accumulator, not the
        // derivative. Move the axle back first to initiate a forward lean.
        let delta = self.filtered - i32::from(command) * 800;
        let next = (self.position + delta).clamp(-3_000_000, 3_000_000);
        if integrate || next.abs() < self.position.abs() {
            self.position = next;
        }
        let p = i64::from(self.filtered) * i64::from(cfg.gains[2]) * 10;
        let i = i64::from(self.position) * i64::from(cfg.gains[3]);
        self.output = ((p + i) / 1_000_000) as i32;
    }
}

impl Loops {
    pub fn set_target(&mut self, next: [i16; 2]) {
        if self.target[0] != 0 && next[0] == 0 {
            self.speed.position = 0;
            self.speed.output = 0;
        }
        self.target = next;
    }

    pub fn stop_motion(&mut self) {
        self.target = [0; 2];
        self.speed = SpeedPi::default();
        self.heading = 0;
        self.angle.integral = 0;
    }

    pub fn feedback_fault(&self) -> bool {
        self.inconsistent >= 3
    }

    // 0327 computes the motor sum before refreshing SpeedControl. Never
    // use the previous bias on detection of a lost encoder. A corrupted
    // window cannot contribute position or override the inertial loop.
    pub fn demand(
        &mut self,
        imu: &Attitude,
        wheels: &Wheels,
        cfg: Config,
        dt: i32,
        collecting: bool,
    ) -> i32 {
        let [l, r] = wheels.speed.map(i32::from);
        let high = l.abs().max(r.abs());
        let bad = high >= 8 && (l.abs().min(r.abs()) * 3 < high || l.signum() != r.signum());
        if wheels.updated && bad {
            self.speed = SpeedPi::default();
            self.angle.integral = 0;
            if self.target[1] == 0 && self.heading == 0 {
                self.inconsistent = self.inconsistent.saturating_add(1);
            }
        }
        let error = imu.tilt_md - i32::from(cfg.gains[4]) * 10;
        let holding = !collecting
            && self.target == [0; 2]
            && self.heading == 0
            && self.speed.filtered.abs() <= 4000
            && self.speed.output.abs() <= 25
            && self.inconsistent == 0
            && self.saturated == 0;
        let pd = self.angle.step(error, imu.rate, dt, cfg, holding);
        // With lean and wheel travel both positive towards the front,
        // a positive speed correction moves the axle ahead of the body
        // to pitch the body back. Apply the electrical signs only once.
        let raw = pd + self.speed.output;
        if wheels.updated && !bad {
            self.inconsistent = 0;
            self.speed.update(
                l + r,
                self.target[0],
                !collecting && self.saturated == 0 && raw.abs() < DUTY_LIMIT,
                cfg,
            );
        }
        raw
    }

    pub fn run(
        &mut self,
        imu: &Attitude,
        wheels: &Wheels,
        cfg: Config,
        dt: i32,
        battery_mv: u16,
    ) -> [i16; 2] {
        let raw = self.demand(imu, wheels, cfg, dt, false);
        let limit = wheels.duty_budget(raw, battery_mv, false);
        let drive = raw.clamp(-limit, limit);
        self.saturated = if raw.abs() >= limit {
            self.saturated.saturating_add(1)
        } else {
            0
        };
        let turn = i32::from(self.target[1]) * 120 / 1000;
        self.heading = approach(self.heading, turn, 8);
        // Balance always wins over steering if either wheel would clip.
        let room = limit - drive.abs();
        let diff = self.heading.clamp(-room, room) * cfg.sign(6);
        let mut motors = [0; 2];
        for (i, mut command) in [drive - diff, drive + diff].into_iter().enumerate() {
            // A tiny request cannot repeatedly flip both direction pins at
            // 200 Hz. No discontinuous friction boost or low-pass on a fall.
            if command.abs() <= 1
                || (command.abs() < 5 && command.signum() != self.previous[i].signum())
            {
                command = 0;
            }
            self.previous[i] = command;
            motors[i] = (command * cfg.sign(i)) as i16;
            // A fixed 280-permille threshold could never detect a stall
            // once the stationary voltage budget fell below that value.
            self.stalled[i] = if command.abs() * 10 >= limit * 9 && wheels.speed[i] == 0 {
                self.stalled[i].saturating_add(1)
            } else {
                0
            };
            // A disconnected encoder may also hide a runaway wheel below
            // the high-duty stall threshold. Require edges at sustained
            // low-speed commands, independently for each physical wheel.
            self.no_feedback[i] = if !wheels.moved[i] && command.abs() >= 60 {
                self.no_feedback[i].saturating_add(1)
            } else {
                0
            };
        }
        motors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn angle_trim_integrates_in_real_time_and_stays_bounded() {
        let mut pid = AnglePid::default();
        let cfg = Config {
            angle_ki: 4,
            ..Config::default()
        };
        for _ in 0..100 {
            pid.step(1000, 0, 4, cfg, true);
            pid.step(1000, 0, 6, cfg, true);
        }
        assert_eq!(pid.integral, 4_000_000);
        for _ in 0..5000 {
            pid.step(1000, 0, 5, cfg, true);
        }
        assert_eq!(pid.integral, 18_000_000);
        assert_eq!(pid.step(1000, 0, 5, cfg, true), 209);
        pid.step(1000, 0, 5, cfg, false);
        assert_eq!(pid.integral, 0);
        for _ in 0..500 {
            pid.step(-1200, 0, 5, cfg, true);
        }
        assert!(pid.integral < 0);
        pid.step(-1600, 0, 5, cfg, true);
        assert_eq!(pid.integral, 0);
        assert_eq!(
            pid.step(-1000, 0, 5, Config { angle_ki: 0, ..cfg }, true),
            -191
        );
    }

    #[test]
    fn derivative_is_measurement_based_and_handles_full_sensor_range() {
        let mut pid = AnglePid::default();
        let cfg = Config {
            angle_ki: 12,
            gains: [2000, 1200, 2500, 1000, 500],
            ..Config::default()
        };
        assert_eq!(pid.step(0, 0, 5, cfg, true), 0);
        assert_eq!(pid.step(500, 0, 5, cfg, false), 100);
        for sign in [1, -1, 1, -1] {
            let output = pid.step(sign * 188500, sign * 2_015_000, 6, cfg, true);
            assert_eq!(output.signum(), sign);
            assert_eq!(pid.integral, 0);
        }
    }
}

#[cfg(test)]
mod official_tests {
    use super::*;

    #[test]
    fn pd_matches_0327_c_vectors_before_physical_limits() {
        for (md, gyro_mdps, expected) in [
            (-34160, 0, -6534),
            (34160, 0, 6534),
            (-3170, 0, -606),
            (3170, 0, 606),
            (1000, 0, 191),
            (-1000, 0, -191),
            (0, 0, 0),
            (500, 100000, 440),
            (1800, -100000, 0),
        ] {
            let raw = AnglePid::default().step(md, gyro_mdps, 5, Config::default(), false);
            assert_eq!(raw, expected);
        }
    }

    #[test]
    fn speed_sum_matches_0327_c_sequence_and_position_clamp() {
        let mut speed = SpeedPi::default();
        let cfg = Config::default();
        for (sum, expected) in [
            (20, 42),
            (20, 73),
            (0, 52),
            (-12, 12),
            (-40, -75),
            (-40, -138),
            (30, -34),
            (0, -24),
        ] {
            speed.update(sum, 0, true, cfg);
            assert_eq!(speed.output, expected);
        }
        for _ in 0..120 {
            speed.update(80, 0, true, cfg);
        }
        assert_eq!(speed.position, 3_000_000);
        for _ in 0..120 {
            speed.update(-80, 0, true, cfg);
        }
        assert_eq!(speed.position, -3_000_000);
    }

    #[test]
    fn velocity_budget_requires_both_wheels_and_current_motion() {
        let mut w = Wheels::default();
        assert_eq!(w.duty_budget(-6534, 11355, true), 281);
        assert_eq!(w.duty_budget(-6534, 11355, false), 184);
        w.speed = [-14, -12];
        w.delta = [-2, -2];
        assert_eq!(w.duty_budget(-6534, 11355, false), 210);
        assert_eq!(w.duty_budget(6534, 11355, false), 184);
        w.delta = [-2, 0];
        assert_eq!(w.duty_budget(-6534, 11355, false), 184);
        w.delta = [-2, -2];
        w.speed = [-32, -1];
        assert_eq!(w.duty_budget(-6534, 11355, false), 184);
    }

    #[test]
    fn small_angle_inverted_pendulum_settles_in_both_directions() {
        extern crate std;
        // A sign/feedback regression test, not a model of ground contact.
        for sign in [-1., 1.] {
            for length in [0.08, 0.12, 0.16] {
                for power in [15., 25., 40., 60.] {
                    let mut loops = Loops::default();
                    let mut wheels = Wheels::default();
                    let mut imu = Attitude::default();
                    let mut x = 0f64;
                    let mut v = 0f64;
                    let mut omega = 0f64;
                    let mut theta = sign * 1f64.to_radians();
                    for tick in 0..800 {
                        let pos = (x * 1320. / (std::f64::consts::TAU * 0.034)).round() as i32;
                        wheels.update([pos as u16, (-pos) as u16], Config::default());
                        imu.tilt_md = (theta.to_degrees() * 1000.) as i32;
                        imu.rate = (omega.to_degrees() * 1000.) as i32;
                        let pair = loops.run(&imu, &wheels, Config::default(), 5, 11350);
                        assert_eq!(pair[0], pair[1]);
                        assert!(loops.saturated < 30 && !loops.feedback_fault());
                        let command = -f64::from(pair[0]) / 1000.;
                        let acceleration = ((command - v / 1.14) * power).clamp(-8., 8.);
                        omega += (9.81 * theta.sin() - acceleration * theta.cos()) * 0.005 / length;
                        theta += omega * 0.005;
                        v += acceleration * 0.005;
                        x += v * 0.005;
                        if tick > 350 {
                            assert!(theta.to_degrees().abs() < 0.1 && v.abs() < 0.01);
                        }
                    }
                }
            }
        }
    }
}

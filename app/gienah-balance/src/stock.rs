//! YB-BST01 0327 controller. Keep units, floating-point rounding and
//! update order identical to AngleControl, MotorOutput and SpeedControl.
//! Inputs use the vendor DMP and hardware timer conventions. In particular
//! the IMU's gyro word is *not* a differentiated or rescaled roll angle.

#[derive(Clone, Copy, Debug)]
pub struct Gains {
    pub kp: f32,
    pub kd: f32,
    pub vp: f32,
    pub vi: f32,
    pub zero: f32,
}

impl Default for Gains {
    fn default() -> Self {
        Self {
            kp: 191.3,
            kd: 0.21,
            vp: 7.0,
            vi: 0.1,
            zero: 0.0,
        }
    }
}

impl Gains {
    /// The C program's explicitly selected ResetPID preset differs from boot.
    pub fn reset_preset() -> Self {
        Self {
            vp: 8.0,
            vi: 0.4,
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pose {
    pub roll: f32,
    pub pitch: f32,
    pub gyro_x: i16,
}

impl Pose {
    pub fn valid(self) -> bool {
        self.roll.is_finite()
            && self.pitch.is_finite()
            && self.roll.abs() <= 181.0
            && self.pitch.abs() <= 91.0
    }
}

/// The 0327 MPU firmware emits Q30 quaternion, raw acceleration, calibrated
/// gyro and a gesture footer, all big-endian. FIFO rate 100 Hz; the 200 Hz
/// control task will use a good packet twice, but never indefinitely.
#[derive(Clone, Copy, Debug, Default)]
pub struct DmpPacket {
    pub pose: Pose,
    pub accel: [i16; 3],
    pub gyro: [i16; 3],
}

impl DmpPacket {
    pub const SIZE: usize = 32;

    pub fn decode(b: &[u8; Self::SIZE]) -> Option<Self> {
        let raw: [i32; 4] = core::array::from_fn(|k| {
            let j = 4 * k;
            i32::from_be_bytes([b[j], b[j + 1], b[j + 2], b[j + 3]])
        });
        // dmp_read_fifo checks the upper 16 bits of each signed Q30 word.
        // A widened accumulator also rejects adversarial or misaligned data.
        let norm: i64 = raw
            .iter()
            .map(|n| {
                let q14 = i64::from(*n >> 16);
                q14 * q14
            })
            .sum();
        if norm.abs_diff(1 << 28) > 1 << 24 {
            return None;
        }
        let [w, x, y, z] = raw.map(|n| n as f32 / 1_073_741_824.0);
        let pitch_sine = -2.0 * x * z + 2.0 * w * y;
        if pitch_sine.abs() > 1.0001 {
            return None;
        }
        // MPU6050_Pose computes its arguments in float, calls the double
        // asin/atan2 functions, then stores the scaled results as float.
        let pitch = (libm::asin(f64::from(pitch_sine.clamp(-1.0, 1.0))) * 57.3) as f32;
        let roll = (libm::atan2(
            f64::from(2.0 * y * z + 2.0 * w * x),
            f64::from(-2.0 * x * x - 2.0 * y * y + 1.0),
        ) * 57.3) as f32;
        let vector = |start: usize| -> [i16; 3] {
            core::array::from_fn(|k| i16::from_be_bytes([b[start + k * 2], b[start + k * 2 + 1]]))
        };
        let accel = vector(16);
        let gyro = vector(22);
        let pose = Pose {
            roll,
            pitch,
            gyro_x: gyro[0],
        };
        pose.valid().then_some(Self { pose, accel, gyro })
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Command {
    /// Position increment on each 40 ms speed update.
    pub speed: f32,
    /// +direction goes to CH3 and -direction to CH4.
    pub direction: f32,
    /// Zero on the no-sonar vehicle. Explicit for C parity tests.
    pub sonar: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Output {
    pub angle_out: f32,
    pub speed_used: f32,
    pub speed_next: f32,
    pub filtered: f32,
    pub position: f32,
    pub left: f32,
    pub right: f32,
    pub speed_updated: bool,
    pub stopflag: bool,
    pub inhibited: bool,
}

impl Output {
    /// C uses signed int16 truncation before setting CCR3/CCR4. Return
    /// electrical commands in connector order, M1 (right), M2 (left).
    pub fn compares(self) -> [i16; 2] {
        if self.inhibited {
            [0; 2]
        } else {
            [self.right as i16, self.left as i16]
        }
    }

    /// ARR=999: CCR=1000 and CCR=3000 both give continuous PWM1 high.
    pub fn duties(self) -> [i16; 2] {
        self.compares().map(|n| n.clamp(-1000, 1000))
    }
}

#[derive(Default)]
pub struct Loop {
    count: u8,
    pulses: i32,
    filtered: f32,
    position: f32,
    speed_out: f32,
}

impl Loop {
    /// A remote link timeout cancels the previously requested displacement.
    /// Retain measured velocity, timing and angle feedback for balance.
    pub(crate) fn hold_here(&mut self, vp: f32) {
        self.position = 0.;
        self.speed_out = self.filtered * vp;
    }

    fn clamp_motor(n: f32) -> f32 {
        // The comparisons in 0327 operate on a *truncated* integer.
        match n as i16 {
            3001.. => 3000.0,
            ..=-3001 => -3000.0,
            _ => n,
        }
    }

    /// One 5 ms SysTick. Deltas are the signed contents TIM3 and TIM4
    /// would contain after clearing them at the preceding tick.
    pub fn step(&mut self, pose: Pose, delta: [i16; 2], cmd: Command, gains: Gains) -> Output {
        self.pulses += i32::from(delta[0]) + i32::from(delta[1].wrapping_neg());
        let angle = pose.roll - gains.zero;
        let angle_out = angle * gains.kp + f32::from(pose.gyro_x) * gains.kd;
        let speed_used = self.speed_out;
        let common = angle_out + speed_used;
        let left = Self::clamp_motor(common + cmd.direction);
        let right = Self::clamp_motor(common - cmd.direction);
        // Both tests can clear the compares, but the second if/else in C
        // overwrites stopflag before the speed integrator reads it. The
        // legacy turn flags SL/SR are zero in all public command modes.
        let stopflag = angle.abs() > 50.0;
        let inhibited = !pose.valid() || pose.pitch.abs() > 10.0 || stopflag;
        self.count += 1;
        let speed_updated = self.count == 8;
        if speed_updated {
            self.count = 0;
            let sum = core::mem::take(&mut self.pulses);
            // Unsuffixed 0.7 and 0.3 are doubles in the original. Its
            // ARM binary rounds back to float after EACH assignment.
            self.filtered = (f64::from(self.filtered) * 0.7) as f32;
            self.filtered = (f64::from(self.filtered) + f64::from(sum) * 0.3) as f32;
            self.position += self.filtered;
            self.position += cmd.speed;
            self.position += cmd.sonar;
            if stopflag {
                self.position = 0.0;
            }
            self.position = match self.position as i32 {
                3001.. => 3000.0,
                ..=-3001 => -3000.0,
                _ => self.position,
            };
            self.speed_out = self.filtered * gains.vp + self.position * gains.vi;
        }
        Output {
            angle_out,
            speed_used,
            speed_next: self.speed_out,
            filtered: self.filtered,
            position: self.position,
            left,
            right,
            speed_updated,
            stopflag,
            inhibited,
        }
    }
}

//! Binary replay port for the virtual board only. Never linked into the
//! STM32 firmware. Host counterpart: tools/verify/balance/test_balance_qemu.py.
//! All integers and floats in this envelope are little-endian. The DMP
//! FIFO bytes and the regular serial protocol retain their own formats.
use gienah_balance::{
    stock::{self, DmpPacket, Pose},
    Controller, Sample,
};

#[allow(dead_code)]
#[path = "motor_output.rs"]
mod wiring;
use wiring::MotorOutput;

pub(super) struct Replay {
    reference: stock::Loop,
    feed: crate::imu_feed::ImuFeed,
    gains: stock::Gains,
    controller: Controller,
    extra: [u8; 24],
}

fn u16_at(b: &[u8; 64], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8; 64], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn put(b: &mut [u8; 64], i: usize, n: u16) {
    b[i..i + 2].copy_from_slice(&n.to_le_bytes());
}

impl Replay {
    pub(super) fn new() -> Self {
        Self {
            reference: stock::Loop::default(),
            feed: crate::imu_feed::ImuFeed::new(),
            gains: stock::Gains::default(),
            controller: crate::boot::Reset(crate::boot::POWER_ON).controller(true),
            extra: [0; 24],
        }
    }
    pub(super) fn exchange(
        &mut self,
        b: &[u8; 64],
        flight: &mut gienah_balance::Flight,
    ) -> [u8; 64] {
        let mut out = [0u8; 64];
        match b[0] {
            0 => {
                flight.clear();
                *self = Self::new();
                // Bit 1 supplies a simulated raw RCC_CSR (including
                // mixed reset flags). Bit 0 denotes fallback DMP bias.
                let cause = if b[1] & 2 != 0 {
                    u32_at(b, 4)
                } else {
                    crate::boot::POWER_ON
                };
                let reset = crate::boot::Reset(cause);
                let bias_written = b[1] & 1 == 0;
                self.controller = if b[1] & 4 != 0 {
                    Controller::smooth_boot(bias_written, reset.cold())
                } else {
                    reset.controller(bias_written)
                };
                out[14] = u8::from(reset.cold());
                out[..8].copy_from_slice(b"YB0327Q1");
                put(&mut out, 8, wiring::PWM_ARR as u16);
                put(&mut out, 10, wiring::ENCODER_CCER as u16);
                put(&mut out, 12, wiring::ENCODER_CCMR1 as u16);
            }
            1 => {
                // One production 0327 control step, with the exact numerical
                // inputs used by the C oracle. No host floating point shortcut.
                if b[1] & 1 != 0 {
                    self.reference = stock::Loop::default();
                    self.gains = stock::Gains::default();
                }
                if b[1] & 2 != 0 {
                    self.gains = stock::Gains::reset_preset();
                }
                let float = |i| f32::from_bits(u32_at(b, i));
                let pose = Pose {
                    roll: float(4),
                    pitch: float(8),
                    gyro_x: u16_at(b, 12) as i16,
                };
                let delta = [u16_at(b, 14) as i16, u16_at(b, 16) as i16];
                let cmd = stock::Command {
                    speed: float(20),
                    direction: float(24),
                    sonar: float(28),
                };
                let v = self.reference.step(pose, delta, cmd, self.gains);
                for (i, n) in [
                    v.angle_out,
                    v.speed_used,
                    v.speed_next,
                    v.filtered,
                    v.position,
                    v.left,
                    v.right,
                ]
                .into_iter()
                .enumerate()
                {
                    out[i * 4..i * 4 + 4].copy_from_slice(&n.to_le_bytes());
                }
                let [m1, m2] = v.compares();
                let duties = v.duties();
                let pins = MotorOutput::from_request(duties);
                for (i, n) in [
                    m2.unsigned_abs(),
                    m1.unsigned_abs(),
                    pins.direction_high as u16,
                    duties[0] as u16,
                    duties[1] as u16,
                    pins.ccr3,
                    pins.ccr4,
                ]
                .into_iter()
                .enumerate()
                {
                    put(&mut out, 28 + 2 * i, n);
                }
                out[42] = v.speed_updated as u8;
                out[43] = v.stopflag as u8;
                out[44] = v.inhibited as u8;
            }
            2 => {
                let valid = b[1] & 1 == 0;
                let packet = if valid {
                    DmpPacket::decode(b[12..44].try_into().unwrap())
                } else {
                    None
                };
                let now = u32_at(b, 4);
                if let Some(packet) = packet {
                    self.feed.publish(now, now, packet);
                } else if valid {
                    self.feed.fail();
                }
                let (packet, online) = self.feed.take(now, now, 1);
                let sample = Sample {
                    now_ms: now,
                    encoders: [u16_at(b, 8), u16_at(b, 10)],
                    battery_mv: u16_at(b, 2),
                    accel_mg: [0; 3],
                    gyro_mdps: [0; 3],
                    imu_ok: online && b[1] & 2 == 0 && (!valid || packet.is_some()),
                    timing_ok: b[1] & 4 == 0,
                    link_error: b[1] & 8 != 0,
                };
                let bytes = if b[1] & 16 != 0 { &b[44..] } else { &[] };
                let result = self.controller.step_dmp(sample, packet, bytes);
                flight.observe(&self.controller, sample.now_ms, result.motors);
                self.extra = [0; 24];
                if let Some(t) = result.telemetry {
                    out[..40].copy_from_slice(&t);
                    if let Some(r) = flight.next_report(&mut self.controller) {
                        self.extra = r;
                    }
                }
                if self.controller.checking_jog() {
                    if let Some(r) = self.controller.observe_jog(sample, b[1] & 32 == 0) {
                        self.extra = r;
                    }
                }
                out[62] = u8::from(self.controller.balancing());
                out[63] = u8::from(packet.is_some());
                let pins = if self.controller.balancing() {
                    MotorOutput::for_balance(result.motors)
                } else {
                    MotorOutput::from_request(result.motors)
                };
                for (i, n) in [
                    result.motors[0] as u16,
                    result.motors[1] as u16,
                    pins.ccr3,
                    pins.ccr4,
                    pins.direction_high as u16,
                ]
                .into_iter()
                .enumerate()
                {
                    put(&mut out, 40 + 2 * i, n);
                }
                out[50] = self.extra[3];
                out[51] = u8::from(self.controller.status_led(sample.now_ms));
                if let Some(p) = packet {
                    out[52..56].copy_from_slice(&p.pose.roll.to_le_bytes());
                    out[56..60].copy_from_slice(&p.pose.pitch.to_le_bytes());
                    put(&mut out, 60, p.pose.gyro_x as u16);
                }
            }
            3 => out[..24].copy_from_slice(&self.extra),
            4 => {
                // Inject an independently timed producer event without a
                // control release. Invalid packets simulate a lost FIFO.
                if let Some(p) = DmpPacket::decode(b[12..44].try_into().unwrap()) {
                    self.feed.publish(u32_at(b, 4), u32_at(b, 4), p);
                    out[0] = 1;
                } else {
                    self.feed.fail();
                }
            }
            _ => out[0] = 0xff,
        }
        out
    }
}

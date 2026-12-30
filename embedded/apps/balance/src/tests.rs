use super::*;
use wire::crc16;

type Frame = [u8; 20];

fn encode(code: u8, flags: u8, values: [i16; 5], seq: u8, token: u16) -> Frame {
    let mut b = [0; 20];
    b[..6].copy_from_slice(&[0xa5, 0x5a, 1, code, seq, flags]);
    b[6..8].copy_from_slice(&token.to_le_bytes());
    for (slot, value) in b[8..18].chunks_exact_mut(2).zip(values) {
        slot.copy_from_slice(&value.to_le_bytes());
    }
    let crc = crc16(&b[..18]);
    b[18..].copy_from_slice(&crc.to_le_bytes());
    b
}

struct Rig {
    ctrl: Controller,
    sample: Sample,
    report: [u8; TELEMETRY_LEN],
    seq: u8,
    token: u16,
}

impl Rig {
    fn new() -> Self {
        Self {
            ctrl: Controller::new(),
            sample: Sample {
                now_ms: 0,
                accel_mg: [0, 0, 1000],
                gyro_mdps: [0; 3],
                encoders: [0; 2],
                battery_mv: 11800,
                imu_ok: true,
                timing_ok: true,
                link_error: false,
            },
            report: [0; TELEMETRY_LEN],
            seq: 0,
            token: 0,
        }
    }

    fn tick(&mut self, rx: &[u8]) -> [i16; 2] {
        let out = self.ctrl.step(self.sample, rx);
        self.sample.now_ms = self.sample.now_ms.wrapping_add(5);
        if let Some(t) = out.telemetry {
            assert_eq!(&t[..4], &[0xa5, 0x5a, 1, 0x80]);
            assert_eq!(crc16(&t[..38]), u16::from_le_bytes([t[38], t[39]]));
            self.token = u16::from_le_bytes([t[6], t[7]]);
            self.report = t;
        }
        assert!(out.motors.iter().all(|m| m.unsigned_abs() <= 650));
        if !self.ctrl.state.powered() {
            assert_eq!(out.motors, [0; 2]);
        }
        out.motors
    }

    fn frame(&mut self, code: u8, flags: u8, values: [i16; 5]) -> Frame {
        self.seq = self.seq.wrapping_add(1);
        encode(code, flags, values, self.seq, self.token)
    }

    fn send(&mut self, code: u8, flags: u8, values: [i16; 5]) -> [i16; 2] {
        let f = self.frame(code, flags, values);
        self.tick(&f)
    }

    fn wait(&mut self, ticks: usize) {
        for _ in 0..ticks {
            self.tick(&[]);
        }
    }

    fn neutral(&mut self, ticks: usize) {
        for i in 0..ticks {
            if i % 10 == 0 && self.token != 0 {
                self.send(1, 0, [0; 5]);
            } else {
                self.tick(&[]);
            }
        }
    }

    fn ready() -> Self {
        let mut r = Self::new();
        r.neutral(361);
        assert_eq!(r.ctrl.state, State::Locked);
        assert_eq!(r.report[34], 100);
        assert_eq!(r.report[35], 0x3f);
        assert_eq!(r.ctrl.link.rejected, 0);
        r
    }

    fn armed() -> Self {
        let mut r = Self::ready();
        assert_eq!(r.send(2, 0xa5, [0; 5]), [0; 2]);
        assert_eq!(r.ctrl.state, State::Balancing);
        r
    }
}

#[test]
fn requires_stable_calibration_and_explicit_arm() {
    let mut r = Rig::new();
    r.sample.gyro_mdps[0] = 7000;
    r.neutral(400);
    assert_eq!(r.ctrl.imu.count, 0);
    r.send(2, 0xa5, [0; 5]);
    r.sample.gyro_mdps[0] = 1700;
    r.neutral(359);
    assert_eq!(r.ctrl.imu.rate, 0);
    assert_eq!(r.ctrl.state, State::Locked);
    r.send(2, 0, [0; 5]);
    r.send(2, 0xa5, [1; 5]);
    r.send(1, 0, [200, 0, 0, 0, 0]);
    assert_eq!(r.ctrl.state, State::Locked);
    assert_eq!(r.ctrl.link.rejected, 4);
    r.sample.accel_mg = [0, -200, 980];
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::Locked);
}

#[test]
fn usb_only_permits_diagnostics_but_never_motion() {
    let mut r = Rig::new();
    r.sample.battery_mv = 0;
    r.neutral(361);
    assert_eq!(r.ctrl.state, State::Locked);
    assert_eq!(r.report[35], 0x3c);
    r.send(2, 0xa5, [0; 5]);
    r.send(7, 0xa5, [2, 1, 0, 0, 0]);
    assert_eq!(r.ctrl.state, State::Locked);
    r.send(6, 8, [10, 400, 1, 0, -25]);
    assert_eq!(r.ctrl.config.gains[4], -25);
}

#[test]
fn hand_spinning_wheels_changes_encoder_reports_but_not_locked_pwm() {
    let mut r = Rig::new();
    // VM can read several volts on this board with only the USB cable attached.
    r.sample.battery_mv = 3450;
    r.neutral(361);
    assert_eq!(r.ctrl.state, State::Locked);
    for (increments, counts) in [
        ([1i16, 0], [8i16, 0]),
        ([0, -2], [0, 16]),
        ([-1, 2], [-8, -16]),
        ([0, 0], [0, 0]),
    ] {
        // Hold each speed through a full 100 ms reporting interval. The
        // encoder values reflect the last eight 5 ms samples, including
        // the default M2 polarity correction.
        for i in 0..20 {
            for (raw, delta) in r.sample.encoders.iter_mut().zip(increments) {
                *raw = raw.wrapping_add_signed(delta);
            }
            let motors = if i % 10 == 0 {
                r.send(1, 0, [0; 5])
            } else {
                r.tick(&[])
            };
            assert_eq!(motors, [0, 0]);
        }
        assert_eq!(r.report[8], State::Locked as u8);
        assert_eq!(r.report[9], Fault::None as u8);
        assert_eq!(&r.report[16..18], &counts[0].to_le_bytes());
        assert_eq!(&r.report[18..20], &counts[1].to_le_bytes());
        assert_eq!(&r.report[20..24], &[0; 4]);
        assert_eq!(r.report[35] & 3, 0);
    }
}

#[test]
fn trims_and_polarity_write_only_while_locked() {
    let mut r = Rig::armed();
    let cfg = [50, 100, 2, 20, -10];
    r.send(6, 0, cfg);
    assert_eq!(r.ctrl.config, Config::default());
    r.send(3, 0, [0; 5]);
    r.neutral(40);
    r.send(6, 128, cfg);
    r.send(6, 0, [500, 100, 2, 20, -10]);
    assert_eq!(r.ctrl.config, Config::default());
    r.send(6, 0x11, cfg);
    assert_eq!(r.ctrl.state, State::Calibrating);
    assert_eq!(
        r.ctrl.config,
        Config {
            flags: 0x11,
            angle_ki: 0,
            gains: [500, 61, 50, 20, -10]
        }
    );
    r.neutral(360);
    r.send(2, 0xa5, [0; 5]);
    r.sample.gyro_mdps[0] = 40_000;
    let [m1, m2] = r.tick(&[]);
    assert!(m1 < 0 && m2 > 0);
    assert_eq!(m1, -m2);
}

#[test]
fn point_test_is_bounded_and_not_retriggerable() {
    let mut r = Rig::ready();
    let first = r.frame(7, 0xa5, [2, -1, 0, 0, 0]);
    assert_eq!(r.tick(&first), [0, 120]);
    for _ in 1..20 {
        assert_eq!(r.tick(&first), [0, 120]);
    }
    assert_eq!(r.tick(&first), [0; 2]);
    r.neutral(60);
    assert_eq!(r.send(7, 0xa5, [1, 1, 0, 0, 0]), [0; 2]);
    r.neutral(121);
    assert_eq!(r.send(7, 0xa5, [1, 1, 0, 0, 0]), [-120, 0]);
    assert_eq!(r.send(4, 0, [0; 5]), [0; 2]);
    assert_eq!(r.ctrl.fault, Fault::Emergency);
}

#[test]
fn angle_pd_turn_and_signed_encoder_wrap() {
    let mut r = Rig::armed();
    r.sample.gyro_mdps[0] = -100_000; // +100°/s in board coordinates
    assert_eq!(r.tick(&[]), [-177, -177]); // 2.1 V ceiling at rest with VM = 11.8 V
    r.sample.gyro_mdps[0] = 0;
    r.wait(4); // let the derivative settle and release steering headroom
    let [left_pwm, right_pwm] = r.send(1, 0, [0, 500, 0, 0, 0]);
    assert!(left_pwm < right_pwm); // left is faster with inverted motor polarity
    let mut wheels = Wheels::default();
    for offset in 0..8u16 {
        wheels.update(
            [65533u16.wrapping_add(offset), 3u16.wrapping_sub(offset)],
            Config::default(),
        );
    }
    assert!(wheels.updated);
    assert_eq!(wheels.speed, [7, 7]);
    assert!(!wheels.fast);
}

#[test]
fn position_injection_and_velocity_direction() {
    let mut r = Rig::armed();
    let drive = r.frame(1, 0, [1000, 0, 0, 0, 0]);
    r.tick(&drive);
    r.wait(20);
    let [a, b] = r.tick(&[]);
    assert_eq!([a, b], [160, 160]); // two 800-count injections at 0.1
    for _ in 0..24 {
        r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(12);
        r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(12);
        r.tick(&[]);
    }
    assert!(r.tick(&[])[0] < 0); // measured speed above target
}

#[test]
fn stale_heartbeat_discards_motion_and_needs_neutral_and_rearm() {
    let mut r = Rig::armed();
    // Stay below the stationary voltage limit for the full heartbeat test.
    let moving = r.frame(1, 0, [200, -300, 0, 0, 0]);
    r.tick(&moving);
    for _ in 0..59 {
        r.tick(&moving);
    } // replay cannot keep the lease alive
    assert_eq!(r.ctrl.state, State::Balancing);
    r.tick(&[]);
    assert_eq!(r.ctrl.state, State::LinkLost);
    assert_eq!(r.ctrl.loops.target, [0; 2]);
    r.send(1, 0, [100, 0, 0, 0, 0]);
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::LinkLost);
    r.neutral(60);
    assert_eq!(r.ctrl.state, State::LinkLost);
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::Balancing);
}

#[test]
fn malformed_crc_noise_and_stale_tokens_cannot_drive() {
    assert_eq!(crc16(b"123456789"), 0x29b1);
    let mut r = Rig::ready();
    let mut invalid = r.frame(2, 0xa5, [0; 5]);
    invalid[19] ^= 1;
    r.tick(&invalid);
    let stale = encode(2, 0xa5, [0; 5], r.seq, r.token - 3);
    r.tick(&stale);
    assert_eq!(r.ctrl.state, State::Locked);
    let valid = r.frame(2, 0xa5, [0; 5]);
    r.tick(&[0, 0xff, 0xa5]);
    r.tick(&invalid[..7]);
    for b in valid {
        r.tick(&[b]);
    }
    assert_eq!(r.ctrl.state, State::Balancing);
    r.send(1, 0, [-32768, 0, 0, 0, 0]);
    assert_eq!(r.ctrl.loops.target, [0; 2]);
    assert_eq!(r.ctrl.link.rejected, 4);
}

#[test]
fn emergency_overrides_seq_and_token_and_latches() {
    let mut r = Rig::armed();
    r.sample.gyro_mdps[0] = -50000;
    assert_ne!(r.tick(&[]), [0; 2]);
    let stop = encode(4, 0, [0; 5], 0, 0);
    assert_eq!(r.tick(&stop), [0; 2]);
    r.sample.gyro_mdps[0] = 0;
    r.send(3, 0, [0; 5]);
    r.neutral(100);
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.fault, Fault::Emergency);
    r.send(5, 0, [0; 5]);
    assert_eq!(r.ctrl.state, State::Calibrating);
    r.neutral(360);
    assert_eq!(r.ctrl.state, State::Locked);
}

#[test]
fn sensor_and_timing_failures_cut_drive_on_same_sample() {
    for (index, fault) in [
        Fault::Imu,
        Fault::Timing,
        Fault::Power,
        Fault::Fallen,
        Fault::Wheels,
        Fault::Serial,
        Fault::Timing,
        Fault::Imu,
        Fault::Imu,
    ]
    .into_iter()
    .enumerate()
    {
        let mut r = Rig::armed();
        r.sample.gyro_mdps[0] = -50000;
        assert_ne!(r.tick(&[]), [0; 2]);
        match index {
            0 => r.sample.imu_ok = false,
            1 => r.sample.timing_ok = false,
            2 => r.sample.battery_mv = 9300,
            3 => r.sample.accel_mg = [800, 0, 600],
            4 => r.sample.encoders = [400, 0],
            5 => r.sample.link_error = true,
            6 => r.sample.now_ms += 5,
            7 => r.sample.accel_mg = [0; 3],
            _ => r.sample.gyro_mdps = [i32::MIN; 3],
        }
        assert_eq!(r.tick(&[]), [0; 2]);
        assert_eq!(r.ctrl.fault, fault);
        assert_eq!(r.ctrl.state, State::Fault);
    }
}

#[test]
fn battery_sag_is_debounced_and_saturation_latched() {
    let mut r = Rig::armed();
    r.sample.battery_mv = 10050;
    r.wait(19);
    assert_eq!(r.ctrl.state, State::Balancing);
    r.wait(1);
    assert_eq!(r.ctrl.fault, Fault::Power);
    let mut r = Rig::armed();
    r.sample.gyro_mdps[0] = -220_000;
    for _ in 0..10 {
        assert_eq!(r.tick(&[]), [-177; 2]);
    }
    r.sample.gyro_mdps[0] = 0;
    r.sample.accel_mg = [0, -190, 982];
    r.wait(20);
    assert_eq!(r.ctrl.fault, Fault::Saturated);
}

#[test]
fn host_and_mcu_counters_roll_over() {
    let mut r = Rig::new();
    r.sample.now_ms = u32::MAX - 1110;
    r.seq = 248;
    r.neutral(361);
    assert_eq!(r.report[35], 0x3f);
    assert_eq!(r.ctrl.link.rejected, 0);
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::Balancing);
}

#[test]
fn prior_neutral_is_invalidated_by_drive_and_stop_even_when_denied() {
    let mut r = Rig::ready();
    r.send(1, 0, [1, 0, 0, 0, 0]);
    let refused = r.frame(2, 0xa5, [0; 5]);
    r.tick(&refused);
    assert_eq!(r.ctrl.state, State::Locked);
    r.send(1, 0, [0; 5]);
    r.wait(31); // one zero + silence does not count
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::Locked);
    r.neutral(40);
    r.tick(&refused);
    assert_eq!(r.ctrl.state, State::Locked);
    let seq = r.ctrl.link.seq;
    r.tick(&encode(3, 0, [0; 5], seq.wrapping_sub(10), 0));
    assert_eq!(r.ctrl.link.seq, seq);
    assert!(!r.ctrl.link.online(r.sample.now_ms));
    r.wait(41);
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::Locked);
}

#[test]
fn interrupted_emergency_frame_survives_the_heartbeat_deadline() {
    let mut r = Rig::armed();
    r.send(1, 0, [400, 0, 0, 0, 0]);
    let stop = encode(4, 0, [0; 5], 0, 0);
    r.wait(58);
    r.tick(&stop[..10]);
    r.tick(&stop[10..]);
    assert_eq!(r.ctrl.fault, Fault::Emergency);
}

#[test]
fn link_recovery_requires_quiet_wheels_and_confirmed_new_session() {
    let mut r = Rig::armed();
    r.wait(70);
    assert_eq!(r.ctrl.state, State::LinkLost);
    r.neutral(45);
    r.sample.encoders[0] = 34;
    r.send(2, 0xa5, [0; 5]);
    assert_eq!(r.ctrl.state, State::LinkLost);
}

#[test]
fn sustained_low_drive_without_encoder_edges_is_a_fault() {
    let mut r = Rig::armed();
    for _ in 0..24 {
        r.send(1, 0, [80, 0, 0, 0, 0]);
        r.wait(9);
    }
    assert_eq!(r.ctrl.fault, Fault::Wheels);
}

#[test]
fn complementary_filter_converges_on_both_selectable_axes() {
    for (flags, acceleration, sign) in [
        (8, [0, -174, 985], 1),
        (24, [0, -174, 985], -1),
        (40, [174, 0, 985], 1),
        (56, [174, 0, 985], -1),
    ] {
        let mut r = Rig::ready();
        r.send(12, flags, Config::default().gains);
        r.neutral(360);
        r.sample.accel_mg = acceleration;
        r.neutral(400);
        assert!((r.ctrl.imu.tilt_md * sign - 10000).abs() < 150);
        assert_eq!(r.report[35], 0x3c);
        assert_eq!(r.ctrl.state, State::Locked);
    }
}

#[test]
fn start_test_requires_its_own_confirmation_and_strict_fields() {
    let mut r = Rig::ready();
    for (code, flag, values) in [
        (8, 0xa5, [1, 1, 0, 0, 0]),
        (8, 0, [1, 1, 0, 0, 0]),
        (7, 0x5a, [2, -1, 0, 0, 0]),
        (8, 0x5a, [0, 1, 0, 0, 0]),
        (8, 0x5a, [3, 1, 0, 0, 0]),
        (8, 0x5a, [1, 2, 0, 0, 0]),
        (8, 0x5a, [2, 1, 300, 0, 0]),
    ] {
        assert_eq!(r.send(code, flag, values), [0; 2]);
        assert!(!r.ctrl.checking_jog());
    }
    let mut usb = Rig::ready();
    usb.sample.battery_mv = 3580;
    assert_eq!(usb.send(8, 0x5a, [1, 1, 0, 0, 0]), [0; 2]);
    assert!(!usb.ctrl.checking_jog());
    let mut armed = Rig::armed();
    armed.send(8, 0x5a, [1, 1, 0, 0, 0]);
    assert!(!armed.ctrl.checking_jog());
}

#[test]
fn both_jogs_report_the_entire_interval_and_only_once() {
    for (code, flag, cycles, target) in [(7, 0xa5, 20, 120i16), (8, 0x5a, 30, 240i16)] {
        let mut r = Rig::new();
        r.sample.now_ms = u32::MAX - 1850;
        r.sample.encoders = [65532, 3];
        r.neutral(361);
        let cmd = r.frame(code, flag, [2, -1, 0, 0, 0]);
        for i in 0..cycles {
            let s = r.sample;
            assert_eq!(r.tick(&cmd), [0, target]); // identical replay cannot extend it
            assert!(r.ctrl.checking_jog());
            assert_eq!(r.ctrl.observe_jog(s, true), None);
            r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(3);
            r.sample.battery_mv = if i == 8 { 10900 } else { 11800 };
        }
        let s = r.sample;
        assert_eq!(r.tick(&[]), [0; 2]);
        let b = r.ctrl.observe_jog(s, true).unwrap();
        assert_eq!(&b[..6], &[0xa5, 0x5a, 1, 0x81, cmd[4], 2]);
        let word = |n: usize| i16::from_le_bytes([b[n], b[n + 1]]);
        assert_eq!(
            [word(6), word(8), word(10), word(12)],
            [target, cycles * 5, 0, -3 * cycles]
        );
        assert_eq!([word(14), word(16), word(18)], [cycles, cycles, 10900]);
        assert_eq!(&b[20..22], &[3, 0]);
        assert_eq!(word(22) as u16, crc16(&b[..22]));
        assert!(!r.ctrl.checking_jog());
        assert!(r.ctrl.observe_jog(s, true).is_none());
        assert_eq!(r.ctrl.state, State::Locked);
    }
}

#[test]
fn stronger_jog_cooldown_survives_lock_and_cannot_be_bypassed_by_light_jog() {
    let mut r = Rig::ready();
    let s = r.sample;
    assert_eq!(r.send(8, 0x5a, [1, 1, 0, 0, 0]), [-240, 0]);
    assert!(r.ctrl.observe_jog(s, true).is_none());
    let s = r.sample;
    assert_eq!(r.send(3, 0, [0; 5]), [0; 2]);
    let b = r.ctrl.observe_jog(s, true).unwrap();
    assert_eq!(b[20], 1);
    assert_eq!(b[8], 5);
    r.neutral(300);
    assert_eq!(r.send(7, 0xa5, [1, 1, 0, 0, 0]), [0; 2]);
    assert_eq!(r.send(8, 0x5a, [1, 1, 0, 0, 0]), [0; 2]);
    r.neutral(96);
    assert_eq!(r.send(8, 0x5a, [1, 1, 0, 0, 0]), [-240, 0]);
    assert_eq!(r.send(4, 0, [0; 5]), [0; 2]);
    assert_eq!(r.ctrl.fault, Fault::Emergency);
}

#[test]
fn probe_mismatch_or_lost_safety_gate_aborts_the_start_test() {
    for fault in [
        Fault::MotorOutput,
        Fault::Imu,
        Fault::Power,
        Fault::Timing,
        Fault::Serial,
        Fault::Wheels,
    ] {
        let mut r = Rig::ready();
        let initial = r.sample;
        assert_eq!(r.send(8, 0x5a, [2, 1, 0, 0, 0]), [0, -240]);
        assert!(r
            .ctrl
            .observe_jog(initial, fault != Fault::MotorOutput)
            .is_none());
        match fault {
            Fault::MotorOutput => assert_eq!(r.ctrl.state, State::Fault),
            Fault::Imu => r.sample.imu_ok = false,
            Fault::Power => r.sample.battery_mv = 9000,
            Fault::Timing => r.sample.timing_ok = false,
            Fault::Serial => r.sample.link_error = true,
            Fault::Wheels => r.sample.encoders[1] = 141,
            _ => unreachable!(),
        }
        let s = r.sample;
        assert_eq!(r.tick(&[]), [0; 2]);
        let b = r.ctrl.observe_jog(s, true).unwrap();
        assert_eq!(b[14], u8::from(fault != Fault::MotorOutput));
        assert_eq!(b[16], 1);
        assert_eq!(b[20], 1);
        assert_eq!(r.ctrl.fault, fault);
    }
}

#[test]
fn three_second_observation_requires_live_heartbeats_and_a_moving_wheel() {
    let mut r = Rig::new();
    r.sample.now_ms = u32::MAX - 2000;
    r.neutral(361);
    assert_eq!(r.report[5], 0xcb);
    assert_eq!(r.send(9, 0x5a, [1, 1, 0, 0, 0]), [0; 2]);
    assert_eq!(r.send(9, 0xc3, [1, 1, 3000, 0, 0]), [0; 2]);
    assert_eq!(r.send(9, 0xc3, [1, 0, 0, 0, 0]), [0; 2]);
    let command = r.frame(9, 0xc3, [1, 1, 0, 0, 0]);
    let mut ab = PhaseCounts::new();
    ab.sample(0);
    for i in 0..=600 {
        let s = r.sample;
        r.ctrl.sample_phase(s.now_ms, ab);
        let out = if i == 0 || i == 16 {
            r.tick(&command) // a replay cannot restart the timer
        } else if i % 10 == 0 {
            r.send(1, 0, [0; 5])
        } else {
            r.tick(&[])
        };
        let end = r.ctrl.observe_jog(s, true);
        if i < 600 {
            assert_eq!(out, [-240, 0]);
            assert_eq!(r.ctrl.phase_target(), Some(0));
            assert!(end.is_none());
            for v in [1, 3, 2, 0] {
                ab.sample(v);
            }
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(4);
        } else {
            assert_eq!(out, [0; 2]);
            assert_eq!(r.ctrl.phase_target(), None);
            let report = end.unwrap();
            let phase = ab.report(&report);
            assert_eq!(&report[4..6], &[command[4], 1]);
            assert_eq!(&report[8..10], &3000u16.to_le_bytes());
            assert_eq!(&report[10..12], &2400u16.to_le_bytes());
            assert_eq!(&report[14..16], &600u16.to_le_bytes());
            assert_eq!(&report[16..18], &600u16.to_le_bytes());
            assert_eq!(report[20], 3);
            assert_eq!(&phase[0..6], &[0xa5, 0x5a, 1, 0x82, command[4], 1]);
            for (dst, n) in phase[6..22]
                .chunks_exact(2)
                .zip([1200u16, 1200, 2400, 0, 0, 3000, 15, 0])
            {
                assert_eq!(dst, n.to_le_bytes());
            }
            assert_eq!(
                crc16(&phase[..22]),
                u16::from_le_bytes([phase[22], phase[23]])
            );
        }
    }
    r.neutral(550);
    assert_eq!(r.send(7, 0xa5, [1, 1, 0, 0, 0]), [0; 2]);
    r.neutral(50);
    assert_eq!(r.send(9, 0xc3, [2, 1, 0, 0, 0]), [0, -240]);
    assert_eq!(r.send(4, 0, [0; 5]), [0; 2]);
    assert_eq!(r.ctrl.fault, Fault::Emergency);
}

#[test]
fn observation_stops_on_radio_loss_stall_overflow_tilt_or_wrong_wheel() {
    for mode in 0..6 {
        let mut r = Rig::ready();
        let mut ab = PhaseCounts::new();
        ab.sample(0);
        let s = r.sample;
        assert_eq!(r.send(9, 0xc3, [2, 1, 0, 0, 0]), [0, -240]);
        assert!(r.ctrl.observe_jog(s, true).is_none());
        let mut end = None;
        for i in 1..=32 {
            match mode {
                0 => ab.sample([1, 3, 2, 0][i % 4]),
                1 => {}
                2 => ab.overflow = true,
                3 => r.sample.accel_mg[0] = 300,
                4 => r.sample.encoders[0] = 9,
                _ => r.sample.battery_mv = 10100,
            }
            let s = r.sample;
            r.ctrl.sample_phase(s.now_ms, ab);
            let out = if mode != 0 && i % 10 == 0 {
                r.send(1, 0, [0; 5])
            } else {
                r.tick(&[])
            };
            end = r.ctrl.observe_jog(s, true);
            if end.is_some() {
                assert_eq!(out, [0; 2]);
                assert!(i <= 30);
                break;
            }
        }
        assert_eq!(end.unwrap()[20], 1);
        assert_eq!(
            r.ctrl.fault,
            if mode == 0 {
                Fault::None
            } else {
                Fault::Observation
            }
        );
        assert_eq!(r.tick(&[]), [0; 2]);
    }
}

#[test]
fn quadrature_distinguishes_one_channel_from_reverse_and_missed_edges() {
    let mut ab = PhaseCounts::new();
    for v in [0, 0, 2, 3, 1, 0, 3] {
        ab.sample(v);
    }
    let report = ab.report(&[0; 24]);
    assert_eq!(&report[6..16], &[3, 0, 3, 0, 0, 0, 4, 0, 1, 0]);
    let mut stuck = PhaseCounts::default();
    for v in [0, 1, 0, 1, 0] {
        stuck.sample(v);
    }
    let report = stuck.report(&[0; 24]);
    assert_eq!(&report[6..16], &[4, 0, 0, 0, 2, 0, 2, 0, 0, 0]);
    assert_eq!(report[18], 3);
}

#[test]
fn angle_ki_is_explicit_bounded_atomic_and_legacy_writes_preserve_it() {
    let mut r = Rig::ready();
    for ki in [0, 2, 4, 6, 8, 10, 12] {
        r.send(10, 0x4b, [70 | (ki << 8), 330, 6, 35, -6]);
        // Wait for 200 ms to settle plus one complete telemetry interval.
        r.neutral(61);
        assert_eq!(r.ctrl.config.angle_ki, ki as u8);
        assert_eq!(r.ctrl.config.gains, [700, 201, 210, 49, -6]);
        assert_eq!(r.report[35] >> 5, 1 + ki as u8 / 2);
        assert_eq!(r.report[35] & 31, 31);
    }
    r.send(6, 0x4b, [65, 350, 5, 30, 0]);
    assert_eq!(r.ctrl.config.angle_ki, 12);
    let before = r.ctrl.config;
    for word in [65 | (3 << 8), 65 | (14 << 8), 4, 201, -1] {
        r.send(10, 0x4b, [word, 250, 5, 30, 0]);
        assert_eq!(r.ctrl.config, before);
    }
    r.neutral(45);
    r.send(2, 0xa5, [0; 5]);
    r.send(10, 0x4b, [65, 320, 5, 25, 0]);
    assert_eq!(r.ctrl.state, State::Balancing);
    assert_eq!(r.ctrl.config, before);
}

#[test]
fn noisy_near_zero_input_reduces_pwm_chatter_without_delaying_fast_correction() {
    let mut r = Rig::armed();
    let (mut prev, mut before, mut after) = (0, 0, 0);
    let mut last = 0;
    for k in 0..2000 {
        r.sample.gyro_mdps[0] = if k % 2 == 0 { 1500 } else { -1500 };
        r.sample.accel_mg[1] = if k % 4 == 0 { 2 } else { -1 };
        let command = if k % 10 == 0 {
            r.send(1, 0, [0; 5])
        } else {
            r.tick(&[])
        };
        let out = -i32::from(command[0]);
        let imu = &r.ctrl.imu;
        let original = 65 * imu.tilt_md / 1000 + 350 * (imu.rate / 100) / 1000;
        before += (original - prev).abs();
        after += (out - last).abs();
        prev = original;
        last = out;
        assert_eq!(r.ctrl.state, State::Balancing);
    }
    assert!(before > 15000 && after < before / 4);
    r.sample.gyro_mdps[0] = -100_000;
    assert!(r.tick(&[])[0] == -177);
    assert_eq!(r.send(4, 0, [0; 5]), [0, 0]);
}

#[test]
fn straight_line_encoder_cancellation_cannot_wind_up_the_speed_loop() {
    let mut r = Rig::armed();
    for i in 0..28 {
        r.sample.encoders[0] += 5;
        r.sample.encoders[1] = if i % 2 == 0 { 1 } else { 0 };
        let output = if i % 10 == 0 {
            r.send(1, 0, [0; 5])
        } else {
            r.tick(&[])
        };
        assert_eq!(output, [0; 2]);
    }
    assert_eq!(r.ctrl.state, State::Fault);
    assert_eq!(r.ctrl.fault, Fault::Wheels);
}

#[test]
fn steering_and_one_bad_window_do_not_trip_the_straight_line_guard() {
    let mut r = Rig::armed();
    r.send(1, 0, [0, 500, 0, 0, 0]);
    for _ in 0..35 {
        r.sample.encoders[0] += 2;
        r.sample.encoders[1] += 2;
        r.tick(&[]);
    }
    assert_eq!(r.ctrl.state, State::Balancing);
    r.send(1, 0, [0; 5]);
    for _ in 0..6 {
        r.sample.encoders[0] += 3;
        r.tick(&[]);
    }
    r.neutral(80);
    assert_eq!(r.ctrl.state, State::Balancing);
}

#[test]
fn arming_close_to_trim_is_separate_from_the_jog_window() {
    let mut r = Rig::new();
    r.sample.accel_mg = [0, -50, 999]; // ~2.9 degrees
    r.neutral(370);
    assert_eq!(r.report[35] & 3, 2);
    assert_eq!(r.send(2, 0xa5, [0; 5]), [0; 2]);
    assert_eq!(r.ctrl.state, State::Locked);
    assert_eq!(r.send(8, 0x5a, [1, 1, 0, 0, 0]), [-240, 0]);
    assert_eq!(r.send(3, 0, [0; 5]), [0; 2]);
}

fn at_rest(y: i32, z: i32) -> Rig {
    let mut r = Rig::new();
    r.sample.accel_mg = [0, y, z];
    r.neutral(421);
    r
}

fn recovery_frame(r: &mut Rig) -> [u8; 24] {
    for _ in 0..6 {
        if let Some(b) = r.ctrl.recovery_report() {
            assert_eq!(crc16(&b[..22]), u16::from_le_bytes([b[22], b[23]]));
            assert_eq!(&b[..4], &[0xa5, 0x5a, 1, 0x83]);
            return b;
        }
    }
    panic!("no status")
}

#[test]
fn one_start_command_covers_both_sides_without_a_resting_angle_preset() {
    extern crate std;
    // Build gravity vectors independently of the fixed-point IMU estimator.
    // Leave one degree around the cutoff for quantization and rounding.
    for degrees in -85i32..=85 {
        if degrees.abs() == 40 {
            continue;
        }
        let (sin, cos) = f64::from(degrees).to_radians().sin_cos();
        let mut r = at_rest(
            (-1000.0 * sin).round() as i32,
            (1000.0 * cos).round() as i32,
        );
        let allowed = degrees.abs() < 40;
        assert_eq!(recovery_frame(&mut r)[10] & 2 != 0, allowed, "{degrees}°");
        let pwm = r.send(11, 0x96, [2, 0, 0, 0, 0]);
        assert_eq!(r.ctrl.recovering(), allowed, "{degrees}°");
        assert_eq!(pwm[0], pwm[1]);
        if allowed && degrees != 0 {
            // Both bridges are inverted on this chassis.
            assert_eq!(i32::from(pwm[0].signum()), -degrees.signum(), "{degrees}°");
        } else {
            assert_eq!(pwm, [0; 2]);
        }
        assert_eq!(r.send(3, 0, [0; 5]), [0; 2]);
        assert_eq!(r.ctrl.state, State::Locked);
    }
}

#[test]
fn fallen_wheels_probe_toward_lean_only_and_never_restart() {
    for side in [-1i16, 1] {
        let mut r = at_rest(-565 * i32::from(side), 825);
        assert_eq!(r.ctrl.state, State::Locked);
        assert_eq!(r.report[35] & 3, 0);
        assert_eq!(recovery_frame(&mut r)[10], 3);
        assert_eq!(r.send(2, 0xa5, [0; 5]), [0; 2]);
        assert_eq!(r.send(11, 0x96, [3, 0, 0, 0, 0]), [0; 2]);
        let request = r.frame(11, 0x96, [1, 0, 0, 0, 0]);
        for i in 0..20 {
            let out = if i == 10 {
                r.send(1, 0, [0; 5])
            } else {
                r.tick(&request)
            };
            assert_eq!(out[0], out[1]);
            assert!(out[0] * side <= -60 && out[0] * side >= -160);
            assert!(r.ctrl.recovering());
        }
        assert_eq!(r.tick(&request), [0, 0]);
        let b = recovery_frame(&mut r);
        assert_eq!((b[4], b[5], b[8], b[9], b[10]), (request[4], 1, 4, 12, 0));
        assert_eq!(u16::from_le_bytes([b[18], b[19]]), 100);
        r.neutral(120);
        assert_eq!(r.send(11, 0x96, [1, 0, 0, 0, 0]), [0; 2]);
        assert_eq!(r.ctrl.state, State::Locked);
        r.neutral(1000);
        assert_eq!(r.ctrl.state, State::Locked);
        assert_eq!(r.tick(&request), [0; 2]);
    }
}

#[test]
fn recovery_rejects_wrong_pose_usb_wrong_opcode_and_unsettled_start() {
    for (x, y, z, mv) in [
        (0, 820, 575, 11200),
        (0, 0, -1000, 11200),
        (750, 330, 510, 11200),
        (0, 565, 825, 3575),
        (0, -565, 825, 9900),
    ] {
        let mut r = Rig::new();
        r.sample.accel_mg = [x, y, z];
        r.sample.battery_mv = mv;
        r.neutral(430);
        for mode in 1..=3 {
            assert_eq!(r.send(11, 0x96, [mode, 0, 0, 0, 0]), [0; 2]);
            assert!(!r.ctrl.recovering());
        }
    }
    let mut r = at_rest(565, 825);
    for (flag, values) in [
        (0xa5, [2, 0, 0, 0, 0]),
        (0x96, [4, 0, 0, 0, 0]),
        (0x96, [2, 1, 0, 0, 0]),
    ] {
        assert_eq!(r.send(11, flag, values), [0; 2]);
    }
    r.sample.encoders = [1, 0];
    assert_eq!(r.send(11, 0x96, [2, 0, 0, 0, 0]), [0; 2]);
    assert_eq!(r.ctrl.state, State::Locked);
}

#[test]
fn rise_cuts_at_no_progress_wrong_direction_or_lost_safety_gate() {
    for case in 0..10 {
        let mut r = at_rest(565, 825);
        assert_eq!(r.send(11, 0x96, [2, 0, 0, 0, 0]), [271, 271]);
        match case {
            0 => r.wait(17),
            1 => r.sample.gyro_mdps[0] = 35_000,
            2 => r.sample.battery_mv = 10000,
            3 => r.sample.encoders[0] = 10,
            4 => r.sample.link_error = true,
            5 => r.sample.timing_ok = false,
            6 => r.sample.accel_mg[0] = 420,
            7 => r.ctrl.recovery_pins_failed(),
            8 => {
                let mut c = PhaseCounts::new();
                c.overflow = true;
                r.ctrl.recovery_phase(c)
            }
            _ => r.sample.imu_ok = false,
        }
        assert_eq!(r.tick(&[]), [0; 2]);
        assert!(!r.ctrl.recovering());
        let status = recovery_frame(&mut r);
        assert_eq!(status[8], 4);
        assert_eq!(status[9], [4, 5, 8, 6, 11, 11, 7, 13, 6, 11][case]);
        assert_eq!(r.tick(&[]), [0; 2]);
    }
}

#[test]
fn limited_balance_test_expires_on_device_and_honors_stop_and_heartbeat() {
    for case in 0..4 {
        let mut r = at_rest(-8, 1000);
        assert_eq!(recovery_frame(&mut r)[10], 6);
        let out = r.send(11, 0x96, [3, 0, 0, 0, 0]);
        assert!(out[0] < 0 && out[0] == out[1]);
        match case {
            0 => {
                r.neutral(99);
                assert!(r.ctrl.recovering());
            }
            1 => r.wait(29),
            2 => {
                assert_eq!(r.send(3, 0, [0; 5]), [0; 2]);
            }
            _ => {
                assert_eq!(r.send(4, 0, [0; 5]), [0; 2]);
            }
        }
        assert_eq!(r.tick(&[]), [0; 2]);
        let b = recovery_frame(&mut r);
        assert_eq!(b[9], if case == 0 { 3 } else { 9 });
        if case == 0 {
            assert_eq!(u16::from_le_bytes([b[18], b[19]]), 500);
        }
        assert!(!r.ctrl.recovering());
    }
}

#[test]
fn upright_rise_requires_stable_capture_then_falls_back_to_full_fall_guard() {
    let mut r = at_rest(0, 1000);
    r.send(11, 0x96, [2, 0, 0, 0, 0]);
    r.neutral(54);
    assert!(r.ctrl.recovering());
    r.neutral(6);
    assert_eq!(r.ctrl.state, State::Balancing);
    assert_eq!(recovery_frame(&mut r)[9], 2);
    r.ctrl.imu.tilt_md = 34000;
    assert_eq!(r.tick(&[]), [0; 2]);
    assert_eq!(r.ctrl.fault, Fault::Fallen);
}

#[test]
fn scripted_lift_brakes_before_vertical_and_requires_consistent_phase_motion() {
    // Feed a prescribed trajectory; this checks the supervisor, not torque.
    for sign in [-1, 1] {
        for missing in [false, true] {
            let mut r = at_rest(-565 * sign, 825);
            let initial = r.ctrl.imu.tilt_md;
            assert_eq!(r.send(11, 0x96, [2, 0, 0, 0, 0]), [-271 * sign as i16; 2]);
            let mut phases = PhaseCounts::new();
            phases.sample(0);
            let mut braking = false;
            for i in 1..=130 {
                if i <= 50 {
                    r.sample.gyro_mdps[0] = initial * 4;
                    let fraction = 50 - i;
                    r.sample.accel_mg = [
                        0,
                        -565 * sign * fraction / 50,
                        1000 - 175 * fraction * fraction / 2500,
                    ];
                    r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(sign as u16);
                    r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(sign as u16);
                    phases.sample(if missing {
                        (i & 1) as u8
                    } else {
                        if sign > 0 {
                            [0, 2, 3, 1][(i % 4) as usize]
                        } else {
                            [0, 1, 3, 2][(i % 4) as usize]
                        }
                    });
                } else {
                    r.sample.gyro_mdps = [0; 3];
                }
                r.ctrl.recovery_phase(phases);
                let out = if i % 10 == 0 {
                    r.send(1, 0, [0; 5])
                } else {
                    r.tick(&[])
                };
                assert_eq!(out[0], out[1]);
                assert!(out[0].unsigned_abs() <= 271);
                if i < 50 && i32::from(out[0]) * sign > 0 {
                    braking = true;
                }
                if !r.ctrl.recovering() {
                    break;
                }
            }
            assert!(braking);
            let b = recovery_frame(&mut r);
            assert_eq!(b[9], if missing { 6 } else { 2 });
            assert_eq!(
                r.ctrl.state,
                if missing {
                    State::Locked
                } else {
                    State::Balancing
                }
            );
        }
    }
}

// Reproduce the *observed* speed window and IMU trend. The unobserved
// 5 ms values here interpolate a test trajectory, not recorded samples.
struct Pickup {
    r: Rig,
    phases: PhaseCounts,
    ab: i32,
    ticks: i32,
}

impl Pickup {
    fn new(sign: i32) -> Self {
        let mut r = at_rest(-55 * sign, 998);
        r.sample.battery_mv = 11335;
        r.neutral(1); // align the 40 ms velocity windows to t=5,45,85 ms
        let mut phases = PhaseCounts::new();
        phases.sample(0);
        assert_ne!(r.send(11, 0x96, [2, 0, 0, 0, 0]), [0; 2]);
        r.wait(9);
        Self {
            r,
            phases,
            ab: 0,
            ticks: 9,
        }
    }

    fn step(&mut self, left: i32, right: i32, phase_ticks: i32, rate: i32) -> [i16; 2] {
        self.ticks += 1;
        let s = &mut self.r.sample;
        s.encoders[0] = s.encoders[0].wrapping_add(left as u16);
        s.encoders[1] = s.encoders[1].wrapping_sub(right as u16);
        s.gyro_mdps[0] = -rate;
        for _ in 0..phase_ticks.abs() {
            self.ab = (self.ab - phase_ticks.signum()).rem_euclid(4);
            self.phases.sample([0, 1, 3, 2][self.ab as usize]);
        }
        self.r.ctrl.recovery_phase(self.phases);
        if self.ticks % 10 == 0 {
            self.r.send(1, 0, [0; 5])
        } else {
            self.r.tick(&[])
        }
    }

    fn window(&mut self, left: i32, right: i32, edges: i32, rate: i32) -> [i16; 2] {
        let mut output = [0; 2];
        for i in 1..=8 {
            let delta = |x: i32| x * i / 8 - x * (i - 1) / 8;
            output = self.step(delta(left), delta(right), delta(edges), rate);
            if !self.r.ctrl.recovering() {
                break;
            }
        }
        output
    }
}

#[test]
fn startup_skew_gets_one_limited_window_only_when_already_righting() {
    for sign in [-1, 1] {
        for lagging in [0, 1] {
            let mut p = Pickup::new(sign);
            let mut speed = [10 * sign; 2];
            speed[lagging] = 0;
            let out = p.window(speed[0], speed[1], speed[1], -sign * 28000);
            assert_eq!(p.r.ctrl.wheels.speed, speed.map(|v| v as i16));
            assert_eq!(p.ticks * 5, 85);
            assert!(p.r.ctrl.recovering(), "one small delayed start");
            assert!(out[0].abs() <= 60 && out[0] == out[1]);
            for k in 1..=8 {
                let delta = sign * (1 + k % 2);
                let out = p.step(delta, delta, delta, -sign * 28000);
                if k != 8 {
                    assert!(out[0].abs() <= 60 && out[0] == out[1]);
                }
                assert!(p.r.ctrl.recovering());
            }
            // Settle at the vertical, wait for real time and phase verification.
            p.r.sample.accel_mg = [0, 0, 1000];
            p.window(0, 0, 0, -sign * 28000);
            p.r.sample.gyro_mdps = [0; 3];
            p.r.neutral(82);
            assert_eq!(p.r.ctrl.state, State::Balancing);
            assert_eq!(recovery_frame(&mut p.r)[9], 2);
        }
    }
}

fn pickup_details(r: &mut Rig) -> [u8; 24] {
    let report = recovery_frame(r);
    assert_eq!(report[8], 4);
    assert!(r.ctrl.recovery_diagnostics().is_none()); // never on the terminal token
    r.neutral(20);
    let d = r.ctrl.recovery_diagnostics().expect("one terminal detail");
    assert_eq!(&d[..4], &[0xa5, 0x5a, 1, 0x84]);
    assert_eq!(&d[4..6], &report[4..6]);
    assert_eq!(u16::from_le_bytes([d[6], d[7]]), r.token);
    assert_eq!(crc16(&d[..22]), u16::from_le_bytes([d[22], d[23]]));
    assert!(r.ctrl.recovery_diagnostics().is_none());
    d
}

#[test]
fn a_second_window_without_matching_fresh_motion_is_not_a_recovery() {
    for (left, right, phase, reason) in [
        (0, -10, -10, 4),
        (0, 0, 0, 4),
        (-1, -1, -1, 4),
        (-3, -12, -12, 4),
        (-20, -20, -20, 4),
        (-8, 8, 8, 2),
        (-8, -8, 0, 5),
        (-8, -8, 8, 5),
        (-10, -10, -4, 5),
    ] {
        let mut p = Pickup::new(-1);
        p.window(0, -10, -10, 28000);
        assert!(p.r.ctrl.recovering());
        assert_eq!(p.window(left, right, phase, 28000), [0; 2]);
        assert_eq!(p.r.ctrl.state, State::Locked);
        let terminal = recovery_frame(&mut p.r);
        assert_eq!(terminal[9], 6);
        assert_eq!(u16::from_le_bytes([terminal[18], terminal[19]]), 125);
        let d = pickup_details(&mut p.r);
        assert_eq!(&d[8..10], &[reason, 1]);
        assert_eq!(&d[10..12], &0i16.to_le_bytes());
        assert_eq!(&d[12..14], &(-10i16).to_le_bytes());
        assert_eq!(&d[14..16], &((-10 + right) as i16).to_le_bytes());
        assert_eq!(
            u16::from_le_bytes([d[16], d[17]]),
            (10 + phase.abs()) as u16
        );
        assert_eq!(u16::from_le_bytes([d[18], d[19]]), 185);
        assert_eq!(u16::from_le_bytes([d[20], d[21]]), 85);
    }
}

#[test]
fn opposite_large_wrong_way_or_stationary_body_skew_still_stops_immediately() {
    for (left, right, rate, reason) in [
        (3, -10, 28000, 2),
        (0, -13, 28000, 3),
        (0, 10, 28000, 3),
        (0, -10, 0, 3),
        (0, -10, -16000, 3),
        (0, -10, 7000, 3),
    ] {
        let mut p = Pickup::new(-1);
        assert_eq!(p.window(left, right, right, rate), [0; 2]);
        assert_eq!(p.r.ctrl.state, State::Locked);
        let d = pickup_details(&mut p.r);
        assert_eq!(&d[8..10], &[reason, 0]);
        assert_eq!(u16::from_le_bytes([d[20], d[21]]), 85);
    }
}

#[test]
fn startup_comparison_is_one_shot_and_cannot_bypass_handoff_checks() {
    let mut p = Pickup::new(-1);
    p.window(0, -10, -10, 28000);
    p.window(-10, -10, -10, 12000);
    assert!(p.r.ctrl.recovering());
    assert_eq!(p.window(0, -10, -10, 12000), [0; 2]);
    assert_eq!(&pickup_details(&mut p.r)[8..10], &[3, 2]);

    // New phases agree but there's insufficient cumulative evidence.
    let mut p = Pickup::new(-1);
    p.window(-10, 0, 0, 28000);
    p.window(-4, -4, -4, 28000);
    assert!(p.r.ctrl.recovering());
    p.r.sample.accel_mg = [0, 0, 1000];
    p.window(0, 0, 0, 28000);
    p.r.sample.gyro_mdps = [0; 3];
    p.r.neutral(90);
    assert_eq!(p.r.ctrl.state, State::Locked);
    assert_eq!(&pickup_details(&mut p.r)[8..10], &[5, 2]);
}

#[test]
fn startup_comparison_never_masks_a_stop_or_extends_on_timing_jitter() {
    for case in 0..9 {
        let mut p = Pickup::new(-1);
        p.window(0, -10, -10, 28000);
        assert!(p.r.ctrl.recovering());
        let output = match case {
            0 => p.r.send(4, 0, [0; 5]),
            1 => p.r.send(3, 0, [0; 5]),
            2 => {
                p.r.sample.battery_mv = 10300;
                p.step(0, 0, 0, 0)
            }
            3 => {
                p.r.sample.imu_ok = false;
                p.step(0, 0, 0, 0)
            }
            4 => {
                p.phases.overflow = true;
                p.step(0, 0, 0, 0)
            }
            5 => {
                p.r.sample.link_error = true;
                p.step(0, 0, 0, 0)
            }
            6 => p.step(0, 0, 0, -15000),
            7 => {
                for _ in 0..6 {
                    p.r.sample.now_ms += 1;
                    p.step(0, 0, 0, 10000);
                }
                assert!(p.r.ctrl.recovering());
                p.step(0, 0, 0, 10000) // 41 ms, no 8th sample
            }
            _ => {
                p.r.ctrl.link.heartbeat = Some(p.r.sample.now_ms.wrapping_sub(150));
                p.step(0, 0, 0, 0)
            }
        };
        assert_eq!(output, [0; 2]);
        assert!(!p.r.ctrl.state.powered());
        assert_eq!(
            recovery_frame(&mut p.r)[9],
            [9, 9, 8, 11, 6, 11, 6, 6, 9][case]
        );
    }
}

#[test]
fn official_profile_atomic_gain_format_cannot_mix_legacy_units() {
    let mut r = Rig::ready();
    let cfg = Config::default();
    assert_eq!(r.report[5], 0xcb);
    for (flags, values) in [
        (0xcb, cfg.gains),
        (0x4b, [1913 | (3 << 12), 210, 700, 100, 0]),
        (0x4b, [49, 210, 700, 100, 0]),
        (0x4b, [1913, 1201, 700, 100, 0]),
        (0x4b, [1913, 210, 2501, 100, 0]),
        (0x4b, [1913, 210, 700, 1001, 0]),
    ] {
        r.send(12, flags, values);
        assert_eq!(r.ctrl.config, cfg);
    }
    assert_eq!(r.ctrl.link.rejected, 6);
    let packed = (1913u16 | (12 << 12)) as i16;
    r.send(12, 0x4b, [packed, 210, 700, 100, 0]);
    assert_eq!(r.ctrl.config.angle_ki, 12);
    assert_eq!(r.ctrl.config.gains, cfg.gains);
    r.neutral(61);
    r.send(2, 0xa5, [0; 5]);
    r.send(12, 0x4b, cfg.gains);
    assert_eq!(r.ctrl.config.angle_ki, 12);
}

#[test]
fn large_angle_launch_has_a_short_start_budget_and_stops_when_lift_stalls() {
    for sign in [-1, 1] {
        let mut r = at_rest(-562 * sign, 827);
        r.sample.battery_mv = 11355;
        let out = r.send(11, 0x96, [2, 0, 0, 0, 0]);
        assert_eq!(out, [-281 * sign as i16; 2]);
        assert_eq!(r.tick(&[]), out);
        assert_eq!(r.tick(&[]), [-184 * sign as i16; 2]);
        let mut phases = PhaseCounts::new();
        phases.sample(0);
        for n in 3..=60 {
            r.sample.gyro_mdps[0] = if n < 16 { 14000 * sign } else { 0 };
            r.sample.accel_mg = if n < 16 {
                [0, -562 * sign, 827]
            } else {
                [0, -548 * sign, 837]
            };
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(sign as u16);
            r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(sign as u16);
            phases.sample([0, 1, 3, 2][((-sign * (n - 2)).rem_euclid(4)) as usize]);
            r.ctrl.recovery_phase(phases);
            let out = if n % 10 == 0 {
                r.send(1, 0, [0; 5])
            } else {
                r.tick(&[])
            };
            if !r.ctrl.recovering() {
                assert_eq!(out, [0; 2]);
                break;
            }
        }
        assert_eq!(r.ctrl.state, State::Locked);
        let b = recovery_frame(&mut r);
        assert_eq!(b[9], 4);
        let elapsed = u16::from_le_bytes([b[18], b[19]]);
        assert!((90..=210).contains(&elapsed));
    }
}

// Production DMP mode. These tests use the same command parser, motor lock
// and timer differences as the board, not only the mathematical inner loop.
mod direct_0327 {
    use super::*;
    use crate::stock::{Command as Motion, DmpPacket, Gains, Loop, Pose};

    fn packet(angle: f32, rate: i16) -> DmpPacket {
        DmpPacket {
            pose: Pose {
                roll: angle,
                pitch: 0.,
                gyro_x: rate,
            },
            gyro: [rate, 0, 0],
            accel: [0, 0, 16384],
        }
    }

    fn step(r: &mut Rig, frame: Option<DmpPacket>, rx: &[u8]) -> [i16; 2] {
        let out = r.ctrl.step_dmp(r.sample, frame, rx);
        r.sample.now_ms = r.sample.now_ms.wrapping_add(5);
        if let Some(t) = out.telemetry {
            r.token = u16::from_le_bytes([t[6], t[7]]);
            r.report = t;
        }
        out.motors
    }

    fn ready() -> Rig {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_boot(true, false); // NRST, explicit arm path
        r.sample.encoders = [65534, 1];
        for tick in 0..=360 {
            let cmd = (tick % 10 == 0 && tick != 0).then(|| r.frame(1, 0, [0; 5]));
            let frame = (tick % 2 == 0).then(|| packet(0., 0));
            assert_eq!(
                step(&mut r, frame, cmd.as_ref().map_or(&[][..], |b| &b[..])),
                [0, 0]
            );
        }
        assert_eq!(r.ctrl.state, State::Locked);
        assert_eq!(r.ctrl.config.flags, 0x08);
        assert_eq!(r.report[5], 0x88);
        assert_eq!(r.report[35] & 1, 1);
        r
    }

    fn arm(r: &mut Rig) {
        let cmd = r.frame(2, 0xa5, [0; 5]);
        assert_eq!(step(r, None, &cmd), [0; 2]);
        assert_eq!(r.ctrl.state, State::Balancing);
    }

    #[test]
    fn still_biased_at_nine_seconds_must_not_mean_calibrated() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_with_automatic_bias();
        r.sample.battery_mv = 3550;
        // The original USB log still showed ~1.5 deg/s after 9 seconds.
        for i in 0..2800 {
            let frame = (i % 2 == 0).then(|| packet(-0.5, 25));
            assert_eq!(step(&mut r, frame, &[]), [0; 2]);
        }
        assert_eq!(r.ctrl.state, State::Calibrating);
        assert!(r.report[34] < 100);
        for i in 0..340 {
            let frame = (i % 2 == 0).then(|| packet(-0.5, 0));
            assert_eq!(step(&mut r, frame, &[]), [0; 2]);
        }
        assert_eq!(r.ctrl.state, State::Locked);
        assert_eq!(step(&mut r, Some(packet(-0.5, 0)), &[]), [0; 2]);
        assert!(!r.ctrl.status_led(1999));
    }

    #[test]
    fn steady_time_requires_fresh_and_converged_frames_on_all_axes() {
        for channel in 0..5 {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_boot(true, false);
            for i in 0..480 {
                let mut p = packet(0., 0);
                let drift = (i as f32) * 0.001;
                match channel {
                    0 => p.pose.roll = drift,
                    1 => p.pose.pitch = -drift,
                    // Below the instantaneous limit, above the mean limit.
                    _ => p.gyro[channel - 2] = if (i / 2) % 2 == 0 { 12 } else { -12 },
                }
                assert_eq!(step(&mut r, (i % 2 == 0).then_some(p), &[]), [0; 2]);
                assert!(!r.ctrl.imu.calibrated());
            }
        }
        let mut r = Rig::new();
        r.ctrl = Controller::direct_boot(true, false);
        for i in 0..357 {
            // Still within the FIFO deadline, but only 119 fresh packets.
            let f = (i % 3 == 0).then(|| packet(0., 0));
            assert_eq!(step(&mut r, f, &[]), [0; 2]);
        }
        assert_eq!(r.ctrl.state, State::Calibrating);
        step(&mut r, Some(packet(0., 0)), &[]);
        assert_eq!(r.ctrl.state, State::Locked);
    }

    #[test]
    fn handoff_preserves_full_proportional_torque_without_false_stall() {
        for sign in [-1i16, 1] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            for i in 0..=100 {
                let fresh = (i % 2 == 0).then(|| packet(f32::from(sign), 0));
                assert_eq!(step(&mut r, fresh, &[]), [sign * 191; 2]);
            }
            // Held angle, immobilized wheels, then a real swing through zero.
            assert_eq!(
                step(&mut r, Some(packet(0., -164 * sign)), &[]),
                [-34 * sign; 2]
            );
            assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [0; 2]);
            assert!(r.ctrl.balancing());
            assert_eq!(
                step(&mut r, Some(packet(-f32::from(sign), 0)), &[]),
                [-191 * sign; 2]
            );

            // Immobilized wheels at ±2° keep full proportional restoring torque,
            // matching the official 0327 closed loop during hand-held launch.
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            for i in 0..100 {
                let fresh = (i % 2 == 0).then(|| packet(2. * f32::from(sign), 0));
                assert_eq!(step(&mut r, fresh, &[]), [sign * 382; 2]);
                assert!(r.ctrl.balancing());
            }
            assert_eq!(
                step(&mut r, Some(packet(2. * f32::from(sign), 164 * sign)), &[]),
                [417 * sign; 2]
            );
            assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [0; 2]);
            assert_eq!(r.ctrl.fault, Fault::None);
        }
    }

    #[test]
    fn single_active_encoder_continues_balancing_like_official_0327() {
        // Reproduces the physical YB-BST01 chassis where one wheel's Hall
        // phases cancel in forward quadrature while the peer counts normally.
        for sign in [-1i16, 1] {
            for side in [0usize, 1] {
                let mut r = Rig::new();
                r.ctrl = Controller::direct_0327();
                for tick in 0..400 {
                    let delta = if side == 0 { sign } else { -sign };
                    r.sample.encoders[side] = r.sample.encoders[side].wrapping_add_signed(delta);
                    let fresh = (tick % 2 == 0).then(|| packet(f32::from(sign) * 1.5, 0));
                    let pwm = step(&mut r, fresh, &[]);
                    assert_eq!(pwm[0], pwm[1]);
                    assert_eq!(pwm[0].signum(), sign);
                    assert!(r.ctrl.balancing());
                    assert_eq!(r.ctrl.fault, Fault::None);
                }
            }
        }
    }

    #[test]
    fn factory_speed_loop_integrates_on_every_eighth_tick() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        for i in 0..8 {
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(1);
            r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(1);
            let pwm = step(&mut r, Some(packet(0., 0)), &[]);
            assert_eq!(pwm, [0; 2], "tick {i}");
        }
        // Tick 0 establishes the initial counter baseline; ticks 1..=7
        // accumulate 14 edges (filtered = 4.2, position = 4.2):
        // speed_out = 4.2 * 7.0 + 4.2 * 0.1 = 29.82 -> 29 permille on tick 8.
        assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [29; 2]);
    }

    #[test]
    fn arresting_a_push_must_not_cut_the_eighth_saturated_tick() {
        // Rounded 100 Hz observations from the +240 deg/s impulse in
        // balance_continuous.py. Mirror the gyro as well as the angle.
        // The absolute angle grows by four degrees while the outward
        // angular velocity drops from 233 to 12 deg/s.
        for sign in [-1i16, 1] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            for (angle, rate) in [(1.953, 3816), (4.076, 2937), (5.418, 1544), (5.926, 198)] {
                let p = packet(angle * f32::from(sign), rate * sign);
                assert_eq!(step(&mut r, Some(p), &[]), [1000 * sign; 2]);
                assert_eq!(step(&mut r, None, &[]), [1000 * sign; 2]);
            }
            for _ in 0..20 {
                // Correct through zero and reverse before the next push.
                for (angle, rate, command) in [
                    (5.622, -1129, 838),
                    (0., -1640, -344),
                    (-1., 0, -191),
                    (0., 0, 0),
                    (0.5, 0, 95),
                ] {
                    let p = packet(angle * f32::from(sign), rate * sign);
                    assert_eq!(step(&mut r, Some(p), &[]), [command * sign; 2]);
                    assert_eq!(step(&mut r, None, &[]), [command * sign; 2]);
                    assert!(r.ctrl.balancing());
                }
            }
        }
    }

    #[test]
    fn braking_across_two_windows_succeeds_even_with_one_silent_encoder() {
        // Start with a pure gyro impulse at vertical. Even when one wheel's
        // quadrature counter stays silent in forward rotation, the controller
        // keeps full authority through the catch without premature cutoff.
        for sign in [-1i16, 1] {
            for responding in [true, false] {
                let mut r = Rig::new();
                r.ctrl = Controller::direct_0327();
                let frames = [
                    (0., 5248),
                    (3., 4200),
                    (5., 2880),
                    (6., 1900),
                    (7., 940),
                    (7.3, 64),
                    (7., -940),
                    (6.8, -1100),
                ];
                for tick in 0..16 {
                    let (angle, gyro) = frames[tick / 2];
                    r.sample.encoders[0] = r.sample.encoders[0].wrapping_add_signed(sign);
                    if responding {
                        r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(sign as u16);
                    }
                    let p = (tick % 2 == 0).then(|| packet(angle * f32::from(sign), gyro * sign));
                    assert_eq!(step(&mut r, p, &[]), [1000 * sign; 2]);
                }
                let p = packet(0., -1640 * sign);
                let [m1, m2] = step(&mut r, Some(p), &[]);
                assert!(m1 * sign < 0 && m1 == m2 && r.ctrl.balancing());
            }
        }
    }

    #[test]
    fn sustained_alternation_preserves_stock_pd_gains_and_emergency_stop() {
        const BASE: [i16; 5] = [1913, 210, 700, 100, 0];
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        r.sample.now_ms = u32::MAX - 75;
        step(&mut r, Some(packet(0., 0)), &[]);
        for cycle in 0..=20 {
            let sign = if cycle % 2 == 0 { 1 } else { -1 };
            assert_eq!(r.ctrl.effective_gains(), BASE);
            let p = packet(3. * f32::from(sign), 0);
            assert_eq!(step(&mut r, Some(p), &[]), [573 * sign; 2]);
            assert_eq!(step(&mut r, None, &[]), [573 * sign; 2]);
        }
        assert_eq!(r.ctrl.effective_gains(), BASE);
        for _ in 0..40 {
            assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [0; 2]);
        }
        assert_eq!((r.report[8], r.report[9]), (2, 0));
        let stop = r.frame(4, 0, [0; 5]);
        assert_eq!(step(&mut r, Some(packet(10., 0)), &stop), [0; 2]);
        assert_eq!(r.ctrl.fault, Fault::Emergency);
    }

    #[test]
    fn isolated_or_small_reversals_and_steering_leave_stock_gains_unchanged() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        for i in 0..40 {
            let sign = if i % 2 == 0 { 1. } else { -1. };
            for _ in 0..25 {
                step(&mut r, Some(packet(0., 0)), &[]);
            }
            step(&mut r, Some(packet(3. * sign, 0)), &[]);
            assert_eq!(r.ctrl.effective_gains(), r.ctrl.config.gains);
        }
        for i in 0..100 {
            let sign = if i % 2 == 0 { 1. } else { -1. };
            let cmd = r.frame(1, 0, [0; 5]);
            step(&mut r, Some(packet(sign, 0)), &cmd);
        }
        for i in 0..32 {
            let sign = if i % 2 == 0 { 1 } else { -1 };
            let cmd = r.frame(1, 0, [0, -1000 * sign, 0, 0, 0]);
            let p = packet(2. * f32::from(sign), 0);
            assert_eq!(step(&mut r, Some(p), &cmd), [682 * sign, 82 * sign]);
        }
        assert_eq!(r.ctrl.effective_gains(), [1913, 210, 700, 100, 0]);
        assert!(r.ctrl.balancing());
    }

    #[test]
    fn serial_loss_drops_driving_without_dropping_standalone_balance() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        r.sample.link_error = true;
        assert_eq!(step(&mut r, Some(packet(1., 0)), &[]), [191; 2]);
        r.sample.link_error = false;
        for _ in 0..50 {
            let cmd = r.frame(1, 0, [0; 5]);
            step(&mut r, Some(packet(0., 0)), &cmd);
        }
        let turn = r.frame(1, 0, [0, 500, 0, 0, 0]);
        assert_eq!(step(&mut r, Some(packet(0., 0)), &turn), [-150, 150]);
        r.sample.link_error = true;
        assert_eq!(step(&mut r, Some(packet(-1., 0)), &[]), [-191; 2]);
        assert!(!r.ctrl.link.online(r.sample.now_ms));
        assert_eq!(r.ctrl.loops.target, [0; 2]);
        r.sample.link_error = false;
        let turn = r.frame(1, 0, [0, 500, 0, 0, 0]);
        assert_eq!(step(&mut r, Some(packet(1., 0)), &turn), [191; 2]);
        assert!(r.ctrl.balancing());
        r.sample.link_error = true;
        // A valid stop following the damaged byte takes precedence.
        let stop = r.frame(4, 0, [0; 5]);
        assert_eq!(step(&mut r, Some(packet(1., 0)), &stop), [0; 2]);
        assert_eq!(r.ctrl.fault, Fault::Emergency);
    }

    #[test]
    fn voltage_transients_and_full_3s_headroom_ride_through_until_sustained_sag() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        r.sample.battery_mv = 13250; // freshly charged 3S + divider/Vref tolerance
        assert_eq!(step(&mut r, Some(packet(1., 0)), &[]), [191; 2]);
        assert!(r.ctrl.balancing());
        // Transient 25 ms motor reversal sag to 8.8 V must not kill balance.
        r.sample.battery_mv = 8800;
        for i in 0..5 {
            let p = (i % 2 == 0).then(|| packet(1., 0));
            assert_eq!(step(&mut r, p, &[]), [191; 2]);
            assert!(r.ctrl.balancing());
        }
        r.sample.battery_mv = 11500;
        assert_eq!(step(&mut r, Some(packet(1., 0)), &[]), [191; 2]);
        // Sustained 100 ms undervoltage (< 10.2 V for 20 ticks) still trips.
        r.sample.battery_mv = 9800;
        for i in 0..20 {
            let p = (i % 2 == 0).then(|| packet(1., 0));
            let pwm = step(&mut r, p, &[]);
            assert_eq!(pwm == [0; 2], i == 19);
        }
        assert_eq!(r.ctrl.fault, Fault::Power);
    }

    fn paused() -> Rig {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        assert_eq!(step(&mut r, Some(packet(51., 0)), &[]), [0; 2]);
        assert_eq!(r.ctrl.fault, Fault::Fallen);
        assert_eq!(r.ctrl.recovery_report().unwrap()[11], 5);
        assert!(r.ctrl.waiting_for_pickup());
        r
    }

    #[test]
    fn returning_within_posture_bounds_resumes_immediately_even_at_cg_offset() {
        let mut r = paused();
        // Even if the vehicle's natural CG balance angle is 3.5° (outside the
        // old ±2° trap) and wheels are spinning as it touches down, returning
        // within ±50° Roll / ±10° Pitch immediately resumes 0327 feedback.
        r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(3);
        r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(3);
        assert_eq!(step(&mut r, Some(packet(3.5, 0)), &[]), [669; 2]);
        assert!(r.ctrl.balancing());
        assert_eq!(r.ctrl.fault, Fault::None);
        assert_eq!(r.ctrl.recovery_report().unwrap()[11], 4);
    }

    #[test]
    fn lock_emergency_and_hardware_failures_win_while_inhibited() {
        for reason in [
            Fault::None,
            Fault::Emergency,
            Fault::Imu,
            Fault::Timing,
            Fault::Power,
        ] {
            let mut r = paused();
            let mut cmd = None;
            match reason {
                Fault::None => cmd = Some(r.frame(3, 0, [0; 5])),
                Fault::Emergency => cmd = Some(r.frame(4, 0, [0; 5])),
                Fault::Imu => r.sample.imu_ok = false,
                Fault::Timing => r.sample.timing_ok = false,
                Fault::Power => r.sample.battery_mv = 3550,
                _ => unreachable!(),
            }
            assert_eq!(
                step(
                    &mut r,
                    Some(packet(1., 0)),
                    cmd.as_ref().map_or(&[][..], |v| &v[..])
                ),
                [0; 2]
            );
            assert!(!r.ctrl.waiting_for_pickup());
            assert_eq!(r.ctrl.recovery_report().unwrap()[11], 2);
            if reason != Fault::None {
                assert_eq!(r.ctrl.fault, reason);
            }
            r.sample.imu_ok = true;
            r.sample.timing_ok = true;
            r.sample.battery_mv = 11550;
            for _ in 0..40 {
                assert_eq!(step(&mut r, Some(packet(1., 0)), &[]), [0; 2]);
            }
        }
    }

    #[test]
    fn pickup_never_replays_steering_or_accepts_stale_drive() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        for i in 0..60 {
            let frame = (i % 10 == 0 && i > 0).then(|| r.frame(1, 0, [0; 5]));
            assert_eq!(
                step(
                    &mut r,
                    Some(packet(0., 0)),
                    frame.as_ref().map_or(&[][..], |v| &v[..])
                ),
                [0; 2]
            );
        }
        let turn = r.frame(1, 0, [0, 500, 0, 0, 0]);
        assert_eq!(step(&mut r, Some(packet(0., 0)), &turn), [-150, 150]);
        assert_eq!(step(&mut r, Some(packet(-51., 0)), &[]), [0; 2]);
        for _ in 0..5 {
            let moving = r.frame(1, 0, [0, 500, 0, 0, 0]);
            assert_eq!(step(&mut r, Some(packet(0., 0)), &moving), [0; 2]);
        }
        assert!(r.ctrl.balancing());
        assert_eq!(r.ctrl.loops.target, [0; 2]);
        assert!(!r.ctrl.link.online(r.sample.now_ms));
        assert_eq!(step(&mut r, Some(packet(1., 0)), &turn), [191; 2]);
    }

    #[test]
    fn even_an_unreported_pickup_revokes_the_mac_drive_bit() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        // 0..300 ms, ACK continuous zero heartbeats to establish a session.
        for i in 0..=60 {
            let cmd = (i > 0 && i % 10 == 0).then(|| r.frame(1, 0, [0; 5]));
            step(
                &mut r,
                Some(packet(0., 0)),
                cmd.as_ref().map_or(&[][..], |v| &v[..]),
            );
        }
        assert_eq!((r.report[8], r.report[35] & 4), (2, 4));
        // A complete pause/resume in the gap between telemetry at 300 and 400.
        for i in 1..=60 {
            let p = if i == 1 {
                Some(packet(51., 0))
            } else {
                (i % 2 == 0).then(|| packet(0., 0))
            };
            let cmd = (i % 10 == 0).then(|| r.frame(1, 0, [0; 5]));
            assert_eq!(
                step(&mut r, p, cmd.as_ref().map_or(&[][..], |v| &v[..])),
                [0; 2]
            );
            if i == 20 {
                assert_eq!((r.report[8], r.report[35] & 4), (2, 0));
                assert!(r.ctrl.link.online(r.sample.now_ms));
            }
        }
        assert_eq!((r.report[8], r.report[35] & 4), (2, 4));
    }

    #[test]
    fn sustained_hand_tilt_keeps_driving_and_beyond_50_deg_recovers_immediately() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        for _ in 0..60 {
            assert_eq!(step(&mut r, Some(packet(-31.46, 0)), &[]), [-1000; 2]);
            assert!(r.ctrl.balancing());
        }
        assert_eq!(step(&mut r, Some(packet(-51., 0)), &[]), [0; 2]);
        assert_eq!(r.ctrl.fault, Fault::Fallen);
        assert!(r.ctrl.waiting_for_pickup());
        assert_eq!(step(&mut r, Some(packet(-1., 0)), &[]), [-191; 2]);
        assert_eq!(r.ctrl.fault, Fault::None);
    }

    #[test]
    fn first_valid_pose_reaches_both_bridges_without_radio_or_still_time() {
        for bias in [true, false] {
            for (roll, rate, pwm) in [
                (-31.46, 0, -1000),
                (31.46, 0, 1000),
                (1., 0, 191),
                (-1., 0, -191),
                (0., 100, 21),
                (0., 0, 0),
            ] {
                let mut r = Rig::new();
                r.ctrl = Controller::direct_boot(bias, true);
                let mut p = packet(roll, rate);
                if roll.abs() > 30. {
                    p.accel = [0, if roll < 0. { 8551 } else { -8551 }, 13978];
                }
                assert_eq!(step(&mut r, Some(p), &[]), [pwm; 2]);
                assert_eq!(r.ctrl.state, State::Balancing);
                assert_eq!(r.ctrl.fault, Fault::None);
                assert!(!r.ctrl.imu.calibrated());
                assert_eq!(r.ctrl.recovery_report().unwrap()[11], 4);
                assert!(r.ctrl.status_led(999));
                assert!(!r.ctrl.link.online(0));
            }
        }
    }

    #[test]
    fn first_tick_obeys_stock_limits_and_stop_has_priority() {
        for (roll, pitch, expected) in [
            (50., 10., 1000),
            (-50., -10., -1000),
            (50.01, 0., 0),
            (-50.01, 0., 0),
            (1., 10.01, 0),
            (-1., -10.01, 0),
        ] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            let mut p = packet(roll, 0);
            p.pose.pitch = pitch;
            assert_eq!(step(&mut r, Some(p), &[]), [expected; 2]);
            assert_eq!(r.ctrl.fault == Fault::Fallen, expected == 0);
        }
        for op in [3, 4] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            let stop = r.frame(op, 0, [0; 5]);
            assert_eq!(step(&mut r, Some(packet(-31.46, 0)), &stop), [0; 2]);
            assert!(!r.ctrl.state.powered());
            assert_eq!(r.ctrl.recovery_report().unwrap()[11], 2);
        }
    }

    #[test]
    fn large_tilt_continues_driving_with_speed_loop_like_official_0327() {
        for returning in [false, true] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            for i in 0..56 {
                let roll = if returning {
                    -31.46 + (i / 2).min(24) as f32 * 0.5
                } else {
                    -31.46
                };
                let frame = (i % 2 == 0).then(|| packet(roll, 0));
                r.sample.encoders[0] = r.sample.encoders[0].wrapping_sub(1);
                r.sample.encoders[1] = r.sample.encoders[1].wrapping_add(1);
                assert_eq!(step(&mut r, frame, &[]), [-1000; 2]);
            }
            assert_eq!(r.ctrl.fault, Fault::None);
            assert!(r.ctrl.balancing());
        }
    }

    #[test]
    fn battery_cold_start_only_once_even_across_tick_rollover() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        r.sample.now_ms = u32::MAX - 4;
        assert_eq!(step(&mut r, Some(packet(1., 0)), &[]), [191; 2]);
        let stop = r.frame(3, 0, [0; 5]);
        assert_eq!(step(&mut r, None, &stop), [0; 2]);
        for i in 0..500 {
            let frame = (i % 2 == 0).then(|| packet(1., 0));
            assert_eq!(step(&mut r, frame, &[]), [0; 2]);
        }
        assert_eq!(r.ctrl.state, State::Locked);
        assert!(!r.ctrl.status_led(0));
        assert_eq!(r.ctrl.recovery_report().unwrap()[11], 2);
    }

    #[test]
    fn rx_overflow_or_usb_cancels_the_only_automatic_start() {
        for usb in [true, false] {
            let mut r = Rig::new();
            r.ctrl = Controller::direct_0327();
            r.sample.battery_mv = if usb { 3490 } else { 11500 };
            let rx: &[u8] = if usb { &[] } else { &[0; 33] };
            assert_eq!(step(&mut r, Some(packet(1., 0)), rx), [0; 2]);
            r.sample.battery_mv = 11500;
            for i in 1..500 {
                let frame = (i % 2 == 0).then(|| packet(1., 0));
                assert_eq!(step(&mut r, frame, &[]), [0; 2]);
            }
            assert_eq!(r.ctrl.recovery_report().unwrap()[11], 2);
            assert_eq!(r.ctrl.state, if usb { State::Locked } else { State::Fault });
        }
    }

    #[test]
    fn same_gyro_word_and_actual_encoder_wraps_reach_the_correct_pwm_cycle() {
        let mut r = ready();
        arm(&mut r);
        // The arm tick has already entered the controller. Seven 5 ms
        // samples with TIM3=+2 and TIM4=-3 produce 35 counts. The updated
        // PI (10.5*7 + 10.5*0.1) must not appear before tick nine.
        for _ in 0..7 {
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(2);
            r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(3);
            assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [0, 0]);
            assert_eq!(r.ctrl.wheels.delta, [2, 3]);
        }
        assert_eq!(step(&mut r, Some(packet(0., 0)), &[]), [74, 74]);
        assert_eq!(step(&mut r, Some(packet(1., -100)), &[]), [244, 244]);
        let lock = r.frame(3, 0, [0; 5]);
        assert_eq!(step(&mut r, None, &lock), [0, 0]);
        assert_eq!(r.ctrl.state, State::Locked);
    }

    #[test]
    fn only_native_configuration_and_upright_arm_are_accepted() {
        let mut r = ready();
        let initial = r.ctrl.config;
        for (op, flags, words) in [
            (10, 0x4b, [65, 350, 5, 30, 0]),
            (6, 0x4b, [65, 350, 5, 30, 0]),
            (12, 0x28, [1913, 210, 700, 100, 0]),
            (12, 8, [1913 | (2 << 12), 210, 700, 100, 0]),
            (11, 0x96, [2, 0, 0, 0, 0]),
        ] {
            let cmd = r.frame(op, flags, words);
            assert_eq!(step(&mut r, Some(packet(0., 0)), &cmd), [0, 0]);
            assert_eq!(r.ctrl.state, State::Locked);
            assert_eq!(r.ctrl.config, initial);
        }
        assert_eq!(r.ctrl.link.rejected, 5);
        let cmd = r.frame(12, 8, [1800, 210, 700, 100, 0]);
        assert_eq!(step(&mut r, Some(packet(0., 0)), &cmd), [0, 0]);
        assert_eq!(r.ctrl.config.gains[0], 1800);
    }

    #[test]
    fn startup_and_invalid_reads_cannot_fabricate_level() {
        let mut r = Rig::new();
        r.ctrl = Controller::direct_0327();
        assert_eq!(step(&mut r, None, &[]), [0, 0]);
        assert_eq!(r.ctrl.fault, Fault::Imu);
        let mut r = ready();
        arm(&mut r);
        assert_eq!(step(&mut r, Some(packet(2., 0)), &[]), [382, 382]);
        r.sample.imu_ok = false;
        assert_eq!(step(&mut r, Some(packet(2., 0)), &[]), [0; 2]);
        assert_eq!(r.ctrl.fault, Fault::Imu);
        r.sample.imu_ok = true;
        assert_eq!(step(&mut r, Some(packet(-2., 0)), &[]), [0; 2]);
        assert_eq!(r.ctrl.state, State::Fault);
    }

    #[test]
    fn fifo_q30_sign_gyro_offsets_norm_and_gesture_footer() {
        let mut b = [0u8; 32];
        b[0..4].copy_from_slice(&(-(1_i32 << 30)).to_be_bytes());
        b[16..18].copy_from_slice(&(-1024i16).to_be_bytes());
        b[22..24].copy_from_slice(&(-300i16).to_be_bytes());
        b[28..].fill(0xff);
        let p = DmpPacket::decode(&b).unwrap();
        assert_eq!(p.pose.roll, 0.);
        assert_eq!(p.pose.pitch, 0.);
        assert_eq!(p.pose.gyro_x, -300);
        assert_eq!(p.accel[0], -1024);
        assert!(DmpPacket::decode(&[0u8; 32]).is_none());
        assert!(DmpPacket::decode(&[0x80u8; 32]).is_none());
    }

    #[test]
    fn original_inhibit_thresholds_and_reset_pid_do_not_change_boot_gains() {
        let mut inner = Loop::default();
        let run = |x, y| Pose {
            roll: x,
            pitch: y,
            gyro_x: 0,
        };
        for (roll, pitch, blocked, stopped) in [
            (50., 10., false, false),
            (-50., -10., false, false),
            (50.01, 0., true, true),
            (0., -10.01, true, false),
        ] {
            let out = inner.step(
                run(roll, pitch),
                [0; 2],
                Motion::default(),
                Gains::default(),
            );
            assert_eq!((out.inhibited, out.stopflag), (blocked, stopped));
            if blocked {
                assert_eq!(out.duties(), [0, 0]);
            } else {
                assert_eq!(out.compares()[0].unsigned_abs(), 3000);
            }
        }
        assert_eq!(Gains::default().vp, 7.);
        assert_eq!(Gains::default().vi, 0.1);
        assert_eq!(Gains::reset_preset().vp, 8.);
        assert_eq!(Gains::reset_preset().vi, 0.4);
    }

    #[test]
    fn loss_of_link_cancels_displacement_without_clearing_measured_speed() {
        let mut inner = Loop::default();
        let mut out = stock::Output::default();
        for _ in 0..8 {
            out = inner.step(
                Pose::default(),
                [2, -3],
                Motion {
                    speed: 800.,
                    ..Motion::default()
                },
                Gains::default(),
            );
        }
        assert_eq!(out.position, 812.);
        inner.hold_here(7.);
        let next = inner.step(Pose::default(), [0; 2], Motion::default(), Gains::default());
        assert_eq!(next.position, 0.);
        assert_eq!(next.speed_used, 84.);
        assert_eq!(next.filtered, 12.);
    }

    #[test]
    fn smooth_loop_dmp_synchronized_stiffness_and_voltage_norm() {
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        assert_eq!(r.ctrl.effective_gains(), [1913, 220, 680, 115, 0]);

        // Exact zero and linear near upright rest (no deadzone gain spike).
        r.sample.battery_mv = 11_350;
        let zero_out = r.ctrl.step_dmp(r.sample, Some(packet(0.0, 0)), &[]);
        assert_eq!(zero_out.motors, [0, 0]);

        // DMP gyro_x + angular-acceleration phase lead provides stronger immediate damping,
        // and configuring kd == 0 zeroes out all rate and phase-lead terms cleanly.
        r.sample.now_ms += 5;
        let damp = r.ctrl.step_dmp(r.sample, Some(packet(0.0, -656)), &[]);
        assert_eq!(damp.motors, [-145, -145]);
        let mut zero_kd = crate::smooth::SmoothLoop::default();
        zero_kd.step(
            Pose::default(),
            [0, 0],
            Motion::default(),
            Gains {
                kp: 191.3,
                kd: 0.0,
                vp: 6.80,
                vi: 0.115,
                zero: 0.0,
            },
            11_350,
        );
        let no_d = zero_kd.step(
            Pose {
                roll: 0.0,
                pitch: 0.0,
                gyro_x: -656,
            },
            [0, 0],
            Motion::default(),
            Gains {
                kp: 191.3,
                kd: 0.0,
                vp: 6.80,
                vi: 0.115,
                zero: 0.0,
            },
            11_350,
        );
        assert_eq!(no_d.duties, [0, 0]);

        // Full-charge 12.5 V scales PWM down relative to 10.4 V for consistent torque.
        let mut high_v = Controller::smooth_boot(true, true);
        let mut low_v = Controller::smooth_boot(true, true);
        let mut s_hi = r.sample;
        s_hi.battery_mv = 12_500;
        let mut s_lo = r.sample;
        s_lo.battery_mv = 10_400;
        let m_hi = high_v.step_dmp(s_hi, Some(packet(2.0, 0)), &[]).motors[0];
        let m_lo = low_v.step_dmp(s_lo, Some(packet(2.0, 0)), &[]).motors[0];
        assert!(
            m_hi < m_lo,
            "expected voltage normalization: {m_hi} vs {m_lo}"
        );
    }

    #[test]
    fn smooth_loop_interpolates_speed_and_compensates_single_encoder_dropout() {
        use crate::smooth::SmoothLoop;
        let gains = Gains {
            kp: 191.3,
            kd: 0.185,
            vp: 5.80,
            vi: 0.095,
            zero: 0.0,
        };

        // (a) 200 Hz sliding-window immediate velocity response on tick 0 (vs 40 ms
        // staircase dead-time in stock::Loop).
        let mut step_resp = SmoothLoop::default();
        let t0 = step_resp.step(Pose::default(), [16, 16], Motion::default(), gains, 11_350);
        assert!(
            t0.duties[0] >= 7 && t0.duties[0] == t0.duties[1],
            "expected immediate 5 ms velocity response on tick 0, got {:?}",
            t0.duties
        );

        // (b) Near-zero 2-count asymmetry (e.g. gear backlash) must NOT trigger 2x jump.
        let mut tiny_asym = SmoothLoop::default();
        let mut tiny_sym = SmoothLoop::default();
        for i in 0..24 {
            let step_a = if i % 8 == 0 { [0, 2] } else { [0, 0] };
            let step_s = if i % 8 == 0 { [1, 1] } else { [0, 0] };
            let a = tiny_asym.step(Pose::default(), step_a, Motion::default(), gains, 11_350);
            let s = tiny_sym.step(Pose::default(), step_s, Motion::default(), gains, 11_350);
            assert_eq!(
                a.duties, s.duties,
                "2-count asymmetry must not trigger 2x reconstruction at tick {i}"
            );
        }

        // Sustained single-encoder forward dropout AND real-car defective Hall B
        // (negative -1 chatter forward, 75% efficiency reverse) achieve 1:1 symmetry
        // immediately without rectifying zero-mean balance oscillations into forward run-away.
        let mut fwd_dropout = SmoothLoop::default();
        let mut rev_both = SmoothLoop::default();
        for _ in 0..120 {
            fwd_dropout.step(Pose::default(), [0, 4], Motion::default(), gains, 11_350);
            rev_both.step(Pose::default(), [-4, -4], Motion::default(), gains, 11_350);
        }
        let f = fwd_dropout.step(Pose::default(), [0, 4], Motion::default(), gains, 11_350);
        let b = rev_both.step(Pose::default(), [-4, -4], Motion::default(), gains, 11_350);
        assert!(
            (f.duties[0] + b.duties[0]).abs() <= 2,
            "expected 1:1 forward/reverse symmetry, got {} vs {}",
            f.duties[0],
            b.duties[0]
        );

        let mut asym_osc = SmoothLoop::default();
        let mut sym_osc = SmoothLoop::default();
        for cycle in 0..40 {
            // Forward half-cycle (8 ticks): right encoder chatters -1..0, left reads +4.
            // Reverse half-cycle (8 ticks): right encoder reads -3 (75%), left reads -4.
            let asym_counts = if cycle % 2 == 0 { [-1, 4] } else { [-3, -4] };
            let sym_counts = if cycle % 2 == 0 { [4, 4] } else { [-4, -4] };
            for _ in 0..8 {
                asym_osc.step(
                    Pose::default(),
                    asym_counts,
                    Motion::default(),
                    gains,
                    11_350,
                );
                sym_osc.step(
                    Pose::default(),
                    sym_counts,
                    Motion::default(),
                    gains,
                    11_350,
                );
            }
        }
        let asym_now = asym_osc.step(Pose::default(), [0, 0], Motion::default(), gains, 11_350);
        let sym_now = sym_osc.step(Pose::default(), [0, 0], Motion::default(), gains, 11_350);
        assert!(
            (asym_now.duties[0] - sym_now.duties[0]).abs() <= 3,
            "asymmetric Hall-B oscillation must track ideal symmetric encoders without rectified windup, got {:?} vs {:?}",
            asym_now.duties,
            sym_now.duties
        );

        // Once degraded_wheel is latched, slowing down to 1-count micro-motion near
        // upright hover MUST retain 2 * healthy_wheel without dropping velocity gain!
        for _ in 0..8 {
            asym_osc.step(Pose::default(), [-1, 1], Motion::default(), gains, 11_350);
            sym_osc.step(Pose::default(), [1, 1], Motion::default(), gains, 11_350);
        }
        let asym_quiet = asym_osc.step(Pose::default(), [0, 0], Motion::default(), gains, 11_350);
        let sym_quiet = sym_osc.step(Pose::default(), [0, 0], Motion::default(), gains, 11_350);
        assert!(
            (asym_quiet.duties[0] - sym_quiet.duties[0]).abs() <= 2,
            "latched degraded-encoder compensation must not drop out as movement quiets down: {:?} vs {:?}",
            asym_quiet.duties,
            sym_quiet.duties
        );
    }

    #[test]
    fn smooth_bumpless_decay_slew_rate_and_uart_noise_tolerance() {
        use crate::smooth::SmoothLoop;
        let gains = Gains {
            kp: 191.3,
            kd: 0.210,
            vp: 7.0,
            vi: 0.100,
            zero: 0.0,
        };

        // (c) Bumpless velocity & position decay on hold_here / joystick release:
        // on a stationary upright body, +speed commands forward lean initiation
        // (negative initial wheel torque) and decays smoothly back to 0 without
        // abrupt torque steps when hold_here is triggered.
        let mut loop_state = SmoothLoop::default();
        let mut last_drive = 0i16;
        for _ in 0..30 {
            let out = loop_state.step(
                Pose::default(),
                [0, 0],
                Motion {
                    speed: 500.0,
                    ..Motion::default()
                },
                gains,
                11_350,
            );
            last_drive = out.duties[0];
        }
        assert!(last_drive < -400);
        loop_state.hold_here(gains.vp);
        let mut prev = last_drive;
        for _ in 0..45 {
            let out = loop_state.step(Pose::default(), [0, 0], Motion::default(), gains, 11_350);
            let step_diff = (out.duties[0] - prev).abs();
            assert!(
                step_diff <= 22,
                "expected smooth bumpless decay without torque jump, got {prev} -> {}",
                out.duties[0]
            );
            assert!(out.duties[0] >= prev);
            prev = out.duties[0];
        }
        assert!(prev.abs() < last_drive.abs() / 5);

        // (d) Steering command slew-rate limit (max 25.0 per 5 ms tick).
        let mut steer = SmoothLoop::default();
        let turn_cmd = Motion {
            direction: 200.0,
            ..Motion::default()
        };
        let t1 = steer.step(Pose::default(), [0, 0], turn_cmd, gains, 11_350);
        assert_eq!(t1.duties, [-25, 25]);
        let t2 = steer.step(Pose::default(), [0, 0], turn_cmd, gains, 11_350);
        assert_eq!(t2.duties, [-50, 50]);
        for _ in 0..6 {
            steer.step(Pose::default(), [0, 0], turn_cmd, gains, 11_350);
        }
        let t8 = steer.step(Pose::default(), [0, 0], turn_cmd, gains, 11_350);
        assert_eq!(t8.duties, [-200, 200]);

        // (e) Single noisy UART byte in smooth autonomous mode does NOT revoke active steering!
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;
        for i in 0..50 {
            let cmd = (i > 0 && i % 5 == 0).then(|| r.frame(1, 0, [0; 5]));
            let p = (i % 2 == 0).then(|| packet(0.0, 0));
            step(&mut r, p, cmd.as_ref().map_or(&[][..], |b| &b[..]));
        }
        assert_eq!(r.ctrl.link.rejected, 0);
        let turn = r.frame(1, 0, [0, 500, 0, 0, 0]);
        let s1 = step(&mut r, Some(packet(0.0, 0)), &turn);
        assert_eq!(s1, [-25, 25]);
        // Inject a single UART link_error while steering is active.
        r.sample.link_error = true;
        let s2 = step(&mut r, None, &[]);
        r.sample.link_error = false;
        assert_eq!(
            s2,
            [-50, 50],
            "single noisy UART byte must not drop steering"
        );
        assert!(r.ctrl.link.online(r.sample.now_ms));
        assert_eq!(r.ctrl.link.rejected, 1);

        // Genuine link loss (300 ms without heartbeats) still expires steering cleanly.
        for i in 0..65 {
            let p = (i % 2 == 0).then(|| packet(0.0, 0));
            step(&mut r, p, &[]);
        }
        assert!(!r.ctrl.link.online(r.sample.now_ms));
        assert_eq!(r.ctrl.loops.target, [0, 0]);
        // Emergency stop right after a noisy byte still takes immediate priority!
        r.sample.link_error = true;
        let stop = r.frame(4, 0, [0; 5]);
        assert_eq!(step(&mut r, Some(packet(1.0, 0)), &stop), [0, 0]);
        assert_eq!(r.ctrl.fault, Fault::Emergency);
    }

    #[test]
    fn smooth_transient_timing_and_imu_dropouts_recover_while_sustained_faults_latch() {
        // Invalid pose at tick 0 cold boot must still immediately latch Fault::Imu.
        let mut bad_boot = Rig::new();
        bad_boot.ctrl = Controller::smooth_boot(true, true);
        assert_eq!(step(&mut bad_boot, None, &[]), [0, 0]);
        assert_eq!(bad_boot.ctrl.state, State::Fault);
        assert_eq!(bad_boot.ctrl.fault, Fault::Imu);
        assert_eq!(step(&mut bad_boot, Some(packet(1.0, 0)), &[]), [0, 0]);
        assert_eq!(bad_boot.ctrl.state, State::Fault);

        // Single-tick and 2-tick timing jitter pause output to [0, 0] and recover;
        // 3 consecutive bad timing ticks (15 ms) permanently latch Fault::Timing.
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;
        let full_1deg = step(&mut r, Some(packet(1.0, 0)), &[])[0];
        assert!(full_1deg > 0);
        r.sample.timing_ok = false;
        assert_eq!(step(&mut r, None, &[]), [0, 0]);
        assert!(!r.ctrl.balancing());
        assert_eq!(r.ctrl.state, State::Balancing);
        assert_eq!(step(&mut r, Some(packet(1.0, 0)), &[]), [0, 0]);
        assert_eq!(r.ctrl.fault, Fault::None);
        r.sample.timing_ok = true;
        let resumed = step(&mut r, None, &[]);
        // Transient pause must resume at 100% upright authority (not 25% re-engage throttle!).
        assert_eq!(resumed, [full_1deg, full_1deg]);
        assert!(r.ctrl.balancing());

        // Now 3 consecutive timing faults must latch Fault::Timing.
        r.sample.timing_ok = false;
        assert_eq!(step(&mut r, Some(packet(1.0, 0)), &[]), [0, 0]);
        assert_eq!(step(&mut r, None, &[]), [0, 0]);
        assert_eq!(r.ctrl.state, State::Balancing);
        assert_eq!(step(&mut r, Some(packet(1.0, 0)), &[]), [0, 0]);
        assert_eq!(r.ctrl.state, State::Fault);
        assert_eq!(r.ctrl.fault, Fault::Timing);
        r.sample.timing_ok = true;
        assert_eq!(step(&mut r, Some(packet(1.0, 0)), &[]), [0, 0]);

        // 25 ms transient IMU dropout (5 ticks) pauses output to [0, 0] and recovers
        // when a fresh valid packet arrives; 8 consecutive ticks (40 ms) latch Fault::Imu.
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;
        assert!(step(&mut r, Some(packet(1.5, 0)), &[])[0] > 0);
        r.sample.imu_ok = false;
        for _ in 0..5 {
            assert_eq!(step(&mut r, None, &[]), [0, 0]);
            assert!(!r.ctrl.balancing());
            assert_eq!(r.ctrl.state, State::Balancing);
            assert_eq!(r.ctrl.fault, Fault::None);
        }
        r.sample.imu_ok = true;
        // Without a fresh packet after dropout, pose remains invalid.
        assert_eq!(step(&mut r, None, &[]), [0, 0]);
        assert_eq!(r.ctrl.state, State::Balancing);
        // Fresh valid pose clears bad_imu and resumes closed-loop balance!
        let recovered = step(&mut r, Some(packet(1.5, 0)), &[]);
        assert!(recovered[0] > 0 && recovered[0] == recovered[1]);
        assert!(r.ctrl.balancing());

        // Stale DMP stream rides through 1–2 delayed packets up to SMOOTH_DMP_TIMEOUT_MS
        // (35 ms = 7 ticks: ages 0..=30 ms), pauses at 35 ms, and permanently latches
        // Fault::Imu after 8 consecutive invalid ticks (40 ms).
        let mut stale = Rig::new();
        stale.ctrl = Controller::smooth_boot(true, true);
        stale.sample.battery_mv = 11_350;
        assert!(step(&mut stale, Some(packet(1.0, 0)), &[])[0] > 0); // age 0
        for _ in 0..6 {
            assert!(step(&mut stale, None, &[])[0] > 0); // ages 5, 10, 15, 20, 25, 30 (< 35 ms)
        }
        for i in 0..8 {
            assert_eq!(step(&mut stale, None, &[]), [0, 0]);
            assert_eq!(stale.ctrl.state == State::Fault, i == 7);
        }
        assert_eq!(stale.ctrl.fault, Fault::Imu);
    }

    #[test]
    fn smooth_voltage_filters_ride_through_adc_spikes_and_latch_brownout() {
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;
        let base_pwm = step(&mut r, Some(packet(2.0, 0)), &[]);
        assert!(base_pwm[0] > 300);

        // Single-tick 13.5 V regenerative spike rides through without tripping
        // Fault::Power and smooth IIR keeps PWM torque perturbation minimal.
        r.sample.battery_mv = 13_500;
        let spike_hi = step(&mut r, None, &[]);
        assert_eq!(r.ctrl.state, State::Balancing);
        assert_eq!(r.ctrl.fault, Fault::None);
        assert!((spike_hi[0] - base_pwm[0]).abs() <= 6);

        r.sample.battery_mv = 11_350;
        assert!(step(&mut r, Some(packet(2.0, 0)), &[])[0] > 300);

        // Single-tick 6.0 V raw ADC glitch outputs [0, 0] on that tick
        // without clearing autonomous or latching Fault::Power.
        r.sample.battery_mv = 6_000;
        assert_eq!(step(&mut r, None, &[]), [0, 0]);
        assert!(!r.ctrl.balancing());
        assert_eq!(r.ctrl.state, State::Balancing);
        assert_eq!(r.ctrl.fault, Fault::None);

        r.sample.battery_mv = 11_350;
        let after_low = step(&mut r, Some(packet(2.0, 0)), &[]);
        assert!(after_low[0] > 0 && r.ctrl.balancing());

        // Sustained 9.776 V brownout under light 1.0° holding load (~191‰)
        // latches Fault::Power within the 150 ms (30-tick) brownout window.
        let mut brownout = Rig::new();
        brownout.ctrl = Controller::smooth_boot(true, true);
        brownout.sample.battery_mv = 11_350;
        for i in 0..6 {
            let p = (i % 2 == 0).then(|| packet(1.0, 0));
            assert!(step(&mut brownout, p, &[])[0] > 0);
        }
        brownout.sample.battery_mv = 9_776;
        let mut tripped_at = None;
        for i in 1..=30 {
            let p = (i % 2 == 0).then(|| packet(1.0, 0));
            let out = step(&mut brownout, p, &[]);
            if brownout.ctrl.state == State::Fault {
                assert_eq!(out, [0, 0]);
                tripped_at = Some(i);
                break;
            }
        }
        assert!(
            matches!(tripped_at, Some(20..=29)),
            "expected light-load 9.776 V brownout trip in 20..=29 ticks, got {tripped_at:?}"
        );
        assert_eq!(brownout.ctrl.fault, Fault::Power);

        // Real-car motor plug-braking load sag: a 11.14 V 3S 18650 pack sagging
        // down to 8.2 V (and dipping to 5.6 V on reversal transients) during
        // ±1000‰ catching MUST NOT false-trip Fault::Power (code=3)!
        let mut plug_catch = Rig::new();
        plug_catch.ctrl = Controller::smooth_boot(true, true);
        plug_catch.sample.battery_mv = 11_140;
        assert_eq!(
            step(&mut plug_catch, Some(packet(-6.0, -200)), &[]),
            [-1000, -1000]
        );
        for i in 0..60 {
            plug_catch.sample.battery_mv = if i % 15 == 0 { 5_600 } else { 8_200 };
            let angle = if (i / 10) % 2 == 0 { -6.0 } else { 6.0 };
            let out = step(&mut plug_catch, Some(packet(angle, 0)), &[]);
            assert_eq!(plug_catch.ctrl.state, State::Balancing);
            assert_eq!(plug_catch.ctrl.fault, Fault::None);
            assert_eq!(out[0].abs(), 1000, "plug-braking catch cut out at tick {i}");
        }

        // Sustained extreme drop (< 6.5 V) and sustained overvoltage (> 13.35 V) also latch.
        let mut vdrop = Rig::new();
        vdrop.ctrl = Controller::smooth_boot(true, true);
        vdrop.sample.battery_mv = 11_350;
        step(&mut vdrop, Some(packet(1.0, 0)), &[]);
        vdrop.sample.battery_mv = 5_000;
        for i in 0..10 {
            let p = (i % 2 == 0).then(|| packet(1.0, 0));
            assert_eq!(step(&mut vdrop, p, &[]), [0, 0]);
        }
        assert_eq!(vdrop.ctrl.fault, Fault::Power);

        let mut ov = Rig::new();
        ov.ctrl = Controller::smooth_boot(true, true);
        ov.sample.battery_mv = 13_250;
        step(&mut ov, Some(packet(1.0, 0)), &[]);
        ov.sample.battery_mv = 13_800;
        for i in 0..10 {
            let p = (i % 2 == 0).then(|| packet(1.0, 0));
            step(&mut ov, p, &[]);
        }
        assert_eq!(ov.ctrl.fault, Fault::Power);
    }

    #[test]
    fn smooth_pickup_freespin_standby_and_reengagement_torque_ramp() {
        // (a) Unloaded high-speed wheel free-spin in the air triggers mode-5
        // standby ([0, 0]), sets waiting_for_pickup(), and clears integrators.
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;

        // Cold boot has full proportional torque immediately (no startup attenuation).
        let cold = step(&mut r, Some(packet(2.0, 0)), &[]);
        let full_2deg = cold[0];
        assert!(full_2deg >= 345);

        // Simulate lifting the car at 4° with unloaded wheels spinning at 25 counts/5ms
        // (200 counts per 40 ms window >= 160) while body fails to pitch back.
        let mut entered_standby = false;
        for i in 0..36 {
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(25);
            r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(25);
            let p = (i % 2 == 0).then(|| packet(4.0, 20));
            let out = step(&mut r, p, &[]);
            if r.ctrl.waiting_for_pickup() {
                assert_eq!(out, [0, 0]);
                entered_standby = true;
                break;
            }
        }
        assert!(
            entered_standby,
            "expected unloaded free-spin to enter pickup standby"
        );
        assert_eq!(r.ctrl.state, State::Fault);
        assert_eq!(r.ctrl.fault, Fault::Fallen);
        assert_eq!(r.ctrl.recovery_report().unwrap()[11], 5);

        // While wheels are still coasting (> 2 counts/tick) or tilted > 8°, stay in standby.
        for i in 0..10 {
            r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(5);
            let p = (i % 2 == 0).then(|| packet(2.0, 0));
            assert_eq!(step(&mut r, p, &[]), [0, 0]);
            assert!(r.ctrl.waiting_for_pickup());
        }

        // (b) Put the car down quietly (|wheel| <= 2, |angle| <= 8°, |gyro_x| <= 500)
        // for 30 consecutive ticks (150 ms) -> resumes with 20-tick 25%..100% torque ramp
        // and cleared velocity/position integrators (no windup slam!).
        for i in 0..29 {
            let p = (i % 2 == 0).then(|| packet(2.0, 0));
            assert_eq!(step(&mut r, p, &[]), [0, 0]);
            assert!(r.ctrl.waiting_for_pickup());
        }
        let mut prev_duty = 0;
        for tick in 0..20 {
            let p = (tick % 2 == 0).then(|| packet(2.0, 0));
            let out = step(&mut r, p, &[]);
            assert!(r.ctrl.balancing());
            assert_eq!(r.ctrl.fault, Fault::None);
            assert_eq!(out[0], out[1]);
            if tick == 0 {
                // ~25% of full_2deg (cleared integrators, no instant 100% slam)
                assert!(
                    (out[0] - full_2deg / 4).abs() <= 3,
                    "expected ~25% initial ramp duty, got {} vs full {}",
                    out[0],
                    full_2deg
                );
            } else if tick == 19 {
                assert!((out[0] - full_2deg).abs() <= 2);
            }
            assert!(
                out[0] > prev_duty,
                "expected monotonic 20-tick ramp at tick {tick}"
            );
            prev_duty = out[0];
        }
        assert_eq!(r.ctrl.recovery_report().unwrap()[11], 4);

        // (c) Stationary held tilts (4.5°, 7.0°, 31.46° with 0 wheel counts)
        // must continue driving indefinitely without false-triggering pickup standby.
        for (tilt, ticks) in [(4.5f32, 85usize), (7.0, 85), (31.46, 205)] {
            let mut held = Rig::new();
            held.ctrl = Controller::smooth_boot(true, true);
            held.sample.battery_mv = 11_350;
            for i in 0..ticks {
                let p = (i % 2 == 0).then(|| packet(tilt, 0));
                let out = step(&mut held, p, &[]);
                assert!(
                    out[0] > 700 && out[0] == out[1],
                    "tilt {tilt} stopped at tick {i}"
                );
                assert!(held.ctrl.balancing());
                assert!(!held.ctrl.waiting_for_pickup());
            }
        }
    }

    #[test]
    fn smooth_zero_crossing_hysteresis_blocks_chatter_and_passes_real_leans() {
        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;

        // ±1 permille alternating noise around 0° (0.008° * 165 = ±1.32 -> ±1)
        // produces [0, 0] on every 200 Hz tick.
        for k in 0..80 {
            let angle = if k % 2 == 0 { 0.008 } else { -0.008 };
            let out = step(&mut r, Some(packet(angle, 0)), &[]);
            assert_eq!(out, [0, 0], "±1 permille chatter leaked at tick {k}");
        }

        // ±2 permille opposite-sign noise after nonzero drive clamps to [0, 0]
        // instead of flipping H-bridge direction pins back-and-forth at 200 Hz.
        let pos_two = step(&mut r, Some(packet(0.015, 0)), &[]); // ~+2.47 -> +2
        assert_eq!(pos_two, [2, 2]);
        let neg_two = step(&mut r, Some(packet(-0.015, 0)), &[]); // ~-2.47 -> clamped to 0!
        assert_eq!(neg_two, [0, 0]);
        let mut last_nonzero_sign = 0i16;
        let mut sign_flips = 0usize;
        for k in 0..100 {
            let angle = if k % 2 == 0 { 0.015 } else { -0.015 };
            let out = step(&mut r, Some(packet(angle, 0)), &[]);
            assert_eq!(out[0], out[1]);
            if out[0] != 0 {
                let s = out[0].signum();
                if last_nonzero_sign != 0 && s != last_nonzero_sign {
                    sign_flips += 1;
                }
                last_nonzero_sign = s;
            }
        }
        assert_eq!(
            sign_flips, 0,
            "±2 permille noise must never flip wheel sign at 200 Hz"
        );

        // Genuine leans (>= 0.05° -> >= 8 permille) pass cleanly in both directions,
        // and returning to 0° / 0 gyro reaches exact [0, 0].
        let fwd = step(&mut r, Some(packet(0.05, 0)), &[]);
        assert!(fwd[0] >= 8 && fwd[0] == fwd[1]);
        let rev = step(&mut r, Some(packet(-0.05, 0)), &[]);
        assert!(rev[0] <= -8 && rev[0] == rev[1]);
        assert_eq!(step(&mut r, Some(packet(0.0, 0)), &[]), [0, 0]);
    }

    #[test]
    fn smooth_directional_encoder_latch_survives_healthy_reverse_swings_and_learns_cg_trim() {
        use crate::smooth::SmoothLoop;

        let gains = Gains {
            kp: 191.3,
            kd: 0.220,
            vp: 6.80,
            vi: 0.115,
            zero: 0.0,
        };
        let mut loop_state = SmoothLoop::default();

        // Reproduce real YB-BST01 Flight black-box asymmetry:
        // M1 (right) drops ~85% of forward pulses (+1 vs +10 per 5 ms),
        // but retains ~90% of reverse pulses (-9 vs -10 per 5 ms).
        for cycle in 0..12 {
            for _ in 0..10 {
                let out = loop_state.step(
                    Pose {
                        roll: 0.0,
                        pitch: 0.0,
                        gyro_x: 0,
                    },
                    [1, 10],
                    Motion::default(),
                    gains,
                    11_350,
                );
                assert!(!out.inhibited);
            }
            assert_eq!(
                loop_state.degraded_wheel(),
                Some(0),
                "forward M1 dropout must latch wheel 0 on cycle {cycle}"
            );
            // Reverse half-cycle with healthy M1 (-9 vs -10) MUST NOT unlatch wheel 0!
            for _ in 0..10 {
                let out = loop_state.step(
                    Pose {
                        roll: 0.0,
                        pitch: 0.0,
                        gyro_x: 0,
                    },
                    [-9, -10],
                    Motion::default(),
                    gains,
                    11_350,
                );
                assert!(!out.inhibited);
                assert_eq!(
                    loop_state.degraded_wheel(),
                    Some(0),
                    "reverse swing unlatched degraded_wheel on cycle {cycle}"
                );
            }
        }
        // Only when BOTH forward and reverse pulses are symmetric (>= 88%) does it clear.
        for _ in 0..64 {
            loop_state.step(
                Pose {
                    roll: 0.0,
                    pitch: 0.0,
                    gyro_x: 0,
                },
                [10, 10],
                Motion::default(),
                gains,
                11_350,
            );
            loop_state.step(
                Pose {
                    roll: 0.0,
                    pitch: 0.0,
                    gyro_x: 0,
                },
                [-10, -10],
                Motion::default(),
                gains,
                11_350,
            );
        }
        assert_eq!(loop_state.degraded_wheel(), None);

        // 1) CG Offset + 10% Motor Deadband + 1.0° Gearbox Backlash In-Place Hold:
        //    Simulate a planar inverted pendulum with +2.0° static CG offset,
        //    10% H-bridge/stiction deadband, 1.0° (±0.5° wheel-angle) gearbox
        //    backlash between motor Hall shaft and wheel axle, and 100 Hz DMP
        //    zero-order hold (`fresh_dmp` alternating true/false).
        let wheel_r_m = 0.0325f32;
        let half_lash_m = 0.5f32.to_radians() * wheel_r_m; // 1.0° total backlash
        let step_nonlinear_plant = |u_permille: i16,
                                    cg_deg: f32,
                                    deadband: f32,
                                    lash_half: f32,
                                    motor_x: &mut f32,
                                    motor_v: &mut f32,
                                    wheel_x: &mut f32,
                                    wheel_v: &mut f32,
                                    theta_deg: &mut f32,
                                    omega_dps: &mut f32| {
            let u_raw = f32::from(u_permille) / 1000.0;
            let u_eff = if u_raw.abs() <= deadband {
                0.0
            } else {
                (u_raw - deadband * u_raw.signum()) / (1.0 - deadband)
            };
            // Sub-step at 1 ms so 1.0° backlash contact transitions stay accurate.
            for _ in 0..5 {
                let dt = 0.001f32;
                let acc_motor = (u_eff * 1.25 - *motor_v) * 14.0;
                *motor_v += acc_motor * dt;
                *motor_x += *motor_v * dt;
                let gap = *motor_x - *wheel_x;
                let acc_wheel = if gap > lash_half {
                    *wheel_x = *motor_x - lash_half;
                    let aw = (*motor_v - *wheel_v) / dt;
                    *wheel_v = *motor_v;
                    aw.clamp(-18.0, 18.0)
                } else if gap < -lash_half {
                    *wheel_x = *motor_x + lash_half;
                    let aw = (*motor_v - *wheel_v) / dt;
                    *wheel_v = *motor_v;
                    aw.clamp(-18.0, 18.0)
                } else {
                    let aw = -*wheel_v * 3.0;
                    *wheel_v += aw * dt;
                    *wheel_x += *wheel_v * dt;
                    aw
                };
                let alpha_rad =
                    (9.81 * ((*theta_deg - cg_deg).to_radians()).sin() - acc_wheel) / 0.085;
                *omega_dps += alpha_rad.to_degrees() * dt;
                *theta_deg += *omega_dps * dt;
            }
        };

        let mut hold_ctrl = SmoothLoop::default();
        let mut motor_x = 0.0f32;
        let mut motor_v = 0.0f32;
        let mut wheel_x = 0.0f32;
        let mut wheel_v = 0.0f32;
        let mut theta_deg = 2.4f32;
        let mut omega_dps = 0.0f32;
        let mut prev_counts = 0i32;
        let mut held_pose = Pose::default();
        let total_ticks = 1600usize; // 8.0 s
        let tail_start = 1200usize; // last 2.0 s
        let mut tail_min_x = f32::INFINITY;
        let mut tail_max_x = f32::NEG_INFINITY;
        let mut tail_omega_sq_sum = 0.0f32;

        for tick in 0..total_ticks {
            let fresh_dmp = tick % 2 == 0;
            if fresh_dmp {
                held_pose = Pose {
                    roll: theta_deg,
                    pitch: 0.0,
                    gyro_x: (omega_dps * 16.4) as i16,
                };
            }
            let counts = (motor_x * 6465.0) as i32;
            let delta = (counts - prev_counts).clamp(-80, 80) as i16;
            prev_counts = counts;
            let out = hold_ctrl.step_dmp_with_yaw(
                held_pose,
                0,
                [delta, delta],
                Motion::default(),
                gains,
                11_350,
                fresh_dmp,
            );
            assert!(!out.inhibited, "fell at tick {tick}: theta={theta_deg}");
            step_nonlinear_plant(
                out.duties[0],
                2.0,
                0.10,
                half_lash_m,
                &mut motor_x,
                &mut motor_v,
                &mut wheel_x,
                &mut wheel_v,
                &mut theta_deg,
                &mut omega_dps,
            );
            if tick >= tail_start {
                tail_min_x = tail_min_x.min(wheel_x);
                tail_max_x = tail_max_x.max(wheel_x);
                tail_omega_sq_sum += omega_dps * omega_dps;
            }
        }
        let tail_x_p2p = tail_max_x - tail_min_x;
        let tail_omega_rms = (tail_omega_sq_sum / ((total_ticks - tail_start) as f32)).sqrt();
        assert!(
            tail_x_p2p < 0.015 && tail_omega_rms < 6.0,
            "expected anti-hunting hold under +2.0° CG + 10% deadband + 1.0° backlash: tail_x_p2p={tail_x_p2p:.4} m, tail_omega_rms={tail_omega_rms:.2} dps"
        );

        // 2) Remote Drive -> `hold_here` With +1.5° Static CG Offset:
        //    Verify `release_ticks` finishes in strictly 36 ticks without leaking
        //    `position` forever and stops cleanly at the new spot (`tail_x_p2p < 0.015 m`).
        let mut drive_ctrl = SmoothLoop::default();
        let mut mx = 0.0f32;
        let mut mv = 0.0f32;
        let mut wx = 0.0f32;
        let mut wv = 0.0f32;
        let mut th = 1.5f32;
        let mut om = 0.0f32;
        let mut p_cnt = 0i32;
        let mut dmp_pose = Pose::default();
        let mut drive_start_x = 0.0f32;
        let mut drive_end_x = 0.0f32;
        let mut stop_min_x = f32::INFINITY;
        let mut stop_max_x = f32::NEG_INFINITY;

        for tick in 0..2300usize {
            let fresh_dmp = tick % 2 == 0;
            if fresh_dmp {
                dmp_pose = Pose {
                    roll: th,
                    pitch: 0.0,
                    gyro_x: (om * 16.4) as i16,
                };
            }
            if tick == 900 {
                drive_start_x = wx;
            }
            if tick == 1300 {
                drive_end_x = wx;
                drive_ctrl.hold_here(gains.vp);
                assert_eq!(drive_ctrl.release_ticks(), 36);
            }
            let cmd = if (900..1300).contains(&tick) {
                Motion {
                    speed: 350.0,
                    ..Motion::default()
                }
            } else {
                Motion::default()
            };
            let counts = (mx * 6465.0) as i32;
            let delta = (counts - p_cnt).clamp(-80, 80) as i16;
            p_cnt = counts;
            let out = drive_ctrl.step_dmp_with_yaw(
                dmp_pose,
                0,
                [delta, delta],
                cmd,
                gains,
                11_350,
                fresh_dmp,
            );
            assert!(!out.inhibited, "fell during drive/hold at tick {tick}");
            if tick >= 1335 {
                assert_eq!(
                    drive_ctrl.release_ticks(),
                    0,
                    "release_ticks must complete in 36 steps and stay 0 at tick {tick}"
                );
            }
            step_nonlinear_plant(
                out.duties[0],
                1.5,
                0.05,
                half_lash_m * 0.5,
                &mut mx,
                &mut mv,
                &mut wx,
                &mut wv,
                &mut th,
                &mut om,
            );
            if tick >= 2000 {
                stop_min_x = stop_min_x.min(wx);
                stop_max_x = stop_max_x.max(wx);
            }
        }
        let drive_dist = drive_end_x - drive_start_x;
        let held_dist = wx - drive_start_x;
        let stop_x_p2p = stop_max_x - stop_min_x;
        assert!(
            drive_dist > 0.20 && held_dist > drive_dist * 0.85 && stop_x_p2p < 0.015,
            "expected clean forward drive & bounded hold_here stop in place: drive_dist={drive_dist:.3} m, held_dist={held_dist:.3} m, stop_x_p2p={stop_x_p2p:.4} m"
        );
    }

    #[test]
    fn smooth_recovers_automatically_after_fall_spring_bounce_imu_glitch_and_switch_bounce() {
        // 1. Air free-spin followed by a >50° fall must clear pickup_standby so
        //    lifting back within ±50° immediately resumes smooth balance!
        let mut fall = Rig::new();
        fall.ctrl = Controller::smooth_boot(true, true);
        fall.sample.battery_mv = 11_350;
        for i in 0..24 {
            fall.sample.encoders[0] = fall.sample.encoders[0].wrapping_add(25);
            fall.sample.encoders[1] = fall.sample.encoders[1].wrapping_sub(25);
            let p = (i % 2 == 0).then(|| packet(4.0, 20));
            step(&mut fall, p, &[]);
        }
        assert!(fall.ctrl.waiting_for_pickup());
        // Now the car hits the floor at 60°:
        assert_eq!(step(&mut fall, Some(packet(60.0, 0)), &[]), [0, 0]);
        // User picks the car up to 10° (even outside ±8°!) -> immediately engages
        // at 25% initial soft-ramp torque (1000 * 19 / 76 = 250)!
        let resumed = step(&mut fall, Some(packet(10.0, 0)), &[]);
        assert!(resumed[0] >= 245 && resumed[0] == resumed[1]);
        assert!(fall.ctrl.balancing());

        // 2. Recoverable runtime faults (Fault::Power from 18650 spring bounce on
        //    impact, Fault::Imu, Fault::Timing) must NOT permanently kill autonomous:
        //    holding the car upright for 350 ms (70 ticks) automatically re-arms!
        for mode in 0..3 {
            let mut r = Rig::new();
            r.ctrl = Controller::smooth_boot(true, true);
            r.sample.battery_mv = 11_350;
            assert!(step(&mut r, Some(packet(1.5, 0)), &[])[0] > 0);
            match mode {
                0 => {
                    // 18650 spring disconnect (< 4.8 V) on floor impact (62°)
                    r.sample.battery_mv = 2_500;
                    for _ in 0..8 {
                        assert_eq!(step(&mut r, Some(packet(62.0, 0)), &[]), [0, 0]);
                    }
                    assert_eq!(r.ctrl.fault, Fault::Power);
                }
                1 => {
                    // 45 ms IMU glitch on crash
                    r.sample.imu_ok = false;
                    for _ in 0..9 {
                        assert_eq!(step(&mut r, None, &[]), [0, 0]);
                    }
                    assert_eq!(r.ctrl.fault, Fault::Imu);
                }
                _ => {
                    // 3 consecutive scheduler timing overruns
                    r.sample.timing_ok = false;
                    for _ in 0..3 {
                        assert_eq!(step(&mut r, Some(packet(1.5, 0)), &[]), [0, 0]);
                    }
                    assert_eq!(r.ctrl.fault, Fault::Timing);
                }
            }
            assert_eq!(r.ctrl.state, State::Fault);

            // Restore healthy battery / IMU / timing; while still lying on the floor (62°),
            // motors stay [0, 0] and state stays Fault.
            r.sample.battery_mv = 11_350;
            r.sample.imu_ok = true;
            r.sample.timing_ok = true;
            for i in 0..40 {
                let p = (i % 2 == 0).then(|| packet(62.0, 0));
                assert_eq!(step(&mut r, p, &[]), [0, 0]);
                assert_eq!(r.ctrl.state, State::Fault);
            }

            // User picks the car up upright (2.0°): after 70 ticks (350 ms) it
            // automatically clears Fault and re-arms smooth closed-loop balance!
            let mut rearmed_out = [0i16; 2];
            for i in 0..75 {
                let p = (i % 2 == 0).then(|| packet(2.0, 0));
                rearmed_out = step(&mut r, p, &[]);
                if r.ctrl.state == State::Balancing {
                    break;
                }
            }
            assert_eq!(
                r.ctrl.state,
                State::Balancing,
                "mode {mode} failed to auto-rearm"
            );
            assert_eq!(r.ctrl.fault, Fault::None);
            assert!(rearmed_out[0] > 80 && rearmed_out[0] == rearmed_out[1]);
        }

        // 3. Startup switch bounce / USB-first then battery switch ON also auto-arms
        //    once VM is ready and held upright, whereas explicit Emergency never auto-rearms.
        let mut usb_first = Rig::new();
        usb_first.ctrl = Controller::smooth_boot(true, true);
        usb_first.sample.battery_mv = 3_560; // USB only at tick 0
        for i in 0..20 {
            let p = (i % 2 == 0).then(|| packet(1.5, 0));
            assert_eq!(step(&mut usb_first, p, &[]), [0, 0]);
        }
        assert!(!usb_first.ctrl.balancing());
        // Flip battery switch ON to 11.8 V while holding upright:
        usb_first.sample.battery_mv = 11_800;
        let mut started = [0i16; 2];
        for i in 0..95 {
            let p = (i % 2 == 0).then(|| packet(1.5, 0));
            started = step(&mut usb_first, p, &[]);
        }
        assert!(usb_first.ctrl.balancing() && started[0] > 200);

        // Explicit Emergency stop permanently disables auto_rearm.
        let stop = usb_first.frame(4, 0, [0; 5]);
        assert_eq!(step(&mut usb_first, Some(packet(1.5, 0)), &stop), [0, 0]);
        assert_eq!(usb_first.ctrl.fault, Fault::Emergency);
        for i in 0..100 {
            let p = (i % 2 == 0).then(|| packet(1.5, 0));
            assert_eq!(step(&mut usb_first, p, &[]), [0, 0]);
        }
        assert_eq!(usb_first.ctrl.state, State::Fault);
    }

    #[test]
    fn smooth_bluetooth_yahboom_ascii_and_mac_binary_drive_turn_and_stop_in_place() {
        use crate::smooth::SmoothLoop;

        let mut r = Rig::new();
        r.ctrl = Controller::smooth_boot(true, true);
        r.sample.battery_mv = 11_350;

        // Boot upright at 0° -> [0, 0]
        assert_eq!(step(&mut r, Some(packet(0.0, 0)), &[]), [0, 0]);
        assert!(r.ctrl.balancing());

        // Close a true planar inverted-pendulum loop to verify that "$1#"/Forward
        // leans forward (+theta) and drives physically FORWARD (+x > +25 cm),
        // "$0#"/Stop holds at the new position without snapping back, and
        // "$2#"/Backward leans backward (-theta) and drives physically BACKWARD!
        let mut x_m = 0.0f32;
        let mut v_mps = 0.0f32;
        let mut theta_deg = 0.0f32;
        let mut omega_dps = 0.0f32;
        let mut prev_counts = 0i32;

        let mut drive_pendulum = |r: &mut Rig, ticks: usize, rx_first: &[u8]| -> (f32, f32) {
            for i in 0..ticks {
                let counts = (x_m * 6465.0) as i32;
                let delta = (counts - prev_counts).clamp(-80, 80) as i16;
                prev_counts = counts;
                r.sample.encoders[0] = r.sample.encoders[0].wrapping_add(delta as u16);
                r.sample.encoders[1] = r.sample.encoders[1].wrapping_sub(delta as u16);
                let p = (i % 2 == 0).then(|| packet(theta_deg, (omega_dps * 16.4) as i16));
                let rx = if i == 0 { rx_first } else { &[] };
                let out = step(r, p, rx);
                assert!(r.ctrl.balancing());
                assert!(theta_deg.abs() < 12.0, "pendulum fell: {theta_deg}");
                let u = f32::from(out[0] + out[1]) / 2000.0;
                let dt = 0.005f32;
                let acc = u * 3.2 - v_mps * 2.4;
                v_mps += acc * dt;
                x_m += v_mps * dt;
                let alpha_rad = (9.81 * (theta_deg.to_radians()).sin() - acc) / 0.085;
                omega_dps += alpha_rad.to_degrees() * dt;
                theta_deg += omega_dps * dt;
            }
            (x_m, v_mps)
        };

        // 1. Forward ("$1,0,...#") for 2.0 s (400 ticks) -> moves forward > +25 cm!
        let (fx, fv) = drive_pendulum(&mut r, 400, b"$1,0,0,0,0,0,0,0,0,0#");
        assert_eq!(r.ctrl.loops.target, [500, 0]);
        assert_eq!(r.ctrl.link.rejected, 0);
        assert!(
            fx > 0.25 && fv > 0.15,
            "expected forward travel > 25 cm, got x={fx:.3} m, v={fv:.3} m/s"
        );

        // 2. Stop ("$0,0,...#") for 1.8 s (360 ticks) -> brakes smoothly & holds spot!
        let (sx, sv) = drive_pendulum(&mut r, 360, b"$0,0,0,0,0,0,0,0,0,0#");
        assert_eq!(r.ctrl.loops.target, [0, 0]);
        assert!(
            sv.abs() < 0.04 && sx > fx * 0.85,
            "expected stop in place near {fx:.3} m, got x={sx:.3} m, v={sv:.3} m/s"
        );

        // 3. Backward ("$2,0,...#") for 2.0 s (400 ticks) -> drives backward < sx - 25 cm!
        let (bx, bv) = drive_pendulum(&mut r, 400, b"$2,0,0,0,0,0,0,0,0,0#");
        assert_eq!(r.ctrl.loops.target, [-500, 0]);
        assert!(
            bx < sx - 0.25 && bv < -0.15,
            "expected backward travel from {sx:.3} m, got x={bx:.3} m, v={bv:.3} m/s"
        );
        let (_, end_v) = drive_pendulum(&mut r, 360, b"$0#");
        assert!(end_v.abs() < 0.04);

        // 4. Straight-line DMP gyro_z yaw heading lock: leftward veer (gyro_z > 0)
        // boosts left wheel (duties[1]) over right wheel (duties[0]) to steer back straight!
        let gains = Gains {
            kp: 191.3,
            kd: 0.185,
            vp: 5.80,
            vi: 0.095,
            zero: 0.0,
        };
        let mut yaw_loop = SmoothLoop::default();
        let mut straight_out = [0i16; 2];
        for _ in 0..20 {
            straight_out = yaw_loop
                .step_with_yaw(
                    Pose::default(),
                    328, // +20 °/s CCW leftward veer
                    [6, 6],
                    Motion {
                        speed: 400.0,
                        ..Motion::default()
                    },
                    gains,
                    11_350,
                )
                .duties;
        }
        assert!(
            straight_out[1] > straight_out[0] + 25,
            "expected left wheel M2 ({}) > right wheel M1 ({}) to correct left veer",
            straight_out[1],
            straight_out[0]
        );

        // 5. Official Yahboom app Left "$3,...#" and Right "$4,...#" differential turning!
        let mut turn_rig = Rig::new();
        turn_rig.ctrl = Controller::smooth_boot(true, true);
        turn_rig.sample.battery_mv = 11_350;
        step(&mut turn_rig, Some(packet(0.0, 0)), &[]);

        step(&mut turn_rig, Some(packet(0.0, 0)), b"$3,0,0,0,0,0,0,0,0,0#");
        assert_eq!(turn_rig.ctrl.loops.target, [0, -750]);
        let mut left_turn = [0; 2];
        for i in 0..8 {
            let p = (i % 2 == 0).then(|| packet(0.0, 0));
            left_turn = step(&mut turn_rig, p, &[]);
        }
        assert!(left_turn[0] > 150 && left_turn[1] < -150);

        step(&mut turn_rig, Some(packet(0.0, 0)), b"$4,0,0,0,0,0,0,0,0,0#");
        assert_eq!(turn_rig.ctrl.loops.target, [0, 750]);
        let mut right_turn = [0; 2];
        for i in 0..18 {
            let p = (i % 2 == 0).then(|| packet(0.0, 0));
            right_turn = step(&mut turn_rig, p, &[]);
        }
        assert!(right_turn[0] < -150 && right_turn[1] > 150);

        // 4-second deadman timeout stops motion automatically if phone disconnects mid-turn!
        for i in 0..805 {
            let p = (i % 2 == 0).then(|| packet(0.0, 0));
            step(&mut turn_rig, p, &[]);
        }
        assert_eq!(turn_rig.ctrl.loops.target, [0, 0]);
        assert!(turn_rig.ctrl.balancing());
    }
}

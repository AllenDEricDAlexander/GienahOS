//! Fixed-size streams at 9600 8N1. See firmware/balance/PROTOCOL.md.
use super::TELEMETRY_LEN;
use crate::jog::Profile;

const MAGIC: [u8; 3] = [0xa5, 0x5a, 1];
const COMMAND_LEN: usize = 20;

pub(crate) fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0xffffu16;
    for &byte in bytes {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    crc
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Config {
    pub flags: u8,
    pub angle_ki: u8,
    pub gains: [i16; 5],
}

impl Default for Config {
    fn default() -> Self {
        Self {
            // Legacy recovery controller only: M1 left, both motor signs inverted,
            // M2 encoder inverted. Angle and IMU axis remain unchanged.
            flags: 0x4b,
            // 0327 startup settings. Kp x10, gyro Kd x1000, speed Kp
            // x100, position Ki x1000, trim in centidegrees.
            angle_ki: 0,
            gains: [1913, 210, 700, 100, 0],
        }
    }
}

impl Config {
    pub fn valid(self) -> bool {
        let [p, d, v, i, trim] = self.gains;
        self.flags < 128
            && self.angle_ki <= 12
            && self.angle_ki % 2 == 0
            && (50..=2000).contains(&p)
            && (0..=1200).contains(&d)
            && (0..=2500).contains(&v)
            && (0..=1000).contains(&i)
            && (-500..=500).contains(&trim)
    }

    pub fn sign(self, bit: usize) -> i32 {
        if self.flags & (1 << bit) == 0 {
            1
        } else {
            -1
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Action {
    Drive([i16; 2]),
    Arm,
    Lock,
    Emergency,
    Recalibrate,
    Recover(u8),
    Configure {
        config: Config,
        include_ki: bool,
    },
    Pulse {
        index: usize,
        sign: i16,
        profile: Profile,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Command {
    pub seq: u8,
    pub token: u16,
    pub action: Action,
    pub direct_config: bool,
}

impl Command {
    fn parse(b: &[u8; COMMAND_LEN]) -> Option<Self> {
        let flags = b[5];
        let token = u16::from_le_bytes([b[6], b[7]]);
        let words: [i16; 5] =
            core::array::from_fn(|i| i16::from_le_bytes([b[8 + i * 2], b[9 + i * 2]]));
        let [a, z, ..] = words;
        let empty = [0; 5];
        // Never interpret a legacy angular offset gain as a PWM gain.
        let include_ki = matches!(b[3], 10 | 12);
        let mut cfg = Config {
            flags,
            gains: words,
            angle_ki: 0,
        };
        if b[3] == 12 {
            cfg.gains[0] = a & 0xfff;
            cfg.angle_ki = b[9] >> 4;
        } else if include_ki {
            cfg.gains[0] = i16::from(b[8]);
            cfg.angle_ki = b[9];
        }
        if matches!(b[3], 6 | 10) {
            let [p, d, v, i, trim] = cfg.gains.map(i32::from);
            if !(5..=200).contains(&p)
                || !(0..=2000).contains(&d)
                || !(0..=25).contains(&v)
                || !(0..=300).contains(&i)
            {
                return None;
            }
            // Legacy targets used an angle bias per *average* count.
            // Translate their steady-state scale to summed counts/40 ms.
            cfg.gains = [
                p * 10,
                (d * 100 + 82) / 164,
                (p * v + 1) / 2,
                (p * i + 25) / 50,
                trim,
            ]
            .map(|v| v as i16);
        }
        let action = match (b[3], flags) {
            (1, 0)
                if words[2..] == [0; 3] && a.unsigned_abs() <= 1000 && z.unsigned_abs() <= 1000 =>
            {
                Action::Drive([a, z])
            }
            (2, 0xa5) if words == empty => Action::Arm,
            (3, 0) if words == empty => Action::Lock,
            (4, 0) if words == empty => Action::Emergency,
            (5, 0) if words == empty => Action::Recalibrate,
            (11, 0x96) if (1..=3).contains(&a) && words[1..] == [0; 4] => Action::Recover(a as u8),
            (6 | 10 | 12, _) if cfg.valid() => Action::Configure {
                config: cfg,
                include_ki,
            },
            (7, 0xa5) | (8, 0x5a) | (9, 0xc3)
                if words[2..] == [0; 3] && matches!(a, 1 | 2) && z.unsigned_abs() == 1 =>
            {
                Action::Pulse {
                    index: (a - 1) as usize,
                    sign: z,
                    profile: match b[3] {
                        7 => Profile::Standard,
                        8 => Profile::StartTest,
                        9 => Profile::Observation,
                        _ => return None,
                    },
                }
            }
            _ => return None,
        };
        Some(Self {
            seq: b[4],
            direct_config: b[3] == 12,
            token,
            action,
        })
    }
}

#[derive(Default)]
pub(crate) struct Decoder {
    data: [u8; COMMAND_LEN],
    len: usize,
}

impl Decoder {
    // Retain any prefix of a later frame even after an insertion/deletion
    // inside a packet. Every iteration consumes at least one byte.
    fn sync(&mut self) {
        while self.len != 0 {
            let n = self.len.min(MAGIC.len());
            if self.data[..n] == MAGIC[..n] {
                break;
            }
            self.data.copy_within(1..self.len, 0);
            self.len -= 1;
        }
    }

    pub fn push(&mut self, byte: u8) -> Result<Option<Command>, ()> {
        self.data[self.len] = byte;
        self.len += 1;
        self.sync();
        if self.len < COMMAND_LEN {
            return Ok(None);
        }
        if crc16(&self.data[..18]) != u16::from_le_bytes([self.data[18], self.data[19]]) {
            self.data.copy_within(1..self.len, 0);
            self.len -= 1;
            self.sync();
            return Err(());
        }
        self.len = 0;
        Command::parse(&self.data).map(Some).ok_or(())
    }
}

/// The token is a rolling freshness check, not authentication. A disconnected
/// client cannot replay buffered motion just by incrementing its sequence.
#[derive(Default)]
pub(crate) struct Session {
    pub seq: u8,
    pub rejected: u16,
    pub decoder: Decoder,
    token: u16,
    sent: u8,
    last_seq: u8,
    last_cmd: Option<u32>,
    pub heartbeat: Option<u32>,
    neutral_since: Option<u32>,
}

impl Session {
    pub fn online(&self, now: u32) -> bool {
        self.heartbeat.is_some_and(|t| now.wrapping_sub(t) < 300)
    }

    pub fn neutral(&self, now: u32) -> bool {
        self.heartbeat.is_some_and(|t| now.wrapping_sub(t) <= 125)
            && self
                .neutral_since
                .is_some_and(|t| now.wrapping_sub(t) >= 150)
    }

    pub fn expire(&mut self) {
        self.heartbeat = None;
        self.neutral_since = None;
    }

    pub fn consume(&mut self, command: Command, now: u32) -> bool {
        if self.token.wrapping_sub(command.token) >= u16::from(self.sent) {
            return false;
        }
        let delta = command.seq.wrapping_sub(self.last_seq);
        if self.last_cmd.map_or(true, |t| now.wrapping_sub(t) >= 300) {
            // Only a zero target may resynchronise a restarted client.
            if command.action != Action::Drive([0, 0]) {
                return false;
            }
        } else if !(1..=127).contains(&delta) {
            return false;
        }
        // A denied arm or jog cannot be retried by replaying it later.
        self.last_seq = command.seq;
        self.last_cmd = Some(now);
        if matches!(command.action, Action::Drive(t) if t != [0, 0]) {
            self.neutral_since = None;
        }
        true
    }

    pub fn accepted(&mut self, command: Command, now: u32) {
        self.seq = command.seq;
        if let Action::Drive(target) = command.action {
            if target == [0, 0] {
                if self.heartbeat.map_or(true, |t| now.wrapping_sub(t) > 125) {
                    self.neutral_since = None;
                }
                self.neutral_since.get_or_insert(now);
            } else {
                self.neutral_since = None;
            }
            self.heartbeat = Some(now);
        }
    }

    pub fn header(&mut self, flags: u8) -> [u8; TELEMETRY_LEN] {
        self.token = self.token.wrapping_add(1);
        self.sent = (self.sent + 1).min(3);
        let mut data = [0; TELEMETRY_LEN];
        // Only telemetry sets bit 7. It identifies 0327 gain units,
        // independent of the seven physical direction/mounting bits.
        data[..6].copy_from_slice(&[0xa5, 0x5a, 1, 0x80, self.seq, flags | 0x80]);
        data[6..8].copy_from_slice(&self.token.to_le_bytes());
        data[36..38].copy_from_slice(&self.rejected.to_le_bytes());
        data
    }
}

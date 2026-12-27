//! Frame transport for real boards, QEMU and deterministic loopback tests.
//! Adapters provide byte I/O only, with no allocation or shell dependency.
use crate::panel_wire::{Decoder, Error, Frame, MAX_WIRE};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UartStats {
    pub rx_overflow: u32,
    pub rx_high_water: u32,
    pub rx_errors: u32,
}

/// All operations are nonblocking. A rejected write consumes zero bytes.
/// On loss the adapter must resynchronize at the next zero delimiter.
pub trait PanelIo {
    fn read(&mut self, dst: &mut [u8]) -> usize;
    fn try_write(&mut self, frame: &[u8]) -> bool;
    fn stats(&self) -> UartStats;
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    pub tx_busy: u32,
    pub uart: UartStats,
}

pub(super) struct Port {
    pub traffic: Traffic,
    decoder: Decoder,
}

impl Port {
    pub fn new() -> Self {
        Self {
            traffic: Traffic::default(),
            decoder: Decoder::new(),
        }
    }

    fn resync(&mut self, stats: UartStats) -> bool {
        let before = self.traffic.uart;
        self.traffic.uart = stats;
        let errors = stats.rx_errors.wrapping_sub(before.rx_errors);
        self.traffic.format_errors = self.traffic.format_errors.wrapping_add(errors);
        if errors != 0 || before.rx_overflow != stats.rx_overflow {
            self.decoder = Decoder::new();
            return true;
        }
        false
    }

    pub fn read(&mut self, io: &mut impl PanelIo, dst: &mut [u8]) -> usize {
        self.resync(io.stats());
        let n = io.read(dst).min(dst.len());
        self.traffic.rx_bytes = self.traffic.rx_bytes.wrapping_add(n as u32);
        // An interrupt can report loss during the copy. Discard that chunk;
        // never stitch the beginning of a request to an unrelated suffix.
        if self.resync(io.stats()) {
            0
        } else {
            n
        }
    }

    pub fn push(&mut self, byte: u8) -> Option<Frame> {
        let decoded = self.decoder.push(byte)?;
        let counter = match &decoded {
            Ok(_) => &mut self.traffic.rx_frames,
            Err(Error::Crc) => &mut self.traffic.crc_errors,
            Err(_) => &mut self.traffic.format_errors,
        };
        *counter = counter.wrapping_add(1);
        decoded.ok()
    }

    pub fn write(&mut self, io: &mut impl PanelIo, frame: &Frame) -> bool {
        let mut packet = [0; MAX_WIRE + 1];
        // A peer resetting mid-frame can leave the opposite receiver in
        // discard mode until the next delimiter. Fence a new handshake so
        // even the first HELLO/ACK survives that boundary. Other frames
        // keep their original wire size, including maximum-length reports.
        let prefix = usize::from(matches!(frame.kind, super::HELLO | super::HELLO_ACK));
        let n = prefix
            + frame
                .encode(&mut packet[prefix..])
                .expect("frame bounded at construction");
        if !io.try_write(&packet[..n]) {
            // Backpressure is handled by the existing heartbeat / command
            // retry policy. Do not send expired controls after a reconnect.
            self.traffic.tx_busy = self.traffic.tx_busy.wrapping_add(1);
            return false;
        }
        self.traffic.tx_frames = self.traffic.tx_frames.wrapping_add(1);
        self.traffic.tx_bytes = self.traffic.tx_bytes.wrapping_add(n as u32);
        true
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GatewayStatus {
    pub wifi: bool,
    pub mqtt: bool,
    /// Signed dBm. The emulated Ethernet adapter uses i8::MIN (no radio).
    pub rssi: i8,
    pub rtt_ms: Option<u32>,
    pub retries: u32,
    pub timeouts: u32,
}

impl GatewayStatus {
    pub(super) fn encode(self) -> [u8; 14] {
        let mut b = [0; 14];
        b[0] = self.wifi as u8 | ((self.mqtt as u8) << 1);
        b[1] = self.rssi as u8;
        b[2..6].copy_from_slice(&self.rtt_ms.unwrap_or(u32::MAX).to_le_bytes());
        b[6..10].copy_from_slice(&self.retries.to_le_bytes());
        b[10..14].copy_from_slice(&self.timeouts.to_le_bytes());
        b
    }

    pub(super) fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != 14 || !matches!(b[0], 0 | 1 | 3) {
            return None;
        }
        let rtt = word(&b[2..]);
        Some(Self {
            wifi: b[0] & 1 != 0,
            mqtt: b[0] & 2 != 0,
            rssi: b[1] as i8,
            rtt_ms: (rtt != u32::MAX).then_some(rtt),
            retries: word(&b[6..]),
            timeouts: word(&b[10..]),
        })
    }
}

pub(super) fn word(data: &[u8]) -> u32 {
    u32::from_le_bytes([data[0], data[1], data[2], data[3]])
}

/// Panel-side counters are deliberately distinct from the gateway's view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelCounters {
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    pub rx_overflow: u32,
    pub duplicates: u32,
    pub applied: u32,
    pub stale: u32,
}

impl PanelCounters {
    pub(super) const SIZE: usize = 32;
    pub(super) fn encode(self, out: &mut [u8]) {
        for (chunk, count) in out.chunks_exact_mut(4).zip([
            self.rx_frames,
            self.tx_frames,
            self.crc_errors,
            self.format_errors,
            self.rx_overflow,
            self.duplicates,
            self.applied,
            self.stale,
        ]) {
            chunk.copy_from_slice(&count.to_le_bytes());
        }
    }
    pub(super) fn decode(input: &[u8]) -> Option<Self> {
        if input.len() < Self::SIZE {
            return None;
        }
        Some(Self {
            rx_frames: word(input),
            tx_frames: word(&input[4..]),
            crc_errors: word(&input[8..]),
            format_errors: word(&input[12..]),
            rx_overflow: word(&input[16..]),
            duplicates: word(&input[20..]),
            applied: word(&input[24..]),
            stale: word(&input[28..]),
        })
    }
}

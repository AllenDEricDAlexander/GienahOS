//! Transport-independent, single-peer serial session. All time values are
//! wrapping milliseconds. The caller sends returned frames and owns the UART.
use crate::panel_wire::Frame;

#[path = "gateway.rs"]
mod gateway;
#[path = "history.rs"]
mod history;
#[path = "panel.rs"]
mod panel;
#[path = "transport.rs"]
mod transport;
#[path = "vision.rs"]
pub mod vision;
pub use gateway::{GatewayEndpoint, GatewayEvent, GatewaySnapshot};
pub use history::{HistoryStats, SampleHistory, HISTORY_CAPACITY};
pub use panel::{PanelEndpoint, PanelEvent, PanelStatus};
pub use transport::{GatewayStatus, PanelCounters, PanelIo, Traffic, UartStats};
pub use vision::{
    rgb332_to_rgb565, write_base64_strip, GatewayVision, PanelVisionSource, ReadyVisionStrip,
    VisionAck, VisionCmdKind, VisionCommand, VisionMeta, VisionMode, VisionRow, VisionStatus,
    VISION, VISION_ACK, VISION_CMD, VISION_FRAME_BYTES, VISION_HEIGHT, VISION_META, VISION_ROW,
    VISION_ROW_PACE_MS, VISION_STALE_MS, VISION_STRIPS, VISION_STRIP_BYTES, VISION_STRIP_ROWS,
    VISION_WIDTH,
};

pub const HELLO: u8 = 1;
pub const HELLO_ACK: u8 = 2;
pub const SAMPLE: u8 = 3;
pub const PING: u8 = 4;
pub const SET_BRIGHTNESS: u8 = 0x10;
pub const RESULT: u8 = 0x11;
pub const GATEWAY_STATUS: u8 = 0x20;
pub const LINK_STATS: u8 = 0x21;
pub const HISTORY_READ: u8 = 0x22;
pub const HISTORY_REPLY: u8 = 0x23;
const DIAGNOSTICS: u8 = 1;
const HISTORY: u8 = 2;
pub const PERIOD_MS: u32 = 500;
pub const OFFLINE_MS: u32 = 2_000;
pub const RETRY_MS: u32 = 350;
pub const MAX_RETRIES: u8 = 2;
const RESPONSE_WINDOW_MS: u32 = RETRY_MS * (MAX_RETRIES as u32 + 1);
const UNKNOWN: u8 = 255;

/// A single snapshot. Temperatures are chip readings in hundredths of a
/// degree Celsius. Missing measurements are distinct from zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Sample {
    pub brightness: u8,
    pub light: Option<u8>,
    pub watchdog_ok: bool,
    pub tasks: u8,
    pub tick_ms: u32,
    pub heap_used: u32,
    pub heap_total: u32,
    pub mcu_temp: Option<i32>,
    pub motion_temp: Option<i32>,
    pub accel_mg: Option<[i32; 3]>,
    pub gyro_mdps: Option<[i32; 3]>,
    pub mode: u8,
    pub lights: u8,
    pub buzzer: bool,
    pub knob: bool,
}

impl Sample {
    pub const SIZE: usize = 52;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut data = [0u8; Self::SIZE];
        data[..4].copy_from_slice(&[
            self.brightness,
            self.light.unwrap_or(UNKNOWN),
            self.watchdog_ok as u8,
            self.tasks,
        ]);
        data[4..8].copy_from_slice(&self.tick_ms.to_le_bytes());
        data[8..12].copy_from_slice(&self.heap_used.to_le_bytes());
        data[12..16].copy_from_slice(&self.heap_total.to_le_bytes());
        data[16..20].copy_from_slice(&self.mcu_temp.unwrap_or(i32::MIN).to_le_bytes());
        data[20..24].copy_from_slice(&self.motion_temp.unwrap_or(i32::MIN).to_le_bytes());
        for (chunk, value) in data[24..48].chunks_exact_mut(4).zip(
            self.accel_mg
                .unwrap_or([i32::MIN; 3])
                .into_iter()
                .chain(self.gyro_mdps.unwrap_or([i32::MIN; 3])),
        ) {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        data[48..].copy_from_slice(&[self.mode, self.lights, self.buzzer as u8, self.knob as u8]);
        data
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != Self::SIZE
            || b[0] > 100
            || (b[1] > 100 && b[1] != UNKNOWN)
            || b[2] > 1
            || b[48] > 4
            || b[50] > 1
            || b[51] > 1
        {
            return None;
        }
        let word = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let number = |i| {
            let n = word(i) as i32;
            (n != i32::MIN).then_some(n)
        };
        let axes = |i| Some([number(i)?, number(i + 4)?, number(i + 8)?]);
        Some(Self {
            brightness: b[0],
            light: (b[1] != UNKNOWN).then_some(b[1]),
            watchdog_ok: b[2] != 0,
            tasks: b[3],
            tick_ms: word(4),
            heap_used: word(8),
            heap_total: word(12),
            mcu_temp: number(16),
            motion_temp: number(20),
            accel_mg: axes(24),
            gyro_mdps: axes(36),
            mode: b[48],
            lights: b[49],
            buzzer: b[50] != 0,
            knob: b[51] != 0,
        })
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    pub duplicates: u32,
    pub applied: u32,
    pub retries: u32,
    pub stale: u32,
    pub samples: u32,
    pub invalid: u32,
    pub timeouts: u32,
    pub disconnects: u32,
    pub last_rtt_ms: Option<u32>,
    pub ping_rtt_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Applied = 0,
    Invalid = 1,
    Busy = 2,
    Offline = 3,
    Timeout = 4,
    Conflict = 5,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Tx(Frame),
    Completed {
        seq: u16,
        status: Status,
        value: Option<u8>,
    },
    None,
}

#[derive(Clone, Copy)]
struct Request {
    seq: u16,
    value: u8,
    started: u32,
    sent: u32,
    retry_window_ms: u32,
    retries: u8,
}

struct Response {
    seq: u16,
    value: u8,
    reply: [u8; 2],
}

#[derive(Clone, Copy)]
pub enum Role {
    Gateway,
    Panel {
        sample: fn() -> Sample,
        set: fn(u8) -> Option<u8>,
    },
}

// A fresh panel-issued epoch distinguishes two links even if neither CPU
// rebooted. This is for duplicate suppression, not authentication.
#[derive(Clone, Copy)]
struct Probe {
    peer: u32,
    epoch: u32,
    seq: u16,
    at: u32,
    capabilities: u8,
}

pub struct Session {
    pub counters: Counters,
    role: Role,
    boot: u32,
    peer: u32,
    epoch: u32,
    next_epoch: u32,
    offered: u8,
    capabilities: u8,
    // Panel: outstanding offer. Gateway: current HELLO or PING awaiting reply.
    probe: Option<Probe>,
    last_rx: Option<u32>,
    last_tx: Option<u32>,
    periodic_seq: u16,
    last_periodic: Option<u16>,
    request: Option<Request>,
    last_command: Option<u16>,
    response: Option<Response>,
    sample: Option<Sample>,
}

impl Session {
    pub fn new(role: Role, boot: u32) -> Self {
        assert_ne!(boot, 0);
        Self {
            counters: Counters::default(),
            role,
            boot,
            peer: 0,
            epoch: 0,
            next_epoch: 0,
            offered: 0,
            capabilities: 0,
            probe: None,
            last_rx: None,
            last_tx: None,
            periodic_seq: 0,
            last_periodic: None,
            request: None,
            last_command: None,
            response: None,
            sample: None,
        }
    }

    pub fn peer(&self) -> u32 {
        self.peer
    }
    fn paired(role: Role, boot: u32) -> Self {
        let mut session = Self::new(role, boot);
        session.offered = DIAGNOSTICS;
        session
    }

    fn diagnostics(&self, now: u32) -> bool {
        self.online(now) && self.capabilities & DIAGNOSTICS != 0
    }
    // Diagnostic traffic is never a heartbeat. It cannot rebind a session or
    // keep just one side online if a signal wire has been disconnected.
    fn extra<'a>(&mut self, now: u32, f: &'a Frame) -> Option<&'a [u8]> {
        let body = f.payload();
        if !self.diagnostics(now)
            || f.seq == 0
            || f.boot_id != self.peer
            || f.peer_boot != self.boot
            || body.len() < 4
            || !body.ends_with(&self.epoch.to_le_bytes())
        {
            self.stale();
            return None;
        }
        Some(&body[..body.len() - 4])
    }
    pub fn online(&self, now: u32) -> bool {
        self.last_rx
            .is_some_and(|last| now.wrapping_sub(last) < OFFLINE_MS)
    }
    pub fn latest(&self, now: u32) -> Option<Sample> {
        self.sample.filter(|_| self.online(now))
    }
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    fn tagged(&self, kind: u8, seq: u16, peer: u32, epoch: u32, data: &[u8]) -> Event {
        let mut payload = [0; crate::panel_wire::MAX_PAYLOAD];
        let n = data.len();
        payload[..n].copy_from_slice(data);
        payload[n..n + 4].copy_from_slice(&epoch.to_le_bytes());
        Event::Tx(
            Frame::new(kind, self.boot, peer, seq, &payload[..n + 4])
                .expect("bounded link payload"),
        )
    }
    fn send(&self, kind: u8, seq: u16, data: &[u8]) -> Event {
        self.tagged(kind, seq, self.peer, self.epoch, data)
    }
    fn bind(&mut self, probe: Probe, now: u32) {
        if self.peer != probe.peer || self.epoch != probe.epoch {
            self.response = None;
            self.last_command = None;
            self.sample = None;
            self.last_periodic = None;
            self.peer = probe.peer;
            self.epoch = probe.epoch;
            self.capabilities = probe.capabilities;
            self.counters.ping_rtt_ms = None;
        }
        self.last_rx = Some(now);
        self.probe = None;
    }
    /// One request in flight. The gateway assigns increasing IDs. An uncertain
    /// result must not be silently replayed into a new peer session.
    pub fn set_brightness(&mut self, now: u32, seq: u16, value: u8) -> Event {
        self.set_with_budget(now, seq, value, RESPONSE_WINDOW_MS)
    }

    /// The upstream TTL bounds all transmissions, including a retry after
    /// FIFO backpressure. An already-sent SET may still return a valid ACK
    /// during the usual response window, without another transmission.
    fn set_with_budget(&mut self, now: u32, seq: u16, value: u8, remaining_ms: u32) -> Event {
        let deny = |status| Event::Completed {
            seq,
            status,
            value: None,
        };
        if !matches!(self.role, Role::Gateway) || !self.online(now) {
            return deny(Status::Offline);
        }
        if self.request.is_some() {
            return deny(Status::Busy);
        }
        if remaining_ms == 0 {
            return deny(Status::Timeout);
        }
        if seq == 0 || self.last_command.is_some_and(|last| seq <= last) {
            return deny(Status::Conflict);
        }
        self.last_command = Some(seq);
        self.request = Some(Request {
            seq,
            value,
            started: now,
            sent: now,
            retry_window_ms: remaining_ms.min(RESPONSE_WINDOW_MS),
            retries: 0,
        });
        self.send(SET_BRIGHTNESS, seq, &[value])
    }

    fn expire(&mut self, now: u32) -> Event {
        if self.last_rx.is_some() && !self.online(now) {
            self.last_rx = None;
            self.probe = None;
            self.last_tx = None;
            self.sample = None;
            self.counters.disconnects += 1;
        }
        if let Some(req) = self.request {
            if !self.online(now) || now.wrapping_sub(req.started) >= RESPONSE_WINDOW_MS {
                self.request = None;
                self.counters.timeouts += 1;
                return Event::Completed {
                    seq: req.seq,
                    status: Status::Timeout,
                    value: None,
                };
            }
        }
        Event::None
    }

    /// Drive timers at the owner's bounded poll cadence.
    pub fn poll(&mut self, now: u32) -> Event {
        let expired = self.expire(now);
        if expired != Event::None {
            return expired;
        }
        self.transmit(now)
    }

    fn transmit(&mut self, now: u32) -> Event {
        if let Some(mut req) = self.request {
            if now.wrapping_sub(req.sent) >= RETRY_MS
                && req.retries < MAX_RETRIES
                && now.wrapping_sub(req.started) < req.retry_window_ms
            {
                req.sent = now;
                req.retries += 1;
                self.request = Some(req);
                self.counters.retries += 1;
                return self.send(SET_BRIGHTNESS, req.seq, &[req.value]);
            }
        }
        if !matches!(self.role, Role::Gateway) {
            return Event::None;
        }
        // Re-negotiate before reusing either sequence space. Never abandon
        // an in-flight control just to renew the heartbeat counter.
        if self.periodic_seq == u16::MAX || self.last_command == Some(u16::MAX) {
            if self.request.is_some() {
                return Event::None;
            }
            self.periodic_seq = 0;
            self.last_command = None;
            self.last_rx = None;
            self.last_tx = None;
            self.sample = None;
        }
        if self
            .last_tx
            .is_some_and(|t| now.wrapping_sub(t) < PERIOD_MS)
        {
            return Event::None;
        }
        self.last_tx = Some(now);
        self.periodic_seq += 1;
        let seq = self.periodic_seq;
        if self.online(now) {
            self.probe = Some(Probe {
                peer: self.peer,
                epoch: self.epoch,
                seq,
                at: now,
                capabilities: self.capabilities,
            });
            self.send(PING, seq, &[])
        } else {
            self.probe = Some(Probe {
                peer: 0,
                epoch: 0,
                seq,
                at: now,
                capabilities: self.offered,
            });
            // A power loss can erase a panel's backup domain. The gateway
            // supplies a floor so even an identical panel boot ID can rejoin
            // without reusing any previous session on this gateway.
            let mut offer = [self.offered; 5];
            offer[1..].copy_from_slice(&self.epoch.saturating_add(1).to_le_bytes());
            let body: &[u8] = if self.offered != 0 { &offer } else { &[] };
            Event::Tx(Frame::new(HELLO, self.boot, 0, seq, body).expect("bounded HELLO"))
        }
    }

    fn stale(&mut self) -> Event {
        self.counters.stale += 1;
        Event::None
    }

    /// A one-way wire must not report a healthy link. HELLO alone cannot
    /// extend liveness or retire an active peer. The gateway must echo the
    /// offered epoch and receive a matching sample before accepting controls.
    pub fn receive(&mut self, now: u32, f: &Frame) -> Event {
        if f.boot_id == 0 || f.seq == 0 {
            return self.stale();
        }
        if f.kind == HELLO && matches!(self.role, Role::Panel { .. }) && f.peer_boot == 0 {
            let (capabilities, floor) = match f.payload() {
                [] => (0, 1),
                [mask, a, b, c, d] if self.offered != 0 => {
                    (*mask & self.offered, u32::from_le_bytes([*a, *b, *c, *d]))
                }
                _ => return self.stale(),
            };
            if self.online(now) && f.boot_id != self.peer {
                return self.stale();
            }
            self.next_epoch = self.next_epoch.wrapping_add(1).max(1).max(floor);
            self.probe = Some(Probe {
                peer: f.boot_id,
                epoch: self.next_epoch,
                seq: f.seq,
                at: now,
                capabilities,
            });
            let mask = [capabilities];
            let ack: &[u8] = if f.payload().is_empty() { &[] } else { &mask };
            return self.tagged(HELLO_ACK, f.seq, f.boot_id, self.next_epoch, ack);
        }
        if f.peer_boot != self.boot {
            return self.stale();
        }
        let bytes = f.payload();
        let Some(n) = bytes.len().checked_sub(4) else {
            self.counters.invalid += 1;
            return Event::None;
        };
        let (data, tag) = bytes.split_at(n);
        let epoch = u32::from_le_bytes([tag[0], tag[1], tag[2], tag[3]]);
        if epoch == 0 {
            return self.stale();
        }
        let pending = self
            .probe
            .filter(|p| p.seq == f.seq && now.wrapping_sub(p.at) < OFFLINE_MS);
        match (self.role, f.kind, data) {
            (Role::Gateway, HELLO_ACK, [] | [_]) => {
                let capabilities = data.first().copied().unwrap_or(0);
                if !pending.is_some_and(|p| p.peer == 0 && capabilities & !p.capabilities == 0)
                    || (self.offered != 0) == data.is_empty()
                    || self.online(now)
                    || ((self.offered != 0 || f.boot_id == self.peer) && epoch <= self.epoch)
                {
                    return self.stale();
                }
                self.probe = Some(Probe {
                    peer: f.boot_id,
                    epoch,
                    seq: f.seq,
                    at: now,
                    capabilities,
                });
                self.last_tx = Some(now);
                return self.tagged(PING, f.seq, f.boot_id, epoch, &[]);
            }
            (Role::Panel { sample, .. }, PING, []) => {
                if let Some(offer) = pending.filter(|p| p.epoch == epoch && p.peer == f.boot_id) {
                    self.bind(offer, now);
                } else if !self.online(now)
                    || epoch != self.epoch
                    || f.boot_id != self.peer
                    || self.last_periodic.is_some_and(|last| f.seq <= last)
                {
                    return self.stale();
                }
                self.last_periodic = Some(f.seq);
                self.last_rx = Some(now);
                return self.send(SAMPLE, f.seq, &sample().encode());
            }
            (Role::Gateway, SAMPLE, _) => {
                let Some(ping) = pending.filter(|p| p.epoch == epoch && p.peer == f.boot_id) else {
                    return self.stale();
                };
                let Some(sample) = Sample::decode(data) else {
                    self.counters.invalid += 1;
                    return Event::None;
                };
                self.bind(ping, now);
                self.counters.ping_rtt_ms = Some(now.wrapping_sub(ping.at));
                self.counters.samples += 1;
                self.sample = Some(sample);
                return Event::None;
            }
            _ => {}
        }
        if !self.online(now) || self.peer != f.boot_id || self.epoch != epoch {
            return self.stale();
        }
        match (self.role, f.kind, data) {
            (Role::Panel { set, sample }, SET_BRIGHTNESS, [value]) if f.seq != 0 => {
                if let Some(prev) = &self.response {
                    if f.seq == prev.seq {
                        if prev.value != *value {
                            return self.send(RESULT, f.seq, &[Status::Conflict as u8, UNKNOWN]);
                        }
                        self.counters.duplicates += 1;
                        return self.send(RESULT, prev.seq, &prev.reply);
                    }
                    if f.seq <= prev.seq {
                        return self.stale();
                    }
                }
                let reply = if *value > 100 {
                    [Status::Invalid as u8, sample().brightness]
                } else if let Some(actual) = set(*value) {
                    self.counters.applied += 1;
                    [Status::Applied as u8, actual]
                } else {
                    [Status::Busy as u8, UNKNOWN]
                };
                self.response = Some(Response {
                    seq: f.seq,
                    value: *value,
                    reply,
                });
                self.send(RESULT, f.seq, &reply)
            }
            (Role::Gateway, RESULT, [code, actual]) => {
                let Some(req) = self.request.filter(|req| req.seq == f.seq) else {
                    return self.stale();
                };
                let status = match *code {
                    0 if *actual == req.value && *actual <= 100 => Status::Applied,
                    1 if *actual <= 100 => Status::Invalid,
                    2 if *actual == UNKNOWN => Status::Busy,
                    5 if *actual == UNKNOWN => Status::Conflict,
                    _ => {
                        self.counters.invalid += 1;
                        return Event::None;
                    }
                };
                self.request = None;
                self.counters.last_rtt_ms = Some(now.wrapping_sub(req.started));
                Event::Completed {
                    seq: f.seq,
                    status,
                    value: (*actual != UNKNOWN).then_some(*actual),
                }
            }
            _ => {
                self.counters.invalid += 1;
                Event::None
            }
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

//! Panel endpoint, including bounded event history and network-state display.
use super::transport::{word, GatewayStatus, PanelCounters, PanelIo, Port};
use super::{Event, Frame, Role, Sample, Session, Status, GATEWAY_STATUS, LINK_STATS, RESULT};
use super::{
    PanelVisionSource, SampleHistory, VisionAck, VisionCommand, VisionMeta, VisionRow, HISTORY,
    HISTORY_READ, HISTORY_REPLY, SAMPLE, VISION, VISION_ACK, VISION_CMD, VISION_META, VISION_ROW,
    VISION_ROW_PACE_MS,
};
use crate::panel_wire::MAX_PAYLOAD;

const STATUS_STALE_MS: u32 = 3_000;
const EVENT_NAMES: &[&str] = &[
    "ONLINE",
    "OFFLINE",
    "SET",
    "REJECTED",
    "DUPLICATE",
    "CRC",
    "FORMAT",
    "OVERFLOW",
    "STALE",
    "TX_BUSY",
    "MQTT_UP",
    "MQTT_DOWN",
    "WIFI_UP",
    "WIFI_DOWN",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelEvent {
    pub id: u32,
    pub session: u32,
    pub gateway_boot: u32,
    pub at_ms: u32,
    pub seq: u16,
    pub kind: &'static str,
    pub value: u32,
}

impl PanelEvent {
    pub(super) const SIZE: usize = 19;
    fn encode(self, b: &mut [u8]) {
        b[0] = EVENT_NAMES
            .iter()
            .position(|s| *s == self.kind)
            .expect("known event") as u8;
        b[1..3].copy_from_slice(&self.seq.to_le_bytes());
        b[3..7].copy_from_slice(&self.id.to_le_bytes());
        b[7..11].copy_from_slice(&self.at_ms.to_le_bytes());
        b[11..15].copy_from_slice(&self.value.to_le_bytes());
        b[15..19].copy_from_slice(&self.session.to_le_bytes());
    }

    pub(super) fn decode(b: &[u8], gateway_boot: u32) -> Option<Self> {
        if b.len() != Self::SIZE {
            return None;
        }
        Some(Self {
            kind: EVENT_NAMES.get(b[0] as usize)?,
            seq: u16::from_le_bytes([b[1], b[2]]),
            id: word(&b[3..]),
            at_ms: word(&b[7..]),
            value: word(&b[11..]),
            session: word(&b[15..]),
            gateway_boot,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PanelStatus {
    pub online: bool,
    pub gateway: Option<GatewayStatus>,
    /// Last report in the current session, even when the report expires.
    pub last_gateway_status_ms: Option<u32>,
    pub last_rx_ms: Option<u32>,
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    /// Subcategories of format_errors, kept local for diagnosis.
    pub uart_errors: u32,
    pub decode_errors: u32,
    pub invalid_frames: u32,
    pub rx_overflow: u32,
    pub duplicates: u32,
    pub applied: u32,
    pub stale: u32,
    pub session: u32,
    pub recent: [Option<PanelEvent>; 4],
}

pub struct PanelEndpoint {
    port: Port,
    session: Session,
    gateway: Option<(u32, GatewayStatus)>,
    last_status_seq: Option<u16>,
    recent: [Option<PanelEvent>; 4],
    event_id: u32,
    active_epoch: u32,
    last_heartbeat: Option<u32>,
    vision_seq: u16,
    last_vision_row_ms: Option<u32>,
}

impl PanelEndpoint {
    pub fn new(boot: u32, sample: fn() -> Sample, set: fn(u8) -> Option<u8>) -> Self {
        Self {
            port: Port::new(),
            session: Session::paired(Role::Panel { sample, set }, boot),
            gateway: None,
            last_status_seq: None,
            recent: [None; 4],
            event_id: 0,
            active_epoch: 0,
            last_heartbeat: None,
            vision_seq: 0,
            last_vision_row_ms: None,
        }
    }

    fn record(&mut self, now: u32, kind: &'static str, seq: u16, value: u32) {
        self.event_id = self.event_id.wrapping_add(1).max(1);
        self.recent.rotate_right(1);
        self.recent[0] = Some(PanelEvent {
            id: self.event_id,
            session: self.session.epoch(),
            gateway_boot: self.session.peer(),
            at_ms: now,
            kind,
            seq,
            value,
        });
    }

    fn counters(&self) -> PanelCounters {
        let t = self.port.traffic;
        let c = &self.session.counters;
        PanelCounters {
            rx_frames: t.rx_frames,
            tx_frames: t.tx_frames,
            crc_errors: t.crc_errors,
            format_errors: t.format_errors.wrapping_add(c.invalid),
            rx_overflow: t.uart.rx_overflow,
            duplicates: c.duplicates,
            applied: c.applied,
            stale: c.stale,
        }
    }

    pub fn status(&self, now: u32) -> PanelStatus {
        let c = self.counters();
        let online = self.session.online(now);
        PanelStatus {
            online,
            gateway: self
                .gateway
                .filter(|(at, _)| online && now.wrapping_sub(*at) < STATUS_STALE_MS)
                .map(|(_, s)| s),
            last_gateway_status_ms: self.gateway.filter(|_| online).map(|(at, _)| at),
            last_rx_ms: self.last_heartbeat,
            rx_frames: c.rx_frames,
            tx_frames: c.tx_frames,
            rx_bytes: self.port.traffic.rx_bytes,
            tx_bytes: self.port.traffic.tx_bytes,
            crc_errors: c.crc_errors,
            format_errors: c.format_errors,
            uart_errors: self.port.traffic.uart.rx_errors,
            decode_errors: self
                .port
                .traffic
                .format_errors
                .wrapping_sub(self.port.traffic.uart.rx_errors),
            invalid_frames: self.session.counters.invalid,
            rx_overflow: c.rx_overflow,
            duplicates: c.duplicates,
            applied: c.applied,
            stale: c.stale,
            session: self.session.epoch(),
            recent: self.recent,
        }
    }

    fn on_link_change(&mut self, now: u32) {
        let epoch = if self.session.online(now) {
            self.session.epoch()
        } else {
            0
        };
        if self.active_epoch != epoch {
            self.gateway = None;
            self.last_status_seq = None;
            self.active_epoch = epoch;
            self.record(now, if epoch == 0 { "OFFLINE" } else { "ONLINE" }, 0, epoch);
        }
    }

    fn diagnostics(&mut self, now: u32, frame: &Frame) -> Event {
        let Some(body) = self.session.extra(now, frame) else {
            return Event::None;
        };
        let Some(gateway) = GatewayStatus::decode(body) else {
            self.session.counters.invalid += 1;
            return Event::None;
        };
        if self
            .last_status_seq
            .is_some_and(|last| frame.seq.wrapping_sub(last) as i16 <= 0)
        {
            return self.session.stale();
        }
        self.last_status_seq = Some(frame.seq);
        if let Some((_, old)) = self.gateway {
            if old.wifi != gateway.wifi {
                self.record(
                    now,
                    if gateway.wifi { "WIFI_UP" } else { "WIFI_DOWN" },
                    frame.seq,
                    0,
                );
            }
            if old.mqtt != gateway.mqtt {
                self.record(
                    now,
                    if gateway.mqtt { "MQTT_UP" } else { "MQTT_DOWN" },
                    frame.seq,
                    0,
                );
            }
        }
        self.gateway = Some((now, gateway));
        // Keep the originating epoch when backfilling across a UART outage.
        // A new gateway boot must never inherit the old gateway's commands.
        let mut data = [0; MAX_PAYLOAD - 4];
        self.counters().encode(&mut data);
        let mut n = PanelCounters::SIZE;
        const PER_REPORT: usize = (MAX_PAYLOAD - 4 - PanelCounters::SIZE) / PanelEvent::SIZE;
        for event in self.recent[..PER_REPORT]
            .iter()
            .rev()
            .flatten()
            .filter(|e| e.gateway_boot == frame.boot_id && e.session != 0)
        {
            event.encode(&mut data[n..n + PanelEvent::SIZE]);
            n += PanelEvent::SIZE;
        }
        self.session.send(LINK_STATS, frame.seq, &data[..n])
    }

    pub fn poll(&mut self, now: u32, io: &mut impl PanelIo) {
        self.poll_inner::<NoVision>(now, io, None, None);
    }

    /// Supply the same task-owned buffer on every poll. Only these panels
    /// advertise history, leaving existing firmware and small targets usable.
    pub fn poll_with_history(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        history: &mut SampleHistory,
    ) {
        self.poll_inner::<NoVision>(now, io, Some(history), None);
    }

    /// Poll with both sample history and an OpenMV vision coprocessor bridge.
    pub fn poll_with_vision<V: PanelVisionSource>(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        history: &mut SampleHistory,
        vision: &mut V,
    ) {
        self.poll_inner(now, io, Some(history), Some(vision));
    }

    fn next_vision_seq(&mut self) -> u16 {
        self.vision_seq = self.vision_seq.wrapping_add(1).max(1);
        self.vision_seq
    }

    fn poll_inner<V: PanelVisionSource>(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        mut history: Option<&mut SampleHistory>,
        mut vision: Option<&mut V>,
    ) {
        self.session.offered = super::DIAGNOSTICS
            | if history.is_some() { HISTORY } else { 0 }
            | if vision.is_some() { VISION } else { 0 };
        self.session.poll(now);
        self.on_link_change(now);
        let before = self.counters();
        let mut sent_reply = false;
        let mut input = [0; 160];
        let len = self.port.read(io, &mut input);
        for &byte in &input[..len] {
            let Some(f) = self.port.push(byte) else {
                continue;
            };
            let duplicates = self.session.counters.duplicates;
            let reply = if f.kind == GATEWAY_STATUS {
                self.diagnostics(now, &f)
            } else if f.kind == HISTORY_READ && self.session.capabilities & HISTORY != 0 {
                let Some(query) = self.session.extra(now, &f) else {
                    continue;
                };
                let mut out = [0; 4 + Sample::SIZE];
                let Some(len) = history
                    .as_ref()
                    .and_then(|h| h.read(self.session.epoch(), query, &mut out))
                else {
                    self.session.counters.invalid += 1;
                    continue;
                };
                self.session.send(HISTORY_REPLY, f.seq, &out[..len])
            } else if f.kind == VISION_CMD && self.session.capabilities & VISION != 0 {
                let Some(raw_cmd) = self.session.extra(now, &f) else {
                    continue;
                };
                let Some(cmd) = VisionCommand::decode(raw_cmd) else {
                    self.session.counters.invalid += 1;
                    continue;
                };
                if let Some(ack) = vision
                    .as_deref_mut()
                    .and_then(|v| v.handle_command(now, cmd))
                {
                    let seq = self.next_vision_seq();
                    self.session.send(VISION_ACK, seq, &ack.encode())
                } else {
                    Event::None
                }
            } else {
                self.session.receive(now, &f)
            };
            self.on_link_change(now);
            if let Event::Tx(tx) = reply {
                sent_reply = true;
                if tx.kind == SAMPLE && self.session.capabilities & HISTORY != 0 {
                    if let Some(h) = history.as_deref_mut() {
                        h.observe(self.session.epoch(), tx.payload());
                    }
                }
                if tx.kind == RESULT {
                    let kind = if self.session.counters.duplicates != duplicates {
                        "DUPLICATE"
                    } else if tx.payload()[0] == Status::Applied as u8 {
                        "SET"
                    } else {
                        "REJECTED"
                    };
                    self.record(now, kind, tx.seq, u32::from(tx.payload()[1]));
                }
                if !self.port.write(io, &tx) {
                    self.record(now, "TX_BUSY", tx.seq, u32::from(tx.kind));
                }
            }
        }
        // Only drip vision packets when no control/heartbeat reply used this
        // poll turn, keeping PING/SAMPLE and SET/RESULT deterministic.
        if !sent_reply && self.session.online(now) && self.session.capabilities & VISION != 0 {
            if let Some(v) = vision.as_deref_mut() {
                let mut vbuf = [0u8; VisionRow::SIZE];
                let pkt = if let Some(ack) = v.take_ack(now) {
                    vbuf[..VisionAck::SIZE].copy_from_slice(&ack.encode());
                    Some((VISION_ACK, VisionAck::SIZE))
                } else if let Some(meta) = v.take_meta(now) {
                    vbuf[..VisionMeta::SIZE].copy_from_slice(&meta.encode());
                    Some((VISION_META, VisionMeta::SIZE))
                } else if self
                    .last_vision_row_ms
                    .map_or(true, |last| now.wrapping_sub(last) >= VISION_ROW_PACE_MS)
                {
                    v.take_row(now).map(|row| {
                        vbuf.copy_from_slice(&row.encode());
                        (VISION_ROW, VisionRow::SIZE)
                    })
                } else {
                    None
                };
                if let Some((kind, len)) = pkt {
                    let seq = self.next_vision_seq();
                    if let Event::Tx(tx) = self.session.send(kind, seq, &vbuf[..len]) {
                        if self.port.write(io, &tx) && kind == VISION_ROW {
                            self.last_vision_row_ms = Some(now);
                        }
                    }
                }
            }
        }
        self.last_heartbeat = self.session.last_rx.or(self.last_heartbeat);
        let after = self.counters();
        for (kind, prev, current) in [
            ("CRC", before.crc_errors, after.crc_errors),
            ("FORMAT", before.format_errors, after.format_errors),
            ("OVERFLOW", before.rx_overflow, after.rx_overflow),
            ("STALE", before.stale, after.stale),
        ] {
            if current != prev {
                self.record(now, kind, 0, current);
            }
        }
    }
}

struct NoVision;
impl PanelVisionSource for NoVision {
    fn take_meta(&mut self, _: u32) -> Option<super::VisionMeta> {
        None
    }
    fn take_row(&mut self, _: u32) -> Option<super::VisionRow> {
        None
    }
    fn take_ack(&mut self, _: u32) -> Option<super::VisionAck> {
        None
    }
    fn handle_command(&mut self, _: u32, _: VisionCommand) -> Option<super::VisionAck> {
        None
    }
}

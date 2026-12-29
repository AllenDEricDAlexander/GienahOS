//! Nonblocking gateway peer. Applications own command IDs and publication.
//! This endpoint owns the UART sequence, session and diagnostic negotiation.
use super::transport::Port;
use super::{
    history::Reader, Counters, Event, Frame, GatewayStatus, GatewayVision, HistoryStats,
    PanelCounters, PanelEvent, PanelIo, Role, Sample, Session, Status, Traffic, VisionAck,
    VisionMeta, GATEWAY_STATUS, HISTORY, HISTORY_READ, HISTORY_REPLY, LINK_STATS, SET_BRIGHTNESS,
    VISION, VISION_ACK, VISION_CMD, VISION_META, VISION_ROW,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GatewayEvent {
    Sent {
        seq: u16,
        retry: bool,
    },
    Completed {
        seq: u16,
        status: Status,
        value: Option<u8>,
    },
    Panel(PanelEvent),
    Missed(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GatewaySnapshot {
    pub gateway_boot: u32,
    pub panel_boot: u32,
    pub session: u32,
    pub sample: Option<Sample>,
    pub sample_age_ms: Option<u32>,
    pub counters: Counters,
    pub traffic: Traffic,
    pub rtt_max_ms: Option<u32>,
    pub panel: Option<PanelCounters>,
}

pub struct GatewayEndpoint {
    port: Port,
    session: Session,
    panel: Option<(u32, PanelCounters)>,
    panel_cursor: (u32, u32),
    next_status_seq: u16,
    next_vision_seq: u16,
    status_at: Option<u32>,
    status_flags: (bool, bool),
    awaiting_stats: bool,
    events_due: bool,
    rtt_max_ms: Option<u32>,
    history: Reader,
}

impl GatewayEndpoint {
    pub fn new(boot: u32) -> Self {
        let mut session = Session::paired(Role::Gateway, boot);
        session.offered |= HISTORY;
        Self {
            port: Port::new(),
            session,
            panel: None,
            panel_cursor: (0, 0),
            next_status_seq: 0,
            next_vision_seq: 0,
            status_at: None,
            status_flags: (false, false),
            awaiting_stats: false,
            events_due: false,
            rtt_max_ms: None,
            history: Reader::default(),
        }
    }

    pub fn history_stats(&self) -> HistoryStats {
        self.history.stats(self.session.capabilities & HISTORY != 0)
    }

    /// A history frame never refreshes heartbeat, telemetry or command state.
    pub fn history_sample(&self, now: u32) -> Option<&Sample> {
        (self.session.online(now) && self.session.capabilities & HISTORY != 0)
            .then(|| self.history.pending_sample())
            .flatten()
    }

    /// Only advance after a receipt from the store for this exact UART epoch.
    pub fn sample_stored(
        &mut self,
        now: u32,
        gateway: u32,
        panel: u32,
        epoch: u32,
        tick: u32,
        replay: bool,
    ) {
        let s = &self.session;
        if s.capabilities & HISTORY != 0
            && s.boot == gateway
            && s.peer() == panel
            && s.epoch() == epoch
            && s.online(now)
            && s.sample
                .is_some_and(|last| last.tick_ms.wrapping_sub(tick) as i32 >= 0)
        {
            self.history.stored(now, tick, replay);
        }
    }

    pub fn snapshot(&self, now: u32) -> GatewaySnapshot {
        let sample = self.session.latest(now);
        GatewaySnapshot {
            gateway_boot: self.session.boot,
            panel_boot: self.session.peer(),
            session: self.session.epoch(),
            sample,
            sample_age_ms: self
                .session
                .last_rx
                .filter(|_| sample.is_some())
                .map(|t| now.wrapping_sub(t)),
            counters: self.session.counters,
            traffic: self.port.traffic,
            rtt_max_ms: self.rtt_max_ms,
            panel: self
                .panel
                .filter(|(at, _)| sample.is_some() && now.wrapping_sub(*at) < 3000)
                .map(|(_, s)| s),
        }
    }

    fn process(
        &mut self,
        io: &mut impl PanelIo,
        event: Event,
        retry: bool,
        emit: &mut impl FnMut(GatewayEvent),
    ) {
        match event {
            Event::Tx(frame) => {
                if self.port.write(io, &frame) && frame.kind == SET_BRIGHTNESS {
                    // Only three panel events fit in a diagnostic reply. Ask
                    // for them after a SET or retry even if RESULT is lost.
                    self.events_due = true;
                    emit(GatewayEvent::Sent {
                        seq: frame.seq,
                        retry,
                    });
                }
            }
            Event::Completed { seq, status, value } => {
                emit(GatewayEvent::Completed { seq, status, value })
            }
            Event::None => {}
        }
    }

    /// Call from the UART owner after checking the application command's
    /// target boot IDs, epoch and expiry against the current snapshot.
    pub fn set_brightness(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        seq: u16,
        value: u8,
        remaining_ms: u32,
        mut emit: impl FnMut(GatewayEvent),
    ) {
        let event = self.session.set_with_budget(now, seq, value, remaining_ms);
        self.process(io, event, false, &mut emit);
    }

    fn on_report(&mut self, now: u32, f: &Frame, emit: &mut impl FnMut(GatewayEvent)) {
        let Some(data) = self.session.extra(now, f) else {
            return;
        };
        if !self.awaiting_stats || f.seq != self.next_status_seq {
            self.session.stale();
            return;
        }
        let Some(counts) = PanelCounters::decode(data) else {
            self.session.counters.invalid += 1;
            return;
        };
        let events = &data[PanelCounters::SIZE..];
        let parsed = events
            .chunks_exact(PanelEvent::SIZE)
            .map(|e| PanelEvent::decode(e, f.peer_boot));
        if events.len() % PanelEvent::SIZE != 0
            || parsed.clone().any(|item| {
                !item.is_some_and(|e| {
                    e.id != 0 && e.session != 0 && e.session <= self.session.epoch()
                })
            })
        {
            self.session.counters.invalid += 1;
            return;
        }
        self.panel = Some((now, counts));
        self.awaiting_stats = false;
        for event in parsed.flatten() {
            // IDs increase within a boot, but may restart at one if backup
            // power was lost. The negotiated epoch orders such incarnations.
            let (session, id) = self.panel_cursor;
            let gap = event.id.wrapping_sub(id);
            if event.session < session || (event.session == session && gap as i32 <= 0) {
                continue;
            }
            if id != 0 && gap as i32 > 1 {
                emit(GatewayEvent::Missed(gap - 1));
            }
            self.panel_cursor = (event.session, event.id);
            emit(GatewayEvent::Panel(event));
        }
    }

    fn publish_status(&mut self, now: u32, io: &mut impl PanelIo, mut status: GatewayStatus) {
        if !self.session.diagnostics(now) {
            return;
        }
        status.mqtt &= status.wifi;
        let flags = (status.wifi, status.mqtt);
        // Coalesce command bursts and avoid replacing an outstanding query
        // before its reply can arrive. Idle traffic stays at one per second.
        let interval = match (self.events_due, self.awaiting_stats) {
            (false, _) => 1000,
            (true, true) => 150,
            (true, false) => 40,
        };
        if self.status_flags == flags
            && self
                .status_at
                .is_some_and(|t| now.wrapping_sub(t) < interval)
        {
            return;
        }
        status.rtt_ms = self.session.counters.ping_rtt_ms;
        status.retries = self.session.counters.retries;
        status.timeouts = self.session.counters.timeouts;
        self.next_status_seq = self.next_status_seq.wrapping_add(1).max(1);
        let Event::Tx(f) =
            self.session
                .send(GATEWAY_STATUS, self.next_status_seq, &status.encode())
        else {
            return;
        };
        self.awaiting_stats = self.port.write(io, &f);
        self.events_due = !self.awaiting_stats;
        self.status_at = Some(now);
        self.status_flags = flags;
    }

    pub fn poll(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        network: GatewayStatus,
        emit: impl FnMut(GatewayEvent),
    ) {
        self.poll_inner(now, io, network, None, emit);
    }

    pub fn poll_with_vision(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        network: GatewayStatus,
        vision: &mut GatewayVision,
        emit: impl FnMut(GatewayEvent),
    ) {
        self.poll_inner(now, io, network, Some(vision), emit);
    }

    #[inline(never)]
    fn poll_inner(
        &mut self,
        now: u32,
        io: &mut impl PanelIo,
        network: GatewayStatus,
        mut vision: Option<&mut GatewayVision>,
        mut emit: impl FnMut(GatewayEvent),
    ) {
        self.session.offered =
            super::DIAGNOSTICS | HISTORY | if vision.is_some() { VISION } else { 0 };
        // Reject stale traffic at the deadline, then drain buffered replies
        // before replacing the outstanding PING or retrying the same SET.
        let action = self.session.expire(now);
        self.process(io, action, true, &mut emit);
        let mut input = [0; 256];
        let n = self.port.read(io, &mut input);
        for &b in &input[..n] {
            let Some(f) = self.port.push(b) else {
                continue;
            };
            if f.kind == LINK_STATS {
                self.on_report(now, &f, &mut emit);
                continue;
            }
            if f.kind == HISTORY_REPLY && self.session.capabilities & HISTORY != 0 {
                if let Some(data) = self.session.extra(now, &f) {
                    if !self.history.accept(f.seq, data) {
                        self.session.stale();
                    }
                }
                continue;
            }
            if matches!(f.kind, VISION_META | VISION_ROW | VISION_ACK)
                && self.session.capabilities & VISION != 0
            {
                let Some(data) = self.session.extra(now, &f) else {
                    continue;
                };
                if let Some(v) = vision.as_deref_mut() {
                    v.sync_session(self.session.peer(), self.session.epoch());
                    match f.kind {
                        VISION_META => {
                            if let Some(meta) = VisionMeta::decode(data) {
                                v.on_meta(now, meta);
                            } else {
                                self.session.counters.invalid += 1;
                            }
                        }
                        VISION_ROW => {
                            if !v.on_raw_row(now, data) {
                                self.session.counters.invalid += 1;
                            }
                        }
                        VISION_ACK => {
                            if let Some(ack) = VisionAck::decode(data) {
                                v.on_ack(now, ack);
                            } else {
                                self.session.counters.invalid += 1;
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            let prior = (self.session.peer(), self.session.epoch());
            let event = self.session.receive(now, &f);
            if prior != (self.session.peer(), self.session.epoch()) {
                self.panel = None;
                // A different board owns a different event counter.
                if prior.0 != self.session.peer() {
                    self.panel_cursor = (0, 0);
                }
                self.status_at = None;
                self.awaiting_stats = false;
                self.events_due = false;
                self.rtt_max_ms = None;
                if let Some(first) = self.session.sample {
                    self.history.bind(first.tick_ms);
                }
            }
            self.process(io, event, false, &mut emit);
        }
        if let Some(v) = vision.as_deref_mut() {
            if self.session.online(now) {
                v.sync_session(self.session.peer(), self.session.epoch());
            } else {
                v.sync_session(0, 0);
            }
        }
        if self.session.capabilities & HISTORY != 0 {
            if let Some(sample) = &self.session.sample {
                self.history
                    .observe(now, network.wifi && network.mqtt, sample.tick_ms);
            }
        }
        if let Some(rtt) = self.session.counters.ping_rtt_ms {
            self.rtt_max_ms = Some(self.rtt_max_ms.unwrap_or(0).max(rtt));
        }
        let action = self.session.transmit(now);
        self.process(io, action, true, &mut emit);
        self.publish_status(now, io, network);
        if self.session.online(now) && self.session.capabilities & VISION != 0 {
            if let Some(cmd) = vision.and_then(|v| v.take_outbound_command()) {
                self.next_vision_seq = self.next_vision_seq.wrapping_add(1).max(1);
                let tx = self
                    .session
                    .send(VISION_CMD, self.next_vision_seq, &cmd.encode());
                self.process(io, tx, false, &mut emit);
                return;
            }
        }
        if network.wifi
            && network.mqtt
            && self.session.diagnostics(now)
            && self.session.capabilities & HISTORY != 0
            && self.session.request.is_none()
            && self.session.last_tx != Some(now)
            && self.status_at != Some(now)
        {
            if let Some((seq, data)) = self.history.pull(now) {
                let read = self.session.send(HISTORY_READ, seq, &data);
                self.process(io, read, false, &mut emit);
            }
        }
    }
}

#[cfg(test)]
#[path = "endpoint_tests.rs"]
mod tests;

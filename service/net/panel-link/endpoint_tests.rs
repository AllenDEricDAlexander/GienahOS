extern crate std;

use super::*;
use crate::panel_link::{PanelEndpoint, UartStats, PING};
use crate::panel_wire::{Decoder, MAX_WIRE};
use std::{collections::VecDeque, vec::Vec};

#[derive(Default)]
struct Io {
    incoming: VecDeque<u8>,
    sent: VecDeque<Frame>,
    busy: bool,
    lose_during_read: bool,
    uart: UartStats,
}

impl Io {
    fn deliver(&mut self, source: &mut Io) {
        while let Some(frame) = source.sent.pop_front() {
            let mut wire = [0; MAX_WIRE];
            let n = frame.encode(&mut wire).unwrap();
            self.incoming.extend(&wire[..n]);
        }
    }
}
impl PanelIo for Io {
    fn read(&mut self, dst: &mut [u8]) -> usize {
        let n = dst.len().min(self.incoming.len());
        for x in &mut dst[..n] {
            *x = self.incoming.pop_front().unwrap();
        }
        if core::mem::take(&mut self.lose_during_read) {
            self.uart.rx_overflow += 1;
        }
        n
    }
    fn try_write(&mut self, packet: &[u8]) -> bool {
        if self.busy {
            return false;
        }
        let mut decoder = Decoder::new();
        let frame = packet
            .iter()
            .find_map(|&b| decoder.push(b))
            .unwrap()
            .unwrap();
        self.sent.push_back(frame);
        true
    }
    fn stats(&self) -> UartStats {
        self.uart
    }
}

fn panel() -> PanelEndpoint {
    PanelEndpoint::new(
        17,
        || Sample {
            brightness: 43,
            ..Default::default()
        },
        Some,
    )
}

struct Pair {
    panel: PanelEndpoint,
    gateway: GatewayEndpoint,
    p: Io,
    g: Io,
    events: Vec<GatewayEvent>,
}

impl Pair {
    fn connect() -> Self {
        let mut pair = Self {
            panel: panel(),
            gateway: GatewayEndpoint::new(45),
            p: Io::default(),
            g: Io::default(),
            events: Vec::new(),
        };
        for t in 0..4 {
            pair.cycle(t);
        }
        assert!(pair.gateway.snapshot(4).sample.is_some());
        pair
    }
    fn cycle(&mut self, t: u32) {
        self.g.deliver(&mut self.p);
        self.gateway.poll(
            t,
            &mut self.g,
            GatewayStatus {
                wifi: true,
                mqtt: true,
                rssi: -45,
                ..Default::default()
            },
            |ev| self.events.push(ev),
        );
        self.p.deliver(&mut self.g);
        self.panel.poll(t, &mut self.p);
    }
    fn request(&mut self, now: u32) {
        self.gateway
            .set_brightness(now, &mut self.g, 1, 75, 5000, |e| self.events.push(e));
    }
}

#[test]
fn backfill_reports_once_and_does_not_keep_a_dead_link_alive() {
    let mut pair = Pair::connect();
    let status = pair.panel.status(5);
    assert!(status.gateway.unwrap().mqtt);
    pair.request(5);
    for t in [6, 7, 501, 502, 1005, 1006, 1506, 1507, 2007, 2008] {
        pair.cycle(t);
    }
    let snapshot = pair.gateway.snapshot(2010);
    assert_eq!(snapshot.panel.unwrap().applied, 1);
    assert_eq!(
        pair.events
            .iter()
            .filter(
                |e| matches!(e,GatewayEvent::Panel(event) if event.kind=="SET" && event.value==75)
            )
            .count(),
        1
    );
    assert!(pair.events.contains(&GatewayEvent::Completed {
        seq: 1,
        status: Status::Applied,
        value: Some(75)
    }));
    assert_eq!(snapshot.counters.last_rtt_ms, Some(2));
    assert_eq!(snapshot.traffic.rx_bytes, pair.panel.status(2010).tx_bytes);
    assert!(!pair.panel.status(4010).online);
    assert!(pair.panel.status(4010).gateway.is_none());
    assert!(pair.gateway.snapshot(4010).panel.is_none());
}

#[test]
fn status_expires_even_if_heartbeats_keep_arriving() {
    let mut pair = Pair::connect();
    for t in (500..=5000).step_by(500) {
        pair.g.deliver(&mut pair.p);
        pair.gateway
            .poll(t, &mut pair.g, GatewayStatus::default(), |_| {});
        pair.g.sent.retain(|f| f.kind != GATEWAY_STATUS);
        pair.p.deliver(&mut pair.g);
        pair.panel.poll(t, &mut pair.p);
    }
    let stale = pair.panel.status(5000);
    assert!(stale.online);
    assert!(stale.gateway.is_none());
    assert!(stale.last_gateway_status_ms.is_some());
    assert!(pair.gateway.snapshot(5000).panel.is_none());
    for t in [5500, 5501, 5502, 5503] {
        pair.cycle(t);
    }
    let current = pair.panel.status(5503);
    assert!(current.online);
    assert!(current.gateway.unwrap().mqtt);
    assert_ne!(current.last_gateway_status_ms, stale.last_gateway_status_ms);
}

#[test]
fn diagnostic_counters_distinguish_receiver_loss_bad_frames_and_retired_peer() {
    let mut pair = Pair::connect();
    let before = pair.panel.status(5);
    pair.p.uart.rx_errors += 1;
    pair.panel.poll(6, &mut pair.p);
    let receiver = pair.panel.status(6);
    assert_eq!(receiver.uart_errors, before.uart_errors + 1);
    assert_eq!(receiver.format_errors, before.format_errors + 1);
    assert_eq!(receiver.decode_errors, before.decode_errors);

    // Invalid COBS frame followed by a correctly framed invalid status.
    pair.p.incoming.extend([1, 0]);
    pair.panel.poll(7, &mut pair.p);
    let decoder = pair.panel.status(7);
    assert_eq!(decoder.decode_errors, before.decode_errors + 1);
    assert_eq!(decoder.format_errors, before.format_errors + 2);

    let epoch = pair.gateway.snapshot(7).session.to_le_bytes();
    pair.g.sent.push_back(Frame::new(GATEWAY_STATUS, 45, 17, 100, &epoch).unwrap());
    pair.p.deliver(&mut pair.g);
    pair.panel.poll(8, &mut pair.p);
    let invalid = pair.panel.status(8);
    assert_eq!(invalid.invalid_frames, before.invalid_frames + 1);
    assert_eq!(invalid.format_errors, before.format_errors + 3);

    // Valid wire/CRC from a retired peer is not a framing failure or a
    // reason to discard the active session.
    pair.g.sent.push_back(Frame::new(PING, 44, 17, 101, &epoch).unwrap());
    pair.p.deliver(&mut pair.g);
    pair.panel.poll(9, &mut pair.p);
    let stale = pair.panel.status(9);
    assert_eq!(stale.stale, invalid.stale + 1);
    assert_eq!(stale.format_errors, invalid.format_errors);
    assert_eq!(stale.session, before.session);
    assert!(stale.online);
}

#[test]
fn loss_during_read_discards_command_and_retry_applies_once() {
    let mut pair = Pair::connect();
    pair.p.lose_during_read = true;
    pair.request(5);
    pair.cycle(6);
    assert_eq!(pair.panel.status(6).applied, 0);
    assert_eq!(pair.panel.status(6).rx_overflow, 1);
    pair.cycle(360);
    pair.cycle(361);
    assert_eq!(pair.panel.status(361).applied, 1);
    assert!(pair.events.contains(&GatewayEvent::Sent {
        seq: 1,
        retry: true
    }));
}

#[test]
fn short_upstream_ttl_blocks_delayed_first_send_and_retry_at_exact_expiry() {
    for window in [1, 350] {
        let mut pair = Pair::connect();
        pair.g.busy = true;
        pair.gateway
            .set_brightness(5, &mut pair.g, 1, 75, window, |e| pair.events.push(e));
        pair.g.busy = false;
        for t in [355, 356, 705, 706, 1055, 1056] {
            pair.cycle(t);
        }
        assert_eq!(pair.panel.status(1056).applied, 0);
        assert_eq!(pair.gateway.snapshot(1056).counters.retries, 0);
        assert!(pair.events.contains(&GatewayEvent::Completed {
            seq: 1,
            status: Status::Timeout,
            value: None,
        }));
    }
}

#[test]
fn elapsed_retry_budget_does_not_hide_a_real_reply() {
    let mut pair = Pair::connect();
    pair.gateway
        .set_brightness(5, &mut pair.g, 1, 75, 1, |e| pair.events.push(e));
    pair.cycle(6);
    pair.cycle(360);
    assert_eq!(pair.panel.status(360).applied, 1);
    assert!(pair.events.contains(&GatewayEvent::Completed {
        seq: 1,
        status: Status::Applied,
        value: Some(75),
    }));
}

#[test]
fn transmit_backpressure_never_releases_expired_command() {
    let mut pair = Pair::connect();
    pair.g.busy = true;
    pair.request(5);
    for t in [360, 720, 1100] {
        pair.cycle(t);
    }
    assert!(pair.events.contains(&GatewayEvent::Completed {
        seq: 1,
        status: Status::Timeout,
        value: None
    }));
    assert!(!pair
        .events
        .iter()
        .any(|e| matches!(e, GatewayEvent::Sent { .. })));
    pair.g.busy = false;
    pair.cycle(1110);
    assert_eq!(pair.panel.status(1110).applied, 0);
    assert!(pair.gateway.snapshot(1110).traffic.tx_busy >= 3);
}

#[test]
fn panel_loses_backup_domain_and_reuses_boot_value() {
    let mut pair = Pair::connect();
    for t in [2200, 4500] {
        let first = pair.gateway.snapshot(t - 1000).session;
        pair.panel = panel();
        for s in t..t + 5 {
            pair.cycle(s);
        }
        let renewed = pair.gateway.snapshot(t + 5);
        assert!(renewed.sample.is_some());
        assert!(renewed.session > first);
    }
}

#[test]
fn backfilled_commands_keep_their_original_session() {
    let mut pair = Pair::connect();
    let original = pair.gateway.snapshot(5).session;
    pair.request(6);
    pair.cycle(7);
    pair.cycle(8);
    // The panel has applied the command but not reported its event yet.
    for t in 2300..2305 {
        pair.cycle(t);
    }
    let new = pair.gateway.snapshot(2305).session;
    assert!(new > original);
    assert!(pair.events.iter().any(|e| matches!(e, GatewayEvent::Panel(ev) if ev.kind=="SET" && ev.session==original && ev.seq==1 && ev.value==75)));
    pair.gateway
        .set_brightness(2400, &mut pair.g, 1, 26, 5000, |e| pair.events.push(e));
    for t in [2410, 2420, 2750, 2751, 3305, 3306] {
        pair.cycle(t);
    }
    let sent: Vec<_> = pair
        .events
        .iter()
        .filter_map(|e| match e {
            GatewayEvent::Panel(ev) if ev.kind == "SET" => Some((ev.session, ev.seq, ev.value)),
            _ => None,
        })
        .collect();
    assert_eq!(sent, [(original, 1, 75), (new, 1, 26)]);
}

#[test]
fn same_id_panel_reset_restarts_event_counter_without_hiding_new_events() {
    let mut pair = Pair::connect();
    pair.request(6);
    for t in [7, 8, 510, 511, 1010, 1011] {
        pair.cycle(t);
    }
    let first = pair.gateway.snapshot(1100).session;
    pair.panel = panel();
    for t in 3500..3505 {
        pair.cycle(t);
    }
    let next = pair.gateway.snapshot(3505).session;
    assert!(next > first);
    pair.request(3510);
    for t in [3511, 3512, 4010, 4011, 4520, 4521] {
        pair.cycle(t);
    }
    let sessions: Vec<_> = pair
        .events
        .iter()
        .filter_map(|e| match e {
            GatewayEvent::Panel(ev) if ev.kind == "SET" => Some(ev.session),
            _ => None,
        })
        .collect();
    assert_eq!(sessions, [first, next]);
}

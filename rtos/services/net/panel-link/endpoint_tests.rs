extern crate std;

use super::*;
use crate::panel_link::{PanelEndpoint, SampleHistory, UartStats, PING};
use crate::panel_wire::{Decoder, MAX_WIRE};
use std::{collections::VecDeque, vec::Vec};

#[derive(Default)]
struct Io {
    incoming: VecDeque<u8>,
    leading_delimiters: usize,
    sent: VecDeque<Frame>,
    busy: bool,
    lose_during_read: bool,
    uart: UartStats,
}

impl Io {
    fn deliver(&mut self, source: &mut Io) {
        for _ in 0..core::mem::take(&mut source.leading_delimiters) {
            self.incoming.push_back(0);
        }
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
        self.leading_delimiters += packet.iter().take_while(|&&b| b == 0).count();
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

// Each test runs its own panel sample clock, including in parallel runs.
std::thread_local! {
    static SAMPLE_TICK: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

struct Pair {
    panel: PanelEndpoint,
    gateway: GatewayEndpoint,
    p: Io,
    g: Io,
    events: Vec<GatewayEvent>,
}

impl Pair {
    fn new(panel: PanelEndpoint) -> Self {
        Self {
            panel,
            gateway: GatewayEndpoint::new(45),
            p: Io::default(),
            g: Io::default(),
            events: Vec::new(),
        }
    }

    fn connect() -> Self {
        let mut pair = Self::new(panel());
        for t in 0..4 {
            pair.cycle(t);
        }
        assert!(pair.gateway.snapshot(4).sample.is_some());
        pair
    }
    fn cycle(&mut self, t: u32) {
        self.exchange(t, true, None);
    }

    fn exchange(&mut self, t: u32, connected: bool, history: Option<&mut SampleHistory>) {
        self.g.deliver(&mut self.p);
        self.gateway.poll(
            t,
            &mut self.g,
            GatewayStatus {
                wifi: connected,
                mqtt: connected,
                rssi: -45,
                ..Default::default()
            },
            |ev| self.events.push(ev),
        );
        self.p.deliver(&mut self.g);
        if let Some(history) = history {
            SAMPLE_TICK.set(t);
            self.panel.poll_with_history(t, &mut self.p, history);
        } else {
            self.panel.poll(t, &mut self.p);
        }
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
fn rapid_controls_reach_the_event_log_before_the_next_periodic_report() {
    let mut pair = Pair::connect();
    for seq in 1..=9 {
        let start = 5 + u32::from(seq - 1) * 60;
        pair.gateway
            .set_brightness(start, &mut pair.g, seq, 75, 5000, |ev| pair.events.push(ev));
        for t in start..start + 60 {
            pair.cycle(t);
        }
    }
    let applied: Vec<_> = pair
        .events
        .iter()
        .filter_map(|ev| match ev {
            GatewayEvent::Panel(e) if e.kind == "SET" => Some(e.seq),
            _ => None,
        })
        .collect();
    assert_eq!(applied, [1, 2, 3, 4, 5, 6, 7, 8, 9]);
    assert!(!pair
        .events
        .iter()
        .any(|e| matches!(e, GatewayEvent::Missed(_))));
    let before = pair.gateway.snapshot(550).traffic.tx_frames;
    for t in 550..950 {
        pair.cycle(t);
    }
    assert_eq!(pair.gateway.snapshot(950).traffic.tx_frames, before);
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
    pair.g
        .sent
        .push_back(Frame::new(GATEWAY_STATUS, 45, 17, 100, &epoch).unwrap());
    pair.p.deliver(&mut pair.g);
    pair.panel.poll(8, &mut pair.p);
    let invalid = pair.panel.status(8);
    assert_eq!(invalid.invalid_frames, before.invalid_frames + 1);
    assert_eq!(invalid.format_errors, before.format_errors + 3);

    // Valid wire/CRC from a retired peer is not a framing failure or a
    // reason to discard the active session.
    pair.g
        .sent
        .push_back(Frame::new(PING, 44, 17, 101, &epoch).unwrap());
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
/// Leave the first history reply on the wire after a six-second outage.
fn recovering_pair() -> (Pair, SampleHistory) {
    let mut pair = Pair::new(PanelEndpoint::new(
        17,
        || Sample {
            tick_ms: SAMPLE_TICK.get(),
            brightness: 71,
            ..Default::default()
        },
        Some,
    ));
    let mut ring = SampleHistory::new();
    for t in 0..=6505 {
        pair.exchange(t, !(100..6500).contains(&t), Some(&mut ring));
        if t == 5 || t == 6504 {
            let s = pair.gateway.snapshot(t);
            pair.gateway
                .sample_stored(t, 45, 17, s.session, s.sample.unwrap().tick_ms, false);
        }
    }
    (pair, ring)
}

#[test]
fn negotiated_backfill_is_paced_fenced_and_independent_of_liveness() {
    use crate::panel_link::{HISTORY_READ, HISTORY_REPLY};
    let (mut pair, mut ring) = recovering_pair();
    let s = pair.gateway.snapshot(6505);
    assert_eq!(
        pair.gateway.history_stats().capacity,
        crate::panel_link::HISTORY_CAPACITY as u32
    );
    let latest = s.sample.unwrap().tick_ms;
    let frame = pair
        .p
        .sent
        .iter()
        .find(|f| f.kind == HISTORY_REPLY)
        .unwrap()
        .clone();
    assert_eq!(frame.payload().len(), 4 + Sample::SIZE + 4);
    // Lose the reply and verify retry is paced without affecting control.
    pair.p.sent.clear();
    let mut got = Vec::new();
    for t in 6506..=7480 {
        pair.exchange(t, true, Some(&mut ring));
        let gateway = &mut pair.gateway;
        if let Some(sample) = gateway.history_sample(t).copied() {
            assert!(sample.tick_ms < latest);
            assert!(gateway.snapshot(t).sample.unwrap().tick_ms >= latest);
            if got.is_empty() {
                assert!(t >= 6855);
                gateway.sample_stored(t, 45, 17, s.session + 1, sample.tick_ms, true);
                assert_eq!(gateway.history_sample(t), Some(&sample));
                pair.p.sent.push_back(frame.clone());
            }
            got.push(sample.tick_ms);
            gateway.sample_stored(t, 45, 17, s.session, sample.tick_ms, true);
        }
    }
    assert_eq!(got, [1001, 2001, 3001, 4001, 5001, 6001]);
    assert_eq!(pair.gateway.history_stats().replayed, 6);
    assert_eq!(pair.gateway.snapshot(7481).counters.stale, 1);
    // Neither a wrong-session pull nor replay traffic can keep one end alive.
    let mut stale = [0; 12];
    stale[4..8].copy_from_slice(&10000u32.to_le_bytes());
    stale[8..].copy_from_slice(&(s.session + 1).to_le_bytes());
    for t in [7800, 8200, 9500] {
        pair.g.sent.clear();
        pair.g
            .sent
            .push_back(Frame::new(HISTORY_READ, 45, 17, 10, &stale).unwrap());
        pair.p.deliver(&mut pair.g);
        pair.panel.poll_with_history(t, &mut pair.p, &mut ring);
        assert!(pair.p.sent.iter().all(|f| f.kind != HISTORY_REPLY));
    }
    assert!(!pair.panel.status(9500).online);
}

#[test]
fn a_legacy_panel_never_receives_history_requests() {
    let mut pair = Pair::connect();
    assert_eq!(pair.gateway.history_stats().capacity, 0);
    pair.gateway.sample_stored(10, 45, 17, 1, 0, false);
    for t in 11..2011 {
        pair.cycle(t);
    }
    assert_eq!(pair.panel.status(2011).format_errors, 0);
    assert_eq!(pair.gateway.history_stats().pending, 0);
}

#[test]
fn replacing_a_panel_with_legacy_firmware_discards_its_pending_transfer() {
    let (mut pair, mut ring) = recovering_pair();
    pair.exchange(6506, true, Some(&mut ring));
    let pending = pair.gateway.history_sample(6506).unwrap().tick_ms;
    let old_epoch = pair.gateway.snapshot(6506).session;

    // Even a reused boot ID must negotiate a new epoch. A late Server
    // receipt for the previous firmware can no longer advance the cursor.
    pair.panel = panel();
    for t in 9000..=9100 {
        pair.cycle(t);
    }
    assert!(pair.gateway.snapshot(9100).session > old_epoch);
    pair.gateway
        .sample_stored(9100, 45, 17, old_epoch, pending, true);
    let stats = pair.gateway.history_stats();
    assert_eq!((stats.capacity, stats.pending, stats.replayed), (0, 0, 0));
    assert!(stats.dropped > 0);
    assert!(pair.gateway.history_sample(9100).is_none());
    assert_eq!(pair.panel.status(9100).format_errors, 0);
}

#[test]
fn first_handshake_after_a_reset_starts_at_a_frame_boundary() {
    struct Captured(Vec<u8>);
    impl PanelIo for Captured {
        fn read(&mut self, _: &mut [u8]) -> usize {
            0
        }
        fn try_write(&mut self, bytes: &[u8]) -> bool {
            self.0.extend_from_slice(bytes);
            true
        }
        fn stats(&self) -> UartStats {
            UartStats::default()
        }
    }
    let mut tx = Port::new();
    for kind in [crate::panel_link::HELLO, crate::panel_link::HELLO_ACK] {
        let mut io = Captured(Vec::new());
        let frame = Frame::new(kind, 1, 2, 1, &[1, 2, 3, 4, 5]).unwrap();
        assert!(tx.write(&mut io, &frame));
        assert_eq!(io.0[0], 0);
        let mut rx = Port::new();
        // A truncated pre-reset message still counts as a format error, but
        // the first valid new frame must not be consumed by resynchronization.
        assert!(rx.push(25).is_none());
        assert_eq!(io.0.into_iter().find_map(|b| rx.push(b)), Some(frame));
        assert_eq!(rx.traffic.format_errors, 1);
    }
    let mut io = Captured(Vec::new());
    let ping = Frame::new(crate::panel_link::PING, 1, 2, 3, &[1, 2, 3, 4]).unwrap();
    assert!(tx.write(&mut io, &ping));
    assert_ne!(io.0[0], 0);
}

#[test]
fn vision_rows_assemble_strips_and_commands_round_trip_without_starving_heartbeats() {
    use crate::panel_link::{
        rgb332_to_rgb565, write_base64_strip, GatewayVision, PanelVisionSource, VisionAck,
        VisionCmdKind, VisionCommand, VisionMeta, VisionMode, VisionRow, VisionStatus,
        VISION_STRIP_BYTES, VISION_STRIP_ROWS, VISION_WIDTH,
    };

    assert_eq!(rgb332_to_rgb565(0x00), 0x0000);
    assert_eq!(rgb332_to_rgb565(0xff), 0xffff);
    assert_eq!(rgb332_to_rgb565(0xe0), 0xf800);

    struct MockVision {
        meta: Option<VisionMeta>,
        next_row: u8,
        last_cmd: Option<VisionCommand>,
    }
    impl PanelVisionSource for MockVision {
        fn take_meta(&mut self, _: u32) -> Option<VisionMeta> {
            self.meta.take()
        }
        fn take_row(&mut self, _: u32) -> Option<VisionRow> {
            if self.next_row >= VISION_STRIP_ROWS as u8 {
                return None;
            }
            let row = self.next_row;
            self.next_row += 1;
            let mut pixels = [0u8; VISION_WIDTH];
            for (i, p) in pixels.iter_mut().enumerate() {
                *p = row.wrapping_mul(17).wrapping_add(i as u8);
            }
            Some(VisionRow {
                frame_id: 9,
                row,
                flags: 1,
                pixels,
            })
        }
        fn take_ack(&mut self, _: u32) -> Option<VisionAck> {
            None
        }
        fn handle_command(&mut self, _: u32, cmd: VisionCommand) -> Option<VisionAck> {
            self.last_cmd = Some(cmd);
            Some(VisionAck {
                seq: cmd.seq,
                result: 0,
                active_mode: match cmd.kind {
                    VisionCmdKind::Idle => VisionMode::Idle,
                    VisionCmdKind::Detect => VisionMode::Detect,
                    VisionCmdKind::Enroll => VisionMode::Enroll,
                    _ => VisionMode::Recog,
                },
            })
        }
    }

    let mut panel_ep = panel();
    let mut gateway_ep = GatewayEndpoint::new(45);
    let mut history = SampleHistory::new();
    let mut gw_vision = GatewayVision::new();
    let mut panel_vision = MockVision {
        meta: Some(VisionMeta {
            frame_id: 9,
            mode: VisionMode::Recog,
            status: VisionStatus::Match,
            uid: 1,
            enroll_step: 0,
            db_count: 2,
            fps_tenths: 185,
            dist: 6420,
            box_rect: Some([20, 10, 28, 34]),
        }),
        next_row: 0,
        last_cmd: None,
    };
    let mut p_io = Io::default();
    let mut g_io = Io::default();
    let net = GatewayStatus {
        wifi: true,
        mqtt: true,
        rssi: -52,
        ..Default::default()
    };

    for t in (0..=150).step_by(5) {
        gateway_ep.poll_with_vision(t, &mut g_io, net, &mut gw_vision, |_| {});
        p_io.deliver(&mut g_io);
        panel_ep.poll_with_vision(t, &mut p_io, &mut history, &mut panel_vision);
        g_io.deliver(&mut p_io);
    }

    let meta = gw_vision.meta(150).expect("vision metadata received");
    assert_eq!(meta.uid, 1);
    assert_eq!(meta.status, VisionStatus::Match);
    assert_eq!(meta.box_rect, Some([20, 10, 28, 34]));

    let strip = gw_vision.ready_strip(150).expect("6-row strip assembled");
    assert_eq!((strip.frame_id, strip.strip), (9, 0));
    assert_eq!(strip.pixels.len(), VISION_STRIP_BYTES);
    assert_eq!(strip.pixels[VISION_WIDTH + 3], 17 + 3);

    let mut b64 = std::string::String::new();
    write_base64_strip(&strip.pixels, &mut b64).unwrap();
    assert_eq!(b64.len(), 640);

    let cmd_seq = gw_vision.enqueue_command(VisionCmdKind::Enroll, 2).unwrap();
    for t in (155..=175).step_by(5) {
        gateway_ep.poll_with_vision(t, &mut g_io, net, &mut gw_vision, |_| {});
        p_io.deliver(&mut g_io);
        panel_ep.poll_with_vision(t, &mut p_io, &mut history, &mut panel_vision);
        g_io.deliver(&mut p_io);
    }
    assert_eq!(
        panel_vision.last_cmd,
        Some(VisionCommand {
            kind: VisionCmdKind::Enroll,
            arg: 2,
            seq: cmd_seq,
        })
    );
    let (_, ack) = gw_vision.last_ack().expect("vision ack received");
    assert_eq!(ack.seq, cmd_seq);
    assert_eq!(ack.active_mode, VisionMode::Enroll);
}

use super::command::Command;
use super::*;
use gienah_service::{
    json::FixedStr,
    panel_link::{PanelCounters, Sample},
};

fn active() -> LinkState {
    LinkState {
        identity: Identity {
            gateway: 42,
            panel: 76,
            session: 3,
        },
        online: true,
    }
}

const MQTT_CMD: &str = r#"{"commandId":"c-1","type":"PANEL_BRIGHTNESS","value":60,"gatewayBoot":42,"panelBoot":76,"session":3,"gatewayTick":100,"ttlMs":5000}"#;

#[test]
fn bounded_remote_ids_cannot_lock_local_control_after_mqtt_loss() {
    let mut h = History::new();
    let link = active();
    let mut cmd = Command::new(link.identity, 0, 34);
    cmd.remote = true;
    cmd.id.set_str("old");
    h.enqueue(10, link, cmd).unwrap();
    h.current().unwrap().update(State::Applied, Some(34));
    for i in 0..32 {
        let now = 5500 + i;
        let c = h
            .enqueue(now, link, Command::new(link.identity, now, 29))
            .unwrap();
        assert!(c.id.as_str().starts_with("web-"));
        h.current().unwrap().update(State::Applied, Some(29));
    }
}

#[cfg(feature = "mqtt")]
#[test]
fn busy_is_idempotent_after_the_local_operation_completes() {
    let mut h = History::new();
    let link = active();
    h.enqueue(100, link, Command::new(link.identity, 100, 41))
        .unwrap();
    let command = command::parse(MQTT_CMD).unwrap();
    assert_eq!(
        h.remote(101, link, command, false).unwrap().status,
        State::Busy
    );
    h.current().unwrap().update(State::Applied, Some(41));
    assert_eq!(
        h.remote(120, link, command, false).unwrap().status,
        State::Busy
    );
    assert!(!h.busy());
    assert_eq!(h.latest().unwrap().actual, Some(41));
    let mut forged = command;
    forged.target = 30;
    assert_eq!(
        h.remote(121, link, forged, false).unwrap().status,
        State::Conflict
    );
}

#[cfg(feature = "mqtt")]
#[test]
fn valid_remote_dispatch_checks_expiry_identity_and_deduplicates() {
    let link = active();
    let cmd = command::parse(MQTT_CMD).unwrap();
    let mut h = History::new();
    assert_eq!(
        h.remote(5100, link, cmd, false).unwrap().status,
        State::Expired
    );
    let mut foreign = cmd;
    foreign.identity.panel += 1;
    foreign.id.set_str("old-boot");
    assert_eq!(
        h.remote(110, link, foreign, false).unwrap().status,
        State::Conflict
    );
    assert!(h.remote(111, link, cmd, false).is_none());
    assert!(h.remote(112, link, cmd, false).is_none());
    h.current().unwrap().update(State::Applied, Some(60));
    let answer = h.remote(113, link, cmd, false).unwrap();
    assert_eq!(
        (answer.status, answer.actual, answer.seq),
        (State::Applied, Some(60), 1)
    );
    let mut next = Command::new(link.identity, u32::MAX - 40, 100);
    next.ttl_ms = 100;
    assert!(!next.expired(30));
    assert!(next.expired(80));
}

#[cfg(feature = "mqtt")]
#[test]
fn malformed_json_is_never_interpreted_as_a_partial_command() {
    for replacement in [
        "60.1",
        "060",
        "6e1",
        "60,\"value\":12",
        "-1",
        "null",
        "{}",
        "4294967297",
        "\"60\"",
    ] {
        assert!(command::parse(&MQTT_CMD.replace("60", replacement)).is_none());
    }
    for id in [
        "",
        "web-123",
        "bad#id",
        "has space",
        "1234567890123456789012345678901234567890",
    ] {
        assert!(command::parse(&MQTT_CMD.replace("c-1", id)).is_none());
    }
}

#[cfg(feature = "web")]
#[test]
fn log_is_bounded_pages_from_an_exclusive_id_and_reports_missed_events() {
    let mut p = Policy::new();
    for i in 1..=40u32 {
        p.log
            .push(i, active().identity, Path::Panel, "CRC", 0, Some(i));
    }
    assert_eq!(p.log.drops, 8);
    assert_eq!(p.log.recent(None).count(), 32);
    assert_eq!(p.log.recent(Some(35)).next().unwrap().id, 34);
    assert_eq!(p.log.recent(Some(9)).count(), 0);
}

#[test]
fn max_numeric_values_fit_shared_json_buffers_or_fail_closed() {
    let m = u32::MAX;
    let mut p = Policy::new();
    let s = GatewaySnapshot {
        gateway_boot: m,
        panel_boot: m,
        session: m,
        sample_age_ms: Some(1999),
        rtt_max_ms: Some(m),
        sample: Some(Sample {
            brightness: 100,
            light: Some(100),
            tasks: u8::MAX,
            watchdog_ok: false,
            tick_ms: m,
            heap_used: m,
            heap_total: m,
            mcu_temp: Some(i32::MIN + 1),
            motion_temp: Some(i32::MAX),
            accel_mg: Some([i32::MIN + 1; 3]),
            gyro_mdps: Some([i32::MAX; 3]),
            mode: 4,
            lights: 255,
            buzzer: false,
            knob: false,
        }),
        panel: Some(PanelCounters {
            rx_frames: m,
            tx_frames: m,
            crc_errors: m,
            format_errors: m,
            rx_overflow: m,
            duplicates: m,
            applied: m,
            stale: m,
        }),
        traffic: gienah_service::panel_link::Traffic {
            rx_frames: m,
            tx_frames: m,
            rx_bytes: m,
            tx_bytes: m,
            crc_errors: m,
            format_errors: m,
            tx_busy: m,
            uart: UartStats {
                rx_overflow: m,
                rx_high_water: m,
                rx_errors: m,
            },
        },
        counters: gienah_service::panel_link::Counters {
            retries: m,
            timeouts: m,
            stale: m,
            disconnects: m,
            ping_rtt_ms: Some(m),
            ..Default::default()
        },
    };
    let mut cmd = Command::new((&s).into(), 0, 100);
    cmd.remote = true;
    cmd.id.set_str("123456789012345678901234567890123456789");
    p.history.enqueue(1, LinkState::from(&s), cmd).unwrap();
    let mut body = FixedStr::<896>::new();
    output::encode(&mut body, |out| {
        output::telemetry(out, &s, m, Some(&p), false)
    })
    .unwrap();
    assert!(body.len < 896 && body.as_str().ends_with('}'));
    output::encode(&mut body, |out| {
        output::metrics(
            out,
            &s,
            m,
            m,
            gienah_service::panel_link::HistoryStats {
                capacity: gienah_service::panel_link::HISTORY_CAPACITY as u32,
                pending: gienah_service::panel_link::HISTORY_CAPACITY as u32,
                dropped: m,
                replayed: m,
            },
        )
    })
    .unwrap();
    assert!(body.len < 896 && body.as_str().ends_with('}'));
    assert!(body.len <= 768, "metrics need {} bytes", body.len);
    let mut short = FixedStr::<128>::new();
    assert!(output::encode(&mut short, |out| output::telemetry(
        out,
        &s,
        m,
        Some(&p),
        false
    ))
    .is_err());
    assert!(short.as_bytes().is_empty());
    #[cfg(feature = "web")]
    {
        p.history.current().unwrap().seq = u16::MAX;
        for _ in 0..4 {
            p.log
                .push(m, cmd.identity, Path::Local, "DUPLICATE", u16::MAX, Some(m))
                .command_id = cmd.id;
        }
        p.log.drops = m;
        output::encode(&mut body, |out| web::events(out, &p, None, None)).unwrap();
        assert_eq!(body.as_str().matches(cmd.id.as_str()).count(), 3);
        assert!(body.as_str().ends_with("\"nextBefore\":2}"));
    }
    #[cfg(feature = "mqtt")]
    {
        cmd.seq = u16::MAX;
        cmd.update(State::Applied, Some(100));
        let mut ack = FixedStr::<320>::new();
        output::encode(&mut ack, |out| output::ack(out, &cmd)).unwrap();
        assert!(ack.len < 320);
    }
}

#[cfg(feature = "web")]
#[test]
fn command_trace_pages_before_newer_unrelated_events() {
    let mut p = Policy::new();
    let link = active();
    let c = p
        .history
        .enqueue(1, link, Command::new(link.identity, 1, 52))
        .unwrap();
    for i in 1..=4 {
        p.log
            .push(i, link.identity, Path::Tx, "SET", c.seq, Some(52))
            .command_id = c.id;
    }
    for i in 5..=10 {
        p.log.push(i, link.identity, Path::Local, "CRC", 0, Some(i));
    }
    let mut body = FixedStr::<896>::new();
    let id = c.id.as_str();
    let path = std::format!("/api/link/events/command/{id}/2");
    let (before, matched) = web::event_query(&path).unwrap();
    assert_eq!((before, matched), (Some(2), Some(id)));
    output::encode(&mut body, |out| web::events(out, &p, before, matched)).unwrap();
    assert_eq!(body.as_str().matches(id).count(), 1);
    assert!(body.as_str().ends_with("\"nextBefore\":null}"));
    for bad in [
        "0",
        "+1",
        "command/",
        "command/x/",
        "command/<x>",
        "command/x/1/2",
    ] {
        assert_eq!(
            web::event_query(&std::format!("/api/link/events/{bad}")),
            Err(400)
        );
    }
}

#[cfg(all(feature = "web", feature = "mqtt"))]
#[test]
fn web_and_delayed_mqtt_traces_outlive_the_eight_command_slots() {
    let mut p = Policy::new();
    p.link = active();
    let mut first = FixedStr::<40>::new();
    for i in 1..=10u16 {
        let now = u32::from(i) * 2000;
        let c = p
            .history
            .enqueue(now, p.link, Command::new(p.link.identity, now, 52))
            .unwrap();
        if i == 1 {
            first = c.id;
        }
        p.event(
            now,
            GatewayEvent::Sent {
                seq: i,
                retry: false,
            },
        );
        p.event(
            now + 4,
            GatewayEvent::Completed {
                seq: i,
                status: gienah_service::panel_link::Status::Applied,
                value: Some(52),
            },
        );
    }
    assert!(p.history.find(first.as_str()).is_none());
    let mut body = FixedStr::<896>::new();
    output::encode(&mut body, |out| {
        web::events(out, &p, None, Some(first.as_str()))
    })
    .unwrap();
    assert_eq!(body.as_str().matches(first.as_str()).count(), 2);
    let oldest = p.log.pending().unwrap();
    output::encode(&mut body, |out| output::event(out, oldest, false)).unwrap();
    assert!(body.as_str().contains(first.as_str()));
}

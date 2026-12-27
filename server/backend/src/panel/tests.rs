use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const DEVICE: &str = "esp8266-001";
const CLIENT: &str = "esp8266-001-0000002a";

struct Publisher {
    fail: bool,
    sent: AtomicUsize,
}

impl Publisher {
    fn new(fail: bool) -> Self {
        Self {
            fail,
            sent: AtomicUsize::new(0),
        }
    }
}

impl CommandPublisher for Publisher {
    fn publish_command(&self, _topic: &str, _payload: Bytes) -> Result<(), ApiError> {
        unreachable!("paired commands use their guarded publisher")
    }

    fn publish_panel_command(
        &self,
        device: &str,
        connection: u64,
        id: &str,
        payload: Bytes,
    ) -> Result<(), ApiError> {
        assert_eq!(device, DEVICE);
        assert_eq!(id.len(), 36);
        assert_ne!(connection, 0);
        let wire: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(wire["commandId"], id);
        assert_eq!(wire["gatewayBoot"], 42);
        if self.fail {
            Err(ApiError::Conflict("MQTT queue unavailable".into()))
        } else {
            self.sent.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
    }
}

fn report(service: &PanelService, conn: u64, tick: u32) {
    let sample = json!({
        "deviceId":DEVICE,"gatewayBoot":42,"panelBoot":76,"session":3,
        "gatewayTick":tick,"online":true,"sampleAgeMs":12,
        "sample":{"brightness":57,"lightPct":null,"watchdog":true,"tasks":7,"tickMs":tick,
            "heapUsed":5136,"heapTotal":16384,"mcuCentiC":3013,"mpuCentiC":null,
            "accelMg":null,"gyroMdps":null,"mode":4,"lights":129,"buzzer":false,"knob":false}
    });
    service.ingest(
        DEVICE,
        PanelTopic::Telemetry,
        conn,
        &serde_json::to_vec(&sample).unwrap(),
    );
}

#[test]
fn restarting_with_a_pending_command_never_replays_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("panel.sqlite");
    let service = PanelService::open(Some(&db)).unwrap();
    service.connected(CLIENT, 1);
    report(&service, 1, 100);
    let publisher = Publisher::new(false);
    let old = service.submit(&publisher, DEVICE, 66, None).unwrap();
    assert!(matches!(
        service.submit(&publisher, DEVICE, 77, None),
        Err(ApiError::Conflict(_))
    ));
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 1);

    drop(service);
    let service = PanelService::open(Some(&db)).unwrap();
    let view = service.snapshot(DEVICE).unwrap();
    assert!(view.stale && !view.online && !view.gateway_online);
    assert_eq!(view.last_command.unwrap().status, CommandStatus::Unknown);
    let history = service.history(DEVICE, &PageQuery::default()).unwrap();
    assert!(!history.items[0].online && history.items[0].sample.is_none());
    assert!(history.items[1].online);
    let events = service.events(DEVICE, &EventQuery::default()).unwrap();
    assert_eq!(events.items[0].event.kind, "COMMAND_UNKNOWN");

    // Reconnect on the same gateway boot but require genuinely new telemetry.
    service.connected(CLIENT, 1);
    report(&service, 1, 100);
    assert!(matches!(
        service.submit(&publisher, DEVICE, 77, None),
        Err(ApiError::Conflict(_))
    ));
    report(&service, 1, 101);
    let late = json!({
        "deviceId":DEVICE,"type":"PANEL_BRIGHTNESS","commandId":old.command_id,
        "gatewayBoot":42,"panelBoot":76,"session":3,"seq":1,
        "status":"APPLIED","success":true,"value":66,"message":"late result"
    });
    service.ingest(
        DEVICE,
        PanelTopic::Ack,
        1,
        &serde_json::to_vec(&late).unwrap(),
    );
    assert_eq!(
        service
            .snapshot(DEVICE)
            .unwrap()
            .last_command
            .unwrap()
            .status,
        CommandStatus::Unknown
    );
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 1);
    let next = service.submit(&publisher, DEVICE, 77, None).unwrap();
    assert_ne!(old.command_id, next.command_id);
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 2);
}

#[test]
fn failed_dispatch_and_recent_crc_events_leave_reliable_diagnostics() {
    let service = PanelService::open(None).unwrap();
    service.connected(CLIENT, 1);
    report(&service, 1, u32::MAX - 2);
    report(&service, 1, 4);
    assert_eq!(service.snapshot(DEVICE).unwrap().gateway_tick, Some(4));
    let publisher = Publisher::new(true);
    for value in [40, 41, 42] {
        assert!(matches!(
            service.submit(&publisher, DEVICE, value, None),
            Err(ApiError::Conflict(_))
        ));
    }
    let commands = service.commands(DEVICE, &PageQuery::default()).unwrap();
    assert_eq!(commands.items.len(), 3);
    assert!(commands
        .items
        .iter()
        .all(|cmd| cmd.status == CommandStatus::Unknown));
    for id in [1, 2, 2, 3] {
        let event = json!({
            "deviceId":DEVICE,"gatewayBoot":42,"panelBoot":76,"session":3,"gatewayTick":5,
            "eventId":id,"source":"gateway","direction":"rx","kind":"CRC","level":"WARN",
            "seq":null,"value":id,"commandId":null
        });
        service.ingest(
            DEVICE,
            PanelTopic::Events,
            1,
            &serde_json::to_vec(&event).unwrap(),
        );
    }
    let events = service
        .events(
            DEVICE,
            &EventQuery {
                kind: Some("CRC".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(events.items.len(), 3);
    let view = service.snapshot(DEVICE).unwrap();
    assert!(view.alarms.iter().any(|a| a.code == "UART_CRC_BURST"));
    assert!(view
        .alarms
        .iter()
        .any(|a| a.code == "COMMAND_UNKNOWN_STREAK"));
}

fn historical_sample(boot: u32, panel: u32, session: u32, tick: u32, value: u8) -> Telemetry {
    Telemetry {
        device_id: DEVICE.into(),
        identity: Identity {
            gateway_boot: boot,
            panel_boot: panel,
            session,
        },
        gateway_tick: tick,
        online: true,
        sample_age_ms: Some(10),
        sample: Some(PanelSample {
            brightness: value,
            light_pct: None,
            watchdog: true,
            tasks: 7,
            tick_ms: tick,
            heap_used: 1000,
            heap_total: 16000,
            mcu_centi_c: Some(3000),
            mpu_centi_c: None,
            accel_mg: Some([100, -300, 0]),
            gyro_mdps: None,
            mode: 4,
            lights: 129,
            buzzer: false,
            knob: false,
        }),
    }
}

#[test]
fn minute_rollups_are_session_scoped_deduplicated_and_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("minute.sqlite");
    let mut store = Store::open(Some(&db)).unwrap();
    let at = DateTime::parse_from_rfc3339("2026-12-26T00:00:10Z")
        .unwrap()
        .with_timezone(&Utc);
    let one = historical_sample(42, 76, 1, 1, 30);
    store.save_telemetry(&one, at, true).unwrap();
    let mut two = historical_sample(42, 76, 1, 2, 50);
    let second = two.sample.as_mut().unwrap();
    second.light_pct = Some(80);
    second.mcu_centi_c = None;
    second.mpu_centi_c = Some(2750);
    second.accel_mg = Some([-200, 100, 8]);
    second.watchdog = false;
    store
        .save_telemetry(&two, at + TimeDelta::seconds(1), true)
        .unwrap();

    // Repeated gateway report of one panel tick stays in raw history only.
    two.gateway_tick = 3;
    store
        .save_telemetry(&two, at + TimeDelta::seconds(2), true)
        .unwrap();
    let mut offline = two.clone();
    offline.gateway_tick = 4;
    offline.online = false;
    offline.sample = None;
    offline.sample_age_ms = None;
    store
        .save_telemetry(&offline, at + TimeDelta::seconds(3), false)
        .unwrap();
    store.gap(&offline, at + TimeDelta::seconds(4)).unwrap();
    assert_eq!(
        store
            .history(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        5
    );

    let mut point = store
        .minute_history(DEVICE, &Default::default())
        .unwrap()
        .items
        .remove(0);
    assert_eq!(point.bucket_start, at - TimeDelta::seconds(10));
    assert_eq!(point.sample_count, 2);
    assert_eq!(point.gap_count, 2);
    assert_eq!(point.first_received_at, at);
    assert_eq!(point.last_received_at, at + TimeDelta::seconds(4));
    assert_eq!(point.watchdog_failures, 1);
    let brightness = point.brightness.take().unwrap();
    assert_eq!(
        (
            brightness.count,
            brightness.min,
            brightness.max,
            brightness.avg
        ),
        (2, 30, 50, 40.0)
    );
    assert_eq!(point.light_pct.unwrap().count, 1);
    assert_eq!(point.mcu_centi_c.unwrap().avg, 3000.0);
    assert_eq!(point.mpu_centi_c.unwrap().avg, 2750.0);
    assert!(point.gyro_mdps.is_none());
    let axes = point.accel_mg.unwrap();
    assert_eq!((axes[0].min, axes[0].max, axes[0].avg), (-200, 100, -50.0));

    // A new minute, and new UART epochs within that minute, are separate.
    let next = at + TimeDelta::minutes(1);
    let later = historical_sample(42, 76, 1, 5, 62);
    store.save_telemetry(&later, next, true).unwrap();
    let reboot = historical_sample(42, 77, 2, 1, 73);
    store
        .save_telemetry(&reboot, next + TimeDelta::seconds(1), true)
        .unwrap();
    let reused = historical_sample(42, 76, 3, 1, 84);
    store
        .save_telemetry(&reused, next + TimeDelta::seconds(2), true)
        .unwrap();
    let mut stale = historical_sample(42, 76, 4, 2, 99);
    stale.sample_age_ms = Some(5000);
    store
        .save_telemetry(&stale, next + TimeDelta::seconds(3), false)
        .unwrap();
    let mut other = reused.clone();
    other.device_id = "esp8266-002".into();
    store.save_telemetry(&other, next, true).unwrap();

    drop(store);
    let mut store = Store::open(Some(&db)).unwrap();
    let page = store
        .minute_history(
            DEVICE,
            &PageQuery {
                limit: Some(1),
                before: None,
            },
        )
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].identity.session, 4);
    assert_eq!(page.items[0].sample_count, 0);
    assert_eq!(page.items[0].gap_count, 1);
    assert!(page.items[0].brightness.is_none());
    let before = page.next_before.expect("older buckets");
    let rest = store
        .minute_history(
            DEVICE,
            &PageQuery {
                limit: Some(120),
                before: Some(before),
            },
        )
        .unwrap();
    let got: Vec<_> = rest
        .items
        .iter()
        .map(|p| {
            (
                p.identity.panel_boot,
                p.identity.session,
                p.brightness.unwrap().avg,
            )
        })
        .collect();
    assert_eq!(
        got,
        vec![(76, 3, 84.0), (77, 2, 73.0), (76, 1, 62.0), (76, 1, 40.0)]
    );
    assert!(rest.next_before.is_none());
    assert_eq!(
        store
            .minute_history("esp8266-002", &Default::default())
            .unwrap()
            .items
            .len(),
        1
    );
    store.prune(next + TimeDelta::hours(25)).unwrap();
    assert!(store
        .history(DEVICE, &Default::default())
        .unwrap()
        .items
        .is_empty());
    assert_eq!(
        store
            .minute_history(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        5
    );
    store.prune(next + TimeDelta::days(31)).unwrap();
    assert!(store
        .minute_history(DEVICE, &Default::default())
        .unwrap()
        .items
        .is_empty());
    assert!(store.latest(DEVICE).unwrap().is_some());
}

#[test]
fn raw_and_minute_observations_share_a_transaction() {
    let mut store = Store::open(None).unwrap();
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_rollup BEFORE INSERT ON panel_minute_history
         BEGIN SELECT RAISE(ABORT,'test failure'); END;",
        )
        .unwrap();
    let t = historical_sample(42, 76, 1, 1, 57);
    let at = Utc::now();
    assert!(store.save_telemetry(&t, at, true).is_err());
    assert!(store.latest(DEVICE).unwrap().is_none());
    assert!(store
        .history(DEVICE, &Default::default())
        .unwrap()
        .items
        .is_empty());
    assert!(store
        .minute_history(DEVICE, &Default::default())
        .unwrap()
        .items
        .is_empty());
    store
        .conn
        .execute_batch("DROP TRIGGER fail_rollup;")
        .unwrap();
    store.save_telemetry(&t, at, true).unwrap();
    assert_eq!(
        store
            .history(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        1
    );
    assert_eq!(
        store
            .minute_history(DEVICE, &Default::default())
            .unwrap()
            .items[0]
            .sample_count,
        1
    );
}

#[test]
fn expected_identity_rejects_stale_page_without_creating_a_command() {
    let service = PanelService::open(None).unwrap();
    let publisher = Publisher::new(false);
    let expected = Identity {
        gateway_boot: 42,
        panel_boot: 76,
        session: 3,
    };
    let conflict = |result: Result<PanelCommand, ApiError>| {
        assert!(
            matches!(result,Err(ApiError::Conflict(message)) if message.contains("面板会话已变化") && message.contains("刷新"))
        );
    };
    conflict(service.submit(&publisher, DEVICE, 57, Some(expected)));
    service.connected(CLIENT, 1);
    report(&service, 1, 100);
    let events_before = service
        .events(DEVICE, &Default::default())
        .unwrap()
        .items
        .len();
    for stale in [
        Identity {
            gateway_boot: 43,
            ..expected
        },
        Identity {
            panel_boot: 77,
            ..expected
        },
        Identity {
            session: 2,
            ..expected
        },
    ] {
        conflict(service.submit(&publisher, DEVICE, 66, Some(stale)));
    }
    assert!(service
        .commands(DEVICE, &Default::default())
        .unwrap()
        .items
        .is_empty());
    assert_eq!(
        service
            .events(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        events_before
    );
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 0);

    // A matched expectation creates exactly one command for the current identity.
    let cmd = service
        .submit(&publisher, DEVICE, 57, Some(expected))
        .unwrap();
    assert_eq!(cmd.identity, expected);
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 1);
    let replacement = historical_sample(42, 77, 4, 101, 57);
    service.ingest(
        DEVICE,
        PanelTopic::Telemetry,
        1,
        &serde_json::to_vec(&replacement).unwrap(),
    );

    let events_before = service
        .events(DEVICE, &Default::default())
        .unwrap()
        .items
        .len();
    conflict(service.submit(&publisher, DEVICE, 66, Some(expected)));
    let commands = service.commands(DEVICE, &Default::default()).unwrap();
    assert_eq!(commands.items.len(), 1);
    assert_eq!(commands.items[0].command_id, cmd.command_id);
    assert_eq!(commands.items[0].status, CommandStatus::Unknown);
    assert_eq!(
        service
            .events(DEVICE, &Default::default())
            .unwrap()
            .items
            .len(),
        events_before
    );
    assert_eq!(publisher.sent.load(Ordering::Relaxed), 1);

    // A matching current identity can be submitted; if the panel changes
    // again after preparation, nothing can enter the broker queue.
    let (prepared, conn, _) = service
        .core
        .lock()
        .prepare(DEVICE, 60, Some(replacement.identity))
        .unwrap();
    let next = historical_sample(42, 76, 5, 102, 57);
    service.ingest(
        DEVICE,
        PanelTopic::Telemetry,
        1,
        &serde_json::to_vec(&next).unwrap(),
    );
    let dispatch = service.dispatch_if_current(DEVICE, conn, &prepared.command_id, || {
        panic!("old session command must not be enqueued");
    });
    assert!(matches!(dispatch,Err(ApiError::Conflict(message)) if message.contains("刷新")));
}

#[test]
fn broker_ownership_does_not_mean_a_fresh_gateway_or_uart() {
    let svc = PanelService::open(None).unwrap();
    svc.connected(CLIENT, 1);
    report(&svc, 1, 100);
    let first = svc.snapshot(DEVICE).unwrap();
    assert!(first.online && first.gateway_online);
    assert_eq!(first.uart_online, Some(true));
    assert!(first.gateway_report_age_ms.unwrap() < u64::from(FRESH_MS));

    let stale = Instant::now() - Duration::from_secs(6);
    svc.core
        .lock()
        .connections
        .get_mut(DEVICE)
        .unwrap()
        .last_telemetry = Some(stale);
    svc.maintain();
    let timed_out = svc.snapshot(DEVICE).unwrap();
    assert!(!timed_out.online && timed_out.gateway_online);
    assert_eq!(timed_out.uart_online, Some(true)); // Last report, not permission to control.
    assert!(timed_out.gateway_report_age_ms.unwrap() >= 6000);
    assert_eq!(timed_out.alarms[0].code, "GATEWAY_REPORT_STALE");

    let offline = json!({"deviceId": DEVICE, "gatewayBoot":42, "panelBoot":76,
        "session":3, "gatewayTick":110, "online":false, "sample":null, "sampleAgeMs":null});
    svc.ingest(
        DEVICE,
        PanelTopic::Telemetry,
        1,
        &serde_json::to_vec(&offline).unwrap(),
    );
    let disconnected = svc.snapshot(DEVICE).unwrap();
    assert_eq!(disconnected.uart_online, Some(false));
    assert_eq!(disconnected.alarms[0].code, "PANEL_UNREACHABLE");

    svc.disconnected(CLIENT, 1);
    svc.connected(CLIENT, 2);
    let pending = svc.snapshot(DEVICE).unwrap();
    assert_eq!(pending.gateway_report_age_ms, None);
    assert_eq!(pending.uart_online, None);
    assert_eq!(pending.alarms[0].code, "GATEWAY_REPORT_PENDING");
    report(&svc, 2, 120);
    assert!(svc.snapshot(DEVICE).unwrap().online);
}

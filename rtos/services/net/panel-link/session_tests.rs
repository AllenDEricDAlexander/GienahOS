use super::*;

fn panel() -> Session {
    Session::new(
        Role::Panel {
            sample: || Sample {
                brightness: 58,
                light: Some(0),
                ..Default::default()
            },
            set: Some,
        },
        7,
    )
}

fn tx(event: Event) -> Frame {
    match event {
        Event::Tx(f) => f,
        other => panic!("expected frame, got {other:?}"),
    }
}

fn pair(g: &mut Session, p: &mut Session, t: u32) -> [Frame; 4] {
    let hello = tx(g.poll(t));
    assert_eq!(hello.kind, HELLO);
    let offer = tx(p.receive(t, &hello));
    assert_eq!(offer.kind, HELLO_ACK);
    assert!(!g.online(t));
    let ping = tx(g.receive(t, &offer));
    assert_eq!(ping.kind, PING);
    let sample = tx(p.receive(t, &ping));
    assert_eq!(sample.kind, SAMPLE);
    assert_eq!(g.receive(t, &sample), Event::None);
    assert!(p.online(t) && g.online(t));
    assert_eq!(p.epoch(), g.epoch());
    [hello, offer, ping, sample]
}

#[test]
fn sample_roundtrip_distinguishes_absent_zero_and_signed_values() {
    let s = Sample {
        light: Some(0),
        motion_temp: Some(-100),
        accel_mg: Some([50, -1, 0]),
        gyro_mdps: Some([i32::MAX, 0, i32::MIN + 1]),
        ..Default::default()
    };
    let mut buf = s.encode();
    assert_eq!(Sample::decode(&buf), Some(s));
    assert_eq!(Sample::decode(&buf[1..]), None);
    buf[0] = 101;
    assert_eq!(Sample::decode(&buf), None);
}

#[test]
fn missing_reverse_wire_never_establishes_session() {
    let mut p = panel();
    let mut g = Session::new(Role::Gateway, 9);
    for t in (0..5000).step_by(500) {
        let hello = tx(g.poll(t));
        assert_eq!(tx(p.receive(t, &hello)).kind, HELLO_ACK);
        assert!(!g.online(t) && !p.online(t));
        assert!(g.latest(t).is_none());
    }
}

#[test]
fn old_hello_ping_and_control_do_not_reactivate_a_retired_peer() {
    let mut p = panel();
    let mut g = Session::new(Role::Gateway, 9);
    let [hello, _, ping, old] = pair(&mut g, &mut p, 0);
    let set = tx(g.set_brightness(1, 1, 35));
    let ack = tx(p.receive(1, &set));
    g.receive(1, &ack);
    p.poll(2100);
    let mut next = Session::new(Role::Gateway, 10);
    pair(&mut next, &mut p, 2100);
    p.poll(4200);
    tx(p.receive(4201, &hello));
    assert_eq!(p.receive(4202, &ping), Event::None);
    assert_eq!(p.receive(4203, &set), Event::None);
    assert!(!p.online(4204));
    assert_eq!(p.counters.applied, 1);
    pair(&mut next, &mut p, 4300);
    assert_eq!(next.receive(4301, &old), Event::None);
    assert_eq!(next.counters.samples, 2);
}

#[test]
fn command_wrap_renews_epoch_and_rejects_a_previous_result() {
    let mut p = panel();
    let mut g = Session::new(Role::Gateway, 9);
    let [_, old_offer, _, _] = pair(&mut g, &mut p, 0);
    let first = tx(g.set_brightness(1, 1, 29));
    let old_ack = tx(p.receive(1, &first));
    g.receive(1, &old_ack);
    let last = tx(g.set_brightness(2, u16::MAX, 20));
    g.receive(2, &tx(p.receive(2, &last)));
    let prior = g.epoch();
    let hello = tx(g.poll(3));
    assert_eq!(g.receive(3, &old_offer), Event::None);
    let ping = tx(g.receive(3, &tx(p.receive(3, &hello))));
    g.receive(3, &tx(p.receive(3, &ping)));
    assert_ne!(g.epoch(), prior);
    let request = tx(g.set_brightness(4, 1, 29));
    assert_eq!(p.receive(4, &first), Event::None);
    assert_eq!(g.receive(4, &old_ack), Event::None);
    assert_eq!(
        g.receive(4, &tx(p.receive(4, &request))),
        Event::Completed {
            seq: 1,
            status: Status::Applied,
            value: Some(29)
        }
    );
    assert_eq!(p.counters.applied, 3);
}

#[test]
fn heartbeat_wrap_rekeys_and_timestamp_wrap_preserves_deadlines() {
    let mut p = panel();
    let mut g = Session::new(Role::Gateway, 9);
    let start = u32::MAX - 200;
    pair(&mut g, &mut p, start);
    let prior = g.epoch();
    g.periodic_seq = u16::MAX;
    pair(&mut g, &mut p, start + 1);
    assert_ne!(g.epoch(), prior);
    let req = tx(g.set_brightness(start + 2, 3, 80));
    assert_eq!(g.poll(100), Event::None);
    assert_eq!(tx(g.poll(160)), req);
    assert!(g.latest(165).is_some());
    assert!(g.latest(1900).is_none());
    assert_eq!(
        g.poll(1900),
        Event::Completed {
            seq: 3,
            status: Status::Timeout,
            value: None
        }
    );
    assert_eq!(g.counters.timeouts, 1);
}

#[test]
fn a_conflicting_duplicate_cannot_change_the_cached_reply() {
    let mut p = panel();
    let mut g = Session::new(Role::Gateway, 9);
    pair(&mut g, &mut p, 20);
    let req = tx(g.set_brightness(21, 2, 60));
    let ack = tx(p.receive(22, &req));
    let collision = tx(g.send(SET_BRIGHTNESS, 2, &[99]));
    assert_eq!(
        tx(p.receive(23, &collision)).payload()[0],
        Status::Conflict as u8
    );
    assert_eq!(tx(p.receive(24, &req)), ack);
    assert_eq!(p.counters.applied, 1);
    assert_eq!(p.counters.duplicates, 1);
    let Event::Completed { status, value, .. } = g.receive(25, &ack) else {
        panic!()
    };
    assert_eq!((status, value), (Status::Applied, Some(60)));
    assert_eq!(g.counters.last_rtt_ms, Some(4));
}

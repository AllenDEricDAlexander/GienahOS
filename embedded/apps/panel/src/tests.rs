extern crate std;

use super::*;
use std::string::String;

fn command(panel: &Panel, args: &str) -> String {
    let mut out = String::new();
    panel.command(args, &mut out);
    out
}

fn status(panel: &Panel) -> Status {
    panel.with_state(|state| state.status)
}

fn drive(panel: &Panel, now: u32) -> (bool, bool) {
    let mut output = None;
    panel.drive(now, |led, beep| {
        assert!(port::interrupts_enabled());
        assert!(output.replace((led, beep)).is_none());
    });
    output.unwrap()
}

fn arm(panel: &Panel, now: u32) {
    panel.sample(now, 0);
    panel.sample(now.wrapping_add(25), 0);
}

fn press(panel: &Panel, now: u32, keys: u8) {
    panel.sample(now, keys);
    panel.sample(now.wrapping_add(25), keys);
    panel.sample(now.wrapping_add(30), 0);
    panel.sample(now.wrapping_add(55), 0);
}

#[test]
fn ordinary_modes_cycle_in_both_directions() {
    let panel = Panel::new();
    arm(&panel, 0);
    assert_eq!(status(&panel).mode, Mode::Slow);
    for (i, mode) in [Mode::Fast, Mode::Double, Mode::On, Mode::Slow]
        .into_iter()
        .enumerate()
    {
        press(&panel, 30 + i as u32 * 60, KEY0);
        assert_eq!(status(&panel).mode, mode);
    }
    for (i, mode) in [Mode::On, Mode::Double, Mode::Fast, Mode::Slow]
        .into_iter()
        .enumerate()
    {
        press(&panel, 270 + i as u32 * 60, KEY1);
        assert_eq!(status(&panel).mode, mode);
    }
    let status = status(&panel);
    assert_eq!(status.keys, [4, 4, 0, 0]);
    assert_eq!(status.events, 8);
    assert_eq!(status.switches, 8);
}

#[test]
fn debounce_requires_stable_release_at_boot_and_later() {
    let panel = Panel::new();
    let start = u32::MAX - 10;
    panel.sample(start, KEY2);
    panel.sample(start.wrapping_add(24), KEY2);
    assert_eq!(panel.pressed(), 0);
    panel.sample(start.wrapping_add(25), KEY2);
    assert_eq!(panel.pressed(), KEY2);
    panel.sample(start.wrapping_add(1000), KEY2);
    assert_eq!(status(&panel).mode, Mode::Slow);
    assert_eq!(status(&panel).events, 0);

    // A bounce shorter than 25 ms does not arm a held key.
    panel.sample(1000, 0);
    panel.sample(1020, KEY2);
    panel.sample(1050, KEY2);
    assert_eq!(status(&panel).events, 0);
    panel.sample(1060, 0);
    panel.sample(1085, 0);
    assert_eq!(panel.pressed(), 0);

    // An unstable press and then release are ignored until the new candidate
    // has stayed stable for the whole interval.
    panel.sample(1090, KEY2);
    panel.sample(1100, 0);
    panel.sample(1110, KEY2);
    panel.sample(1134, KEY2);
    assert_eq!(status(&panel).mode, Mode::Slow);
    panel.sample(1135, KEY2);
    assert_eq!(status(&panel).mode, Mode::Sos);
    panel.sample(5000, KEY2);
    assert_eq!(status(&panel).events, 1);
    assert_eq!(status(&panel).switches, 1);
}

#[test]
fn each_key_has_independent_debounce_and_mute_has_priority() {
    let panel = Panel::new();
    arm(&panel, 0);
    // Bouncing KEY1 cannot delay a stable KEY0 press.
    panel.sample(30, KEY0 | KEY1);
    panel.sample(45, KEY0);
    panel.sample(55, KEY0 | KEY1);
    let expected = if cfg!(feature = "panel-link") {
        Mode::Slow
    } else {
        Mode::Fast
    };
    assert_eq!(status(&panel).mode, expected);
    assert_eq!(panel.pressed(), KEY0);
    panel.sample(60, 0);
    panel.sample(85, 0);
    assert_eq!(status(&panel).mode, Mode::Fast);
    press(&panel, 90, KEY0 | KEY1 | KEY2 | KEY_UP);
    assert_eq!(status(&panel).mode, Mode::Off);
    assert_eq!(drive(&panel, 150), (false, false));
    assert_eq!(status(&panel).keys, [2, 1, 1, 1]);
    press(&panel, 155, KEY_UP);
    assert_eq!(status(&panel).mode, Mode::Fast);
    assert_eq!(drive(&panel, 215), (true, false));
}

#[test]
fn alarm_toggle_and_every_escape_route_stop_buzzer() {
    let panel = Panel::new();
    arm(&panel, 0);
    command(&panel, "double");
    press(&panel, 30, KEY2);
    assert_eq!(drive(&panel, 90), (true, true));
    press(&panel, 95, KEY2);
    assert_eq!(status(&panel).mode, Mode::Double);
    assert_eq!(drive(&panel, 155), (true, false));

    for (i, (key, expected)) in [(KEY0, Mode::On), (KEY1, Mode::Double), (KEY_UP, Mode::Off)]
        .into_iter()
        .enumerate()
    {
        let now = 160 + i as u32 * 70;
        command(&panel, "sos");
        assert_eq!(drive(&panel, now), (true, true));
        press(&panel, now + 5, key);
        assert_eq!(status(&panel).mode, expected);
        assert_eq!(drive(&panel, now + 65), (expected != Mode::Off, false));
    }
    press(&panel, 370, KEY_UP);
    assert_eq!(status(&panel).mode, Mode::Double);
    assert_eq!(drive(&panel, 430), (true, false));
    command(&panel, "sos");
    assert_eq!(drive(&panel, 435), (true, true));
    command(&panel, "off");
    assert_eq!(drive(&panel, 440), (false, false));
    assert_eq!(drive(&panel, 1440), (false, false));
}

#[test]
fn flashes_use_absolute_phase_and_skip_missed_edges_across_tick_wrap() {
    let panel = Panel::new();
    let start = u32::MAX - 10;
    assert_eq!(drive(&panel, start), (true, false));
    assert_eq!(drive(&panel, start.wrapping_add(499)), (true, false));
    assert_eq!(drive(&panel, start.wrapping_add(500)), (false, false));
    assert_eq!(drive(&panel, start.wrapping_add(2500)), (false, false));
    assert_eq!(drive(&panel, start.wrapping_add(3000)), (true, false));
    assert_eq!(status(&panel).led_edges, 3);

    command(&panel, "fast");
    let start = 3100;
    for (elapsed, expected) in [(0, true), (199, true), (200, false), (400, true)] {
        assert_eq!(drive(&panel, start + elapsed), (expected, false));
    }
    command(&panel, "double");
    let start = 3600;
    for (elapsed, expected) in [
        (0, true),
        (99, true),
        (100, false),
        (199, false),
        (200, true),
        (299, true),
        (300, false),
        (999, false),
        (1000, true),
    ] {
        assert_eq!(drive(&panel, start + elapsed), (expected, false));
    }
    assert_eq!(status(&panel).beep_edges, 0);
}

#[test]
fn sos_uses_three_short_three_long_three_short_with_identical_levels() {
    let panel = Panel::new();
    command(&panel, "sos");
    let start = u32::MAX - 100;
    let durations = [
        150, 150, 150, 150, 150, 300, 450, 150, 450, 150, 450, 300, 150, 150, 150, 150, 150, 1000,
    ];
    let mut elapsed = 0;
    for (index, duration) in durations.into_iter().enumerate() {
        let on = index % 2 == 0;
        assert_eq!(drive(&panel, start.wrapping_add(elapsed)), (on, on));
        elapsed += duration;
        assert_eq!(drive(&panel, start.wrapping_add(elapsed - 1)), (on, on));
    }
    assert_eq!(status(&panel).led_edges, 18);
    assert_eq!(status(&panel).beep_edges, 18);
    assert_eq!(drive(&panel, start.wrapping_add(elapsed)), (true, true));
    // First drive after a stall lands directly in an off-phase gap.
    assert_eq!(
        drive(&panel, start.wrapping_add(elapsed * 3 + 150)),
        (false, false)
    );
    assert_eq!(status(&panel).beep_edges, 20);
}

#[test]
fn shell_validation_is_idempotent_and_reports_actual_output_counters() {
    let panel = Panel::new();
    assert_eq!(command(&panel, " sos "), "mode=SOS\n");
    assert_eq!(drive(&panel, 10), (true, true));
    assert_eq!(command(&panel, "sos"), "mode=SOS\n");
    assert_eq!(drive(&panel, 160), (false, false));
    assert_eq!(status(&panel).switches, 1);
    let text = command(&panel, "status");
    assert!(text.starts_with(
        "mode=SOS led=off beep=off pressed=0x0 events=0 switches=1 led_edges=2 beep_edges=2"
    ));
    assert_eq!(text, command(&panel, ""));
    assert!(command(&panel, "sos extra").starts_with("Usage: panel"));
    assert_eq!(status(&panel).mode, Mode::Sos);
    assert_eq!(command(&panel, "next"), "mode=FAST\n");
    assert_eq!(command(&panel, "prev"), "mode=SLOW\n");
    assert_eq!(status(&panel).switches, 3);
}

#[test]
fn output_callback_can_read_panel_status_without_holding_a_state_lock() {
    let panel = Panel::new();
    panel.drive(0, |led, beep| {
        assert!(port::interrupts_enabled());
        assert_eq!((led, beep), (true, false));
        assert_eq!(panel.pressed(), 0);
        assert!(command(&panel, "status").starts_with("mode=SLOW led=off beep=off"));
    });
    assert!(command(&panel, "status").starts_with("mode=SLOW led=on beep=off"));
}

#[test]
fn daily_alarm_times_out_across_wrap_and_dismissal_restores_the_prior_mode() {
    let p = Panel::new();
    let mut output = (false, false);
    p.with_state(|s| s.select(Mode::On));
    let start = u32::MAX - 60;
    p.ring(start);
    for (delta, expected) in [
        (0, (true, true)),
        (110, (false, false)),
        (235, (true, true)),
        (20_000, (true, false)),
    ] {
        p.drive(start.wrapping_add(delta), |a, b| output = (a, b));
        assert_eq!(output, expected);
    }
    assert!(!p.signals().1);
    p.ring(22000);
    p.sample(22001, 0);
    p.sample(22027, 0);
    p.sample(22030, KEY_UP);
    p.sample(22060, KEY_UP);
    p.drive(22061, |a, b| output = (a, b));
    assert_eq!(output, (true, false));
    assert!(!p.signals().1);
}

#[cfg(feature = "panel-link")]
#[test]
fn page_holds_are_once_only_and_cancel_on_emergency() {
    let panel = Panel::new();
    let start = u32::MAX - 100;
    let t = |offset| start.wrapping_add(offset);
    arm(&panel, t(0));
    panel.sample(t(30), KEY0);
    panel.sample(t(55), KEY0);
    panel.sample(t(654), KEY0);
    assert_eq!(panel.take_page_turn(), None);
    panel.sample(t(655), KEY0);
    assert_eq!(panel.take_page_turn(), Some(true));
    panel.sample(t(1600), KEY0);
    assert_eq!(panel.take_page_turn(), None);
    panel.sample(t(1610), 0);
    panel.sample(t(1635), 0);
    assert_eq!(status(&panel).mode, Mode::Slow);

    panel.sample(t(1650), KEY1);
    panel.sample(t(1675), KEY1);
    panel.sample(t(2275), KEY1);
    assert_eq!(panel.take_page_turn(), Some(false));
    panel.sample(t(2280), 0);
    panel.sample(t(2305), 0);

    panel.sample(t(2330), KEY0);
    panel.sample(t(2355), KEY0);
    panel.sample(t(2370), KEY0 | KEY2);
    panel.sample(t(2395), KEY0 | KEY2);
    assert_eq!(status(&panel).mode, Mode::Sos);
    panel.sample(t(3000), KEY0);
    assert_eq!(panel.take_page_turn(), None);
    panel.sample(t(3005), 0);
    panel.sample(t(3030), 0);
    assert_eq!(status(&panel).mode, Mode::Sos);
    press(&panel, t(3040), KEY_UP);
    assert_eq!(status(&panel).mode, Mode::Off);
}

#[test]
fn short_chime_pulses_buzzer_for_90ms_and_respects_mute() {
    let p = Panel::new();
    let mut out = (false, false);
    p.drive(100, |a, b| out = (a, b));
    assert!(!out.1);

    p.beep_short(120);
    p.drive(125, |a, b| out = (a, b));
    assert!(out.1);
    p.drive(209, |a, b| out = (a, b));
    assert!(out.1);
    p.drive(210, |a, b| out = (a, b));
    assert!(!out.1);

    // Muted panel ignores short recognition chimes.
    p.mute();
    p.beep_short(300);
    p.drive(310, |a, b| out = (a, b));
    assert_eq!(out, (false, false));
}

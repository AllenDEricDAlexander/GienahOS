//! Panel peripheral task. Samples inputs, advances calendar/lighting and
//! translates user events. Neither the view nor the signal tasks do any bus I/O.
mod commands;
mod lights;
pub(crate) mod preferences;
mod remote;
mod touch;
pub use lights::LightOutputs;
pub use touch::{TouchSample, TouchScreen};

use crate::{
    inputs::{CpuTemperature, ExtraInputs, Pa1Mode},
    rtc::{Clock, ClockBackend},
    sensing::{storage, Sensors},
    Panel,
};
use gienah_os_core::{
    cell::SyncCell, device::DeviceHandle, hal::HalError, periodic::PeriodicTask, watchdog,
};
use gienah_service::tft::monitor::{
    hit_test_with_vision, Action, BrightnessStore, Controls, DateTime, InputMode, Page, Theme,
};
use lights::Lights;
use preferences::{BrightnessStorage, Preferences};
use remote::{Key, Remote};
use touch::{Calibration, Gesture, Mapping, Press};

#[derive(Default, Clone, Copy)]
struct TouchDiagnostics {
    points: u32,
    noise: u32,
    saturated: u32,
    last_fault: Option<[u16; 4]>,
    nav_holds: u32,
}

pub struct Ports<B, I, T, L> {
    pub clock: B,
    pub inputs: I,
    pub touch: T,
    pub lights: L,
}

pub struct PeripheralTask<B: ClockBackend, I, T, L> {
    panel: &'static Panel,
    sensors: &'static Sensors,
    accepts_touch: fn(Page, Option<u8>) -> Option<bool>,
    runtime: SyncCell<Option<Runtime<B, I, T, L>>>,
}

struct Runtime<B: ClockBackend, I, T, L> {
    clock: Clock<B>,
    inputs: I,
    touch: T,
    output: L,
    lights: Lights,
    view: Controls,
    mapping: Mapping,
    calibration: Option<Calibration>,
    calibration_source: &'static str,
    loading: u8,
    loading_preferences: u8,
    saving: Option<storage::IncrementalSave>,
    pending_touch_save: Option<[(u16, u16); 4]>,
    brightness_storage: BrightnessStorage,
    press: Press,
    last_raw: Option<(u16, u16)>,
    last_pixel: Option<(u16, u16)>,
    taps: u32,
    touch_diagnostics: TouchDiagnostics,
    remote: Remote,
    pot_raw: Option<u16>,
    cpu: Option<CpuTemperature>,
    cap_run: u8,
    cap_events: u32,
    pa1_error: Option<HalError>,
    last_pot: Option<u32>,
    last_cpu: Option<u32>,
    last_clock: Option<u32>,
    bus: DeviceHandle,
    heartbeat: Option<watchdog::Client>,
}

fn due(last: &mut Option<u32>, now: u32, ms: u32) -> bool {
    if last.is_some_and(|t| now.wrapping_sub(t) < ms) {
        return false;
    }
    *last = Some(now);
    true
}

fn display_time(t: crate::rtc::DateTime) -> DateTime {
    DateTime {
        year: t.year,
        month: t.month,
        day: t.day,
        weekday: t.weekday(),
        hour: t.hour,
        minute: t.minute,
        second: t.second,
    }
}
fn civil_time(t: DateTime) -> crate::rtc::DateTime {
    crate::rtc::DateTime {
        year: t.year,
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
        second: t.second,
    }
}

fn next(page: Page, forward: bool) -> Page {
    match (page, forward) {
        (Page::EditClock, _) => Page::Clock,
        (Page::Clock, true) if cfg!(feature = "panel-link") => Page::Communication,
        (Page::Communication, true) if cfg!(feature = "panel-link") => Page::Vision,
        (Page::Vision, true) => Page::Overview,
        (Page::Overview, false) if cfg!(feature = "panel-link") => Page::Vision,
        (Page::Vision, false) => Page::Communication,
        (Page::Clock, true) | (Page::Lights, false) | (Page::Communication, true) => Page::Overview,
        (Page::Overview, true) | (Page::Clock, false) => Page::Lights,
        (Page::Lights, true) | (Page::Overview, false) | (Page::Communication, false) => {
            Page::Clock
        }
    }
}

impl<B: ClockBackend, I: ExtraInputs, T: TouchScreen, L: LightOutputs> PeripheralTask<B, I, T, L> {
    pub const fn new(
        panel: &'static Panel,
        sensors: &'static Sensors,
        accepts_touch: fn(Page, Option<u8>) -> Option<bool>,
    ) -> Self {
        Self {
            panel,
            sensors,
            accepts_touch,
            runtime: SyncCell::new(None),
        }
    }

    pub fn attach(
        &self,
        ports: Ports<B, I, T, L>,
        bus: DeviceHandle,
        heartbeat: Option<watchdog::Client>,
    ) {
        let view = Controls {
            mode: Preferences::DEFAULT.mode,
            brightness: Preferences::DEFAULT.brightness,
            running: Preferences::DEFAULT.running,
            ..Controls::EMPTY
        };
        let mut clock = Clock::new(ports.clock);
        clock.set_alarm(7, 0, false);
        let mut press = Press::default();
        press.inhibit();
        self.runtime
            .try_with(|slot| {
                assert!(slot.is_none());
                *slot = Some(Runtime {
                    clock,
                    inputs: ports.inputs,
                    touch: ports.touch,
                    output: ports.lights,
                    lights: Lights::new(),
                    view,
                    mapping: Mapping::fit(T::DEFAULT_POINTS).expect("panel touch geometry"),
                    calibration: None,
                    calibration_source: "default",
                    loading: 3,
                    loading_preferences: 3,
                    saving: None,
                    pending_touch_save: None,
                    brightness_storage: BrightnessStorage::default(),
                    press,
                    last_raw: None,
                    last_pixel: None,
                    taps: 0,
                    touch_diagnostics: TouchDiagnostics::default(),
                    remote: Remote::default(),
                    pot_raw: None,
                    cpu: None,
                    cap_run: 0,
                    cap_events: 0,
                    pa1_error: None,
                    last_pot: None,
                    last_cpu: None,
                    last_clock: None,
                    bus,
                    heartbeat,
                });
            })
            .expect("peripherals already active");
    }

    pub fn pulse_vision_match(&self, now: u32) {
        let _ = self.runtime.try_with(|slot| {
            if let Some(rt) = slot.as_mut() {
                rt.lights.pulse_match(now);
            }
        });
    }
}

impl<B: ClockBackend, I: ExtraInputs, T: TouchScreen, L: LightOutputs> Runtime<B, I, T, L> {
    fn refresh_clock(&mut self) {
        let status = self.clock.snapshot();
        self.view.datetime = status.time.map(display_time);
        self.view.alarm = status.alarm.map(|a| (a.hour, a.minute));
        self.view.alarm_enabled = status.alarm.is_some_and(|a| a.enabled);
    }

    fn apply(&mut self, action: Action, now: u32, panel: &Panel, sensors: &Sensors) {
        match action {
            Action::SilenceAlarm => panel.dismiss_alarm(),
            Action::Page(page) => {
                self.press.inhibit();
                self.view.edit_time = None;
                self.view.page = page;
            }
            Action::EditClock => {
                // An unset clock stays unset until the user explicitly saves.
                let initial = self.clock.snapshot().time.unwrap_or(crate::rtc::DateTime {
                    year: 2026,
                    month: 1,
                    day: 1,
                    hour: 0,
                    minute: 0,
                    second: 0,
                });
                self.view.edit_time = Some(display_time(initial));
                self.view.page = Page::EditClock;
            }
            Action::AdjustClock(field, by) => {
                if let Some(t) = self.view.edit_time {
                    self.view.edit_time = Some(display_time(civil_time(t).adjust(field, by)));
                }
            }
            Action::SaveClock | Action::CancelClock => {
                if action == Action::SaveClock {
                    if let Some(t) = self.view.edit_time {
                        if self.clock.set_time(now, civil_time(t)).is_err() {
                            return;
                        }
                        self.refresh_clock();
                    }
                }
                self.view.edit_time = None;
                self.view.page = Page::Clock;
            }
            Action::SetMode(mode) => {
                self.view.mode = mode;
                self.view.running = true;
            }
            Action::AdjustBrightness(amount) => {
                let value = self.view.brightness.saturating_add_signed(amount).min(100);
                let _ = self.manual_brightness(value, now);
            }
            Action::ToggleRun => self.view.running = !self.view.running,
            Action::ToggleKnob => {
                if self.inputs.pa1_mode() == Pa1Mode::Potentiometer {
                    self.view.knob_linked = !self.view.knob_linked;
                    if self.view.knob_linked {
                        self.brightness_storage.cancel_pending();
                        if let Some(pct) = self.view.potentiometer {
                            self.view.brightness = pct;
                        }
                    } else {
                        self.brightness_storage.changed(self.view.brightness, now);
                    }
                }
            }
            Action::SetTheme(theme) => {
                sensors.set_theme(match theme {
                    Theme::Auto => None,
                    Theme::Dark => Some(true),
                    Theme::Light => Some(false),
                });
            }
            Action::StartCalibration
                if self.saving.is_some() || self.pending_touch_save.is_some() => {}
            Action::StartCalibration => {
                self.press.inhibit();
                self.calibration = Some(Calibration::started(now));
            }
            Action::AdjustAlarmHour(_) | Action::AdjustAlarmMinute(_) | Action::ToggleAlarm => {
                let (mut h, mut m) = self.view.alarm.unwrap_or((7, 0));
                let mut enabled = self.view.alarm_enabled;
                match action {
                    Action::AdjustAlarmHour(n) => {
                        h = (i16::from(h) + i16::from(n)).rem_euclid(24) as u8
                    }
                    Action::AdjustAlarmMinute(n) => {
                        m = (i16::from(m) + i16::from(n)).rem_euclid(60) as u8
                    }
                    _ => enabled = !enabled,
                }
                self.clock.set_alarm(h, m, enabled);
                if !enabled {
                    panel.dismiss_alarm();
                }
                self.refresh_clock();
            }
            Action::VisionToggleRun => {
                panel.record_vision_intent(crate::VisionIntent::ToggleRun);
            }
            Action::VisionEnrollNext => {
                panel.record_vision_intent(crate::VisionIntent::EnrollNext);
            }
        }
    }

    fn scan_touch(&mut self, now: u32, accepts: Option<bool>, panel: &Panel, sensors: &Sensors) {
        if self
            .calibration
            .is_some_and(|c| now.wrapping_sub(c.last) > 45_000)
        {
            self.calibration = None;
            self.press.inhibit();
        }
        match accepts {
            None => return, // display transaction in progress
            Some(false) => {
                self.press.inhibit();
                return;
            }
            Some(true) => {}
        }
        let sample = self.touch.sample();
        let diag = &mut self.touch_diagnostics;
        match sample {
            TouchSample::Up => {}
            TouchSample::Noise => diag.noise = diag.noise.wrapping_add(1),
            TouchSample::Down(..) => diag.points = diag.points.wrapping_add(1),
            TouchSample::SaturatedX(c) => {
                diag.saturated = diag.saturated.wrapping_add(1);
                diag.last_fault = Some([c.x, c.y, c.z1, c.z2]);
            }
        }
        let gesture = self
            .press
            .sample(sample, now, &self.mapping, self.calibration.is_some());
        if self.press.limited_contact() {
            self.view.touch_limited = true;
        }
        let raw = match gesture {
            None => return,
            Some(Gesture::Navigate(page)) => {
                // A single axis cannot confirm alarm, edit or calibration actions.
                if self.view.page != Page::EditClock && !panel.signals().1 {
                    diag.nav_holds = diag.nav_holds.wrapping_add(1);
                    self.apply(Action::Page(page), now, panel, sensors);
                }
                return;
            }
            Some(Gesture::Point(x, y)) => (x, y),
        };
        self.view.touch_limited = false;
        self.last_raw = Some(raw);
        self.taps = self.taps.wrapping_add(1);
        self.last_pixel = self.mapping.position(raw);
        if panel.signals().1 {
            self.apply(Action::SilenceAlarm, now, panel, sensors);
        } else if let Some(c) = &mut self.calibration {
            if c.insert(now, raw) {
                let points = c.points;
                self.calibration = None;
                if let Some(map) = Mapping::fit(points) {
                    self.mapping = map;
                    // Persist only an explicit, complete and valid four-point
                    // calibration. Queue if the shared EEPROM has a writer.
                    self.pending_touch_save = Some(points);
                    self.calibration_source = "saving";
                } else {
                    self.calibration_source = "rejected";
                }
            }
        } else if let Some(action) = self.last_pixel.and_then(|(x, y)| {
            hit_test_with_vision(
                self.view.page,
                x,
                y,
                cfg!(feature = "panel-link"),
                cfg!(feature = "panel-link"),
            )
        }) {
            self.apply(action, now, panel, sensors);
        }
    }

    fn sample_aux(&mut self, now: u32, panel: &Panel) {
        if due(&mut self.last_cpu, now, 1000) {
            self.cpu = self.inputs.read_cpu_temperature().ok().map(|mut reading| {
                if let Some(prev) = self.cpu {
                    reading.centi_c = (prev.centi_c * 3 + reading.centi_c) / 4;
                }
                reading
            });
            self.view.mcu_temp_centi_c = self.cpu.map(|r| r.centi_c);
        }
        match self.inputs.pa1_mode() {
            Pa1Mode::Potentiometer => {
                self.view.input_mode = InputMode::Potentiometer;
                if due(&mut self.last_pot, now, 80) {
                    let sample = self.inputs.read_potentiometer();
                    self.pa1_error = sample.err();
                    self.pot_raw = sample.ok().filter(|v| *v <= 4095);
                    let pct = self
                        .pot_raw
                        .map(|raw| ((u32::from(raw) * 100 + 2047) / 4095) as u8);
                    self.view.potentiometer = pct;
                    if let Some(value) = pct.filter(|_| self.view.knob_linked) {
                        self.view.brightness = value;
                    }
                }
            }
            Pa1Mode::Touch => {
                self.view.input_mode = InputMode::Touch;
                let pressed = self.inputs.read_touch();
                self.pa1_error = pressed.err();
                self.cap_run = if pressed == Ok(true) {
                    (self.cap_run + 1).min(3)
                } else {
                    self.cap_run.saturating_sub(1)
                };
                if self.cap_run == 3 && !self.view.touch_pressed {
                    self.cap_events = self.cap_events.wrapping_add(1);
                    self.view.touch_pressed = true;
                    if panel.signals().1 {
                        panel.dismiss_alarm();
                    } else if self.calibration.is_none() {
                        self.view.edit_time = None;
                        self.press.inhibit();
                        self.view.page = next(self.view.page, true);
                    }
                } else if self.cap_run == 0 {
                    self.view.touch_pressed = false;
                }
            }
            Pa1Mode::Off => self.view.input_mode = InputMode::Off,
        }
    }

    fn process_remote(&mut self, now: u32, panel: &Panel, sensors: &Sensors) {
        let Some(frame) = self.inputs.poll_ir() else {
            return;
        };
        self.view.ir_code = Some((u32::from(frame.address) << 8) | u32::from(frame.command));
        let Some(key) = self.remote.receive(frame) else {
            return;
        };
        if key == Key::Mute {
            panel.mute();
            self.view.mode = 0;
            return;
        }
        if panel.signals().1 {
            panel.dismiss_alarm();
            return;
        }
        if self.calibration.is_some() {
            return;
        }
        let action = match key {
            Key::Next | Key::Prev => Action::Page(next(self.view.page, key == Key::Next)),
            Key::Play => Action::ToggleRun,
            Key::Up => Action::AdjustBrightness(10),
            Key::Down => Action::AdjustBrightness(-10),
            Key::Mode(mode) => Action::SetMode(mode),
            Key::Mute => return,
        };
        self.apply(action, now, panel, sensors);
    }
}

impl<B: ClockBackend + 'static, I: ExtraInputs, T: TouchScreen, L: LightOutputs> PeriodicTask
    for PeripheralTask<B, I, T, L>
{
    const NAME: &'static str = "panel_io";
    const PRIORITY: u8 = 4;
    const PERIOD_TICKS: u32 = 10;

    fn step(&self, now: u32) {
        self.runtime.try_with(|slot| {
            let Some(rt) = slot else { return };
            if rt.loading != 0 {
                rt.loading -= 1;
                match storage::load_touch(rt.bus) {
                    Ok(points) => {
                        rt.loading = 0;
                        if let Some(m) = points.and_then(Mapping::fit) {
                            rt.mapping = m;
                            rt.calibration_source = "eeprom";
                        } else {
                            rt.calibration_source = "default";
                        }
                    }
                    Err(_) => rt.calibration_source = "default-no-record",
                }
            }
            if rt.loading_preferences != 0 {
                rt.loading_preferences -= 1;
                match storage::load_preferences(rt.bus) {
                    Ok(Some(preferences)) => {
                        rt.loading_preferences = 0;
                        // Decode has already validated all preferences.
                        let _ = rt.apply_preferences(preferences, self.panel, self.sensors);
                        rt.brightness_storage.restore(Some(preferences.brightness));
                    }
                    Ok(None) | Err(HalError::ProtocolError) => rt.loading_preferences = 0,
                    Err(_) => {} // Retry transient bus failures at the next release.
                }
            }
            if let Some(points) = rt.pending_touch_save {
                match storage::IncrementalSave::start_touch(rt.bus, points) {
                    Ok(Some(save)) => {
                        rt.saving = Some(save);
                        rt.pending_touch_save = None;
                    }
                    Ok(None) => {
                        rt.calibration_source = "eeprom";
                        rt.pending_touch_save = None;
                    }
                    Err(HalError::Busy) => {}
                    Err(_) => {
                        rt.calibration_source = "ram";
                        rt.pending_touch_save = None;
                    }
                }
            }
            if let Some(save) = rt.saving.as_mut() {
                match save.poll(rt.bus, now) {
                    Ok(false) => {}
                    done => {
                        rt.calibration_source = if done.is_ok() { "eeprom" } else { "ram" };
                        rt.saving = None;
                    }
                }
            }
            if due(&mut rt.last_clock, now, 100) {
                if rt.clock.poll(now) {
                    self.panel.ring(now);
                }
                rt.refresh_clock();
            }
            rt.sample_aux(now, self.panel);
            rt.process_remote(now, self.panel, self.sensors);
            #[cfg(feature = "panel-link")]
            if let Some(forward) = self.panel.take_page_turn() {
                if rt.calibration.is_none() && !self.panel.signals().1 {
                    rt.apply(
                        Action::Page(next(rt.view.page, forward)),
                        now,
                        self.panel,
                        self.sensors,
                    );
                }
            }
            let visible = (self.accepts_touch)(rt.view.page, rt.calibration.map(|c| c.index));
            rt.scan_touch(now, visible, self.panel, self.sensors);
            if rt.brightness_storage.busy()
                || (rt.loading_preferences == 0
                    && rt.saving.is_none()
                    && rt.pending_touch_save.is_none()
                    && rt.calibration.is_none())
            {
                rt.brightness_storage.poll(rt.bus, now);
            }
            rt.view.brightness_store = rt
                .brightness_storage
                .status(rt.view.brightness, rt.view.knob_linked)
                .0;
            let signals = self.panel.signals();
            rt.view.pending_alarm = signals.1;
            rt.view.calibration = rt.calibration.map(|c| c.index);
            rt.lights.render(now, &mut rt.view, signals, &mut rt.output);
            self.panel.with_state(|s| s.controls = rt.view);
            if let Some(client) = &rt.heartbeat {
                client.pulse();
            }
        });
    }
}

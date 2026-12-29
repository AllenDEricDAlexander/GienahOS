//! Button-driven light and sound modes. The application owns policy, while
//! the board samples logical button levels and drives the two logical outputs.
#![no_std]

pub mod inputs;
pub mod peripherals;
pub mod rtc;
pub mod sensing;
pub mod tasks;

use core::{cell::UnsafeCell, fmt::Write};
use gienah_os_core::kernel::port;
use gienah_service::led_fx::{sos_on_at, SOS_PERIOD_MS};

const KEY0: u8 = 1;
const KEY1: u8 = 2;
const KEY2: u8 = 4;
const KEY_UP: u8 = 8;
const KEY_MASK: u8 = KEY0 | KEY1 | KEY2 | KEY_UP;
const DEBOUNCE_MS: u32 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Slow,
    Fast,
    Double,
    On,
    Off,
    Sos,
}

impl Mode {
    const fn name(self) -> &'static str {
        match self {
            Self::Slow => "SLOW",
            Self::Fast => "FAST",
            Self::Double => "DOUBLE",
            Self::On => "ON",
            Self::Off => "OFF",
            Self::Sos => "SOS",
        }
    }

    const fn ordinary(self) -> bool {
        matches!(self, Self::Slow | Self::Fast | Self::Double | Self::On)
    }

    fn advance(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Slow, true) | (Self::Double, false) => Self::Fast,
            (Self::Fast, true) | (Self::On, false) => Self::Double,
            (Self::Double, true) | (Self::Slow, false) => Self::On,
            _ => Self::Slow,
        }
    }

    const fn period_ms(self) -> u32 {
        match self {
            Self::Slow | Self::Double => 1000,
            Self::Fast => 400,
            Self::On | Self::Off => 1,
            Self::Sos => SOS_PERIOD_MS,
        }
    }

    fn output(self, phase_ms: u32) -> (bool, bool) {
        match self {
            Self::Slow => (phase_ms < 500, false),
            Self::Fast => (phase_ms < 200, false),
            Self::Double => (phase_ms < 100 || (200..300).contains(&phase_ms), false),
            Self::On => (true, false),
            Self::Off => (false, false),
            Self::Sos => {
                let on = sos_on_at(phase_ms);
                (on, on)
            }
        }
    }
}

struct Buttons {
    initialized: bool,
    candidate: u8,
    stable: u8,
    armed: u8,
    since: [u32; 4],
}

impl Buttons {
    const fn new() -> Self {
        Self {
            initialized: false,
            candidate: 0,
            stable: 0,
            armed: 0,
            since: [0; 4],
        }
    }

    /// Return only newly pressed, debounced keys. A key must first be
    /// observed released for the full debounce interval, including at boot.
    fn sample(&mut self, now: u32, pressed: u8) -> u8 {
        if !self.initialized {
            self.initialized = true;
            self.candidate = pressed & KEY_MASK;
            self.since = [now; 4];
            return 0;
        }

        let mut events = 0;
        for i in 0..4 {
            let mask = 1 << i;
            if (pressed ^ self.candidate) & mask != 0 {
                self.candidate ^= mask;
                self.since[i] = now;
                continue;
            }
            if now.wrapping_sub(self.since[i]) < DEBOUNCE_MS {
                continue;
            }
            if self.candidate & mask == 0 {
                self.stable &= !mask;
                self.armed |= mask;
            } else if self.stable & mask == 0 {
                self.stable |= mask;
                events |= self.armed & mask;
                self.armed &= !mask;
            }
        }
        events
    }
}

#[derive(Clone, Copy)]
struct Status {
    mode: Mode,
    pressed: u8,
    outputs: (bool, bool),
    events: u32,
    keys: [u32; 4],
    switches: u32,
    led_edges: u32,
    beep_edges: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisionIntent {
    ToggleRun,
    EnrollNext,
}

struct State {
    buttons: Buttons,
    status: Status,
    ordinary: Mode,
    restart: bool,
    last_drive: u32,
    phase_ms: u32,
    alarm_since: Option<u32>,
    chime_since: Option<u32>,
    vision_intent: Option<VisionIntent>,
    controls: gienah_service::tft::monitor::Controls,
    #[cfg(feature = "panel-link")]
    page_hold: Option<(u8, u32)>,
    #[cfg(feature = "panel-link")]
    page_turn: Option<bool>,
}

impl State {
    const fn new() -> Self {
        Self {
            buttons: Buttons::new(),
            status: Status {
                mode: Mode::Slow,
                pressed: 0,
                outputs: (false, false),
                events: 0,
                keys: [0; 4],
                switches: 0,
                led_edges: 0,
                beep_edges: 0,
            },
            ordinary: Mode::Slow,
            restart: true,
            last_drive: 0,
            phase_ms: 0,
            alarm_since: None,
            chime_since: None,
            vision_intent: None,
            controls: gienah_service::tft::monitor::Controls::EMPTY,
            #[cfg(feature = "panel-link")]
            page_hold: None,
            #[cfg(feature = "panel-link")]
            page_turn: None,
        }
    }

    fn select(&mut self, mode: Mode) {
        if mode == self.status.mode {
            return;
        }
        self.status.mode = mode;
        self.status.switches = self.status.switches.wrapping_add(1);
        if mode.ordinary() {
            self.ordinary = mode;
        }
        self.restart = true;
    }

    fn sample(&mut self, now: u32, pressed: u8) {
        let events = self.buttons.sample(now, pressed);
        self.status.pressed = self.buttons.stable;
        self.status.events = self.status.events.wrapping_add(events.count_ones());
        for (i, count) in self.status.keys.iter_mut().enumerate() {
            if events & (1 << i) != 0 {
                *count = count.wrapping_add(1);
            }
        }

        // Mute wins over every other simultaneous key. Mode selection
        // also wins over entering SOS; releasing from Off never restarts
        // an alarm that was previously silenced.
        #[cfg(feature = "panel-link")]
        let events = self.page_gesture(now, events);

        if events & KEY_UP != 0 && self.alarm_since.take().is_some() {
            // Dismiss a timed notification without changing the ordinary pattern.
            if self.status.mode == Mode::Sos {
                self.select(Mode::Off);
            }
        } else if events & KEY_UP != 0 {
            self.select(if self.status.mode == Mode::Off {
                self.ordinary
            } else {
                Mode::Off
            });
        } else if events & KEY0 != 0 {
            self.select(self.ordinary.advance(true));
        } else if events & KEY1 != 0 {
            self.select(self.ordinary.advance(false));
        } else if events & KEY2 != 0 {
            self.select(if self.status.mode == Mode::Sos {
                self.ordinary
            } else {
                Mode::Sos
            });
        }
    }

    /// In the paired panel, KEY0/1 ordinary presses choose a pattern on
    /// release; a 600ms hold turns one page. SOS escape and mute keep their
    /// immediate press behavior. The output state is untouched by navigation.
    #[cfg(feature = "panel-link")]
    fn page_gesture(&mut self, now: u32, mut events: u8) -> u8 {
        const HOLD_MS: u32 = 600;
        if events & KEY_UP != 0 || (events & KEY2 != 0 && events & (KEY0 | KEY1) == 0) {
            self.page_hold = None;
            self.page_turn = None;
            return events;
        }
        let mode = events & (KEY0 | KEY1);
        if mode != 0 {
            if self.status.mode == Mode::Sos || self.alarm_since.is_some() {
                self.page_hold = None;
                return events;
            }
            let key = if mode & KEY0 != 0 { KEY0 } else { KEY1 };
            self.page_hold = Some((key, now));
            // Mode buttons retain their priority over a simultaneous SOS.
            events &= !(KEY0 | KEY1 | KEY2);
        }
        if let Some((key, since)) = self.page_hold {
            if now.wrapping_sub(since) >= HOLD_MS {
                self.page_turn = Some(key == KEY0);
                self.page_hold = None;
            } else if self.status.pressed & key == 0 {
                events |= key;
                self.page_hold = None;
            }
        }
        events
    }

    fn next_output(&mut self, now: u32) -> (bool, bool) {
        if self.restart {
            self.restart = false;
            self.phase_ms = 0;
        } else {
            // Retain only the bounded phase and the previous drive tick.
            // This remains periodic even across repeated u32 tick wraps.
            let period = self.status.mode.period_ms();
            let elapsed = now.wrapping_sub(self.last_drive) % period;
            self.phase_ms = (self.phase_ms + elapsed) % period;
        }
        self.last_drive = now;
        if let Some(start) = self.alarm_since {
            let age = now.wrapping_sub(start);
            if age >= 20_000 {
                self.alarm_since = None;
            } else if self.status.mode != Mode::Sos {
                let pulse = matches!(age % 1500, 0..=99 | 200..=299);
                return (pulse, pulse);
            }
        }
        let (led, mut beep) = self.status.mode.output(self.phase_ms);
        if let Some(start) = self.chime_since {
            if self.status.mode == Mode::Off || now.wrapping_sub(start) >= 90 {
                self.chime_since = None;
            } else {
                beep = true;
            }
        }
        (led, beep)
    }

    fn record_output(&mut self, outputs: (bool, bool)) {
        if outputs.0 != self.status.outputs.0 {
            self.status.led_edges = self.status.led_edges.wrapping_add(1);
        }
        if outputs.1 != self.status.outputs.1 {
            self.status.beep_edges = self.status.beep_edges.wrapping_add(1);
        }
        self.status.outputs = outputs;
    }
}

/// Shared panel state. The button task, output task and Shell serialize only
/// short state operations. The output task is the sole owner of physical writes.
pub struct Panel {
    state: UnsafeCell<State>,
}

// All accesses to State are serialized by the kernel's single-core critical
// section (also implemented as a thread-safe lock in the native host port).
unsafe impl Sync for Panel {}

impl Panel {
    pub const fn new() -> Self {
        Self {
            state: UnsafeCell::new(State::new()),
        }
    }

    fn with_state<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        port::with_critical_section(|| f(unsafe { &mut *self.state.get() }))
    }

    /// Sample normalized key levels (KEY0, KEY1, KEY2, KEY_UP = bits 0..3).
    /// Call from a periodic button task, typically every five milliseconds.
    pub fn sample(&self, now_ms: u32, pressed: u8) {
        self.with_state(|state| state.sample(now_ms, pressed));
    }

    /// Last debounced set of pressed keys, using the same bit layout.
    pub fn pressed(&self) -> u8 {
        self.with_state(|state| state.status.pressed)
    }

    #[cfg(feature = "panel-link")]
    pub(crate) fn take_page_turn(&self) -> Option<bool> {
        self.with_state(|s| s.page_turn.take())
    }

    /// Write the current logical LED0 and buzzer levels together. Invoke from
    /// one dedicated output task. The callback runs outside the critical section
    /// and must not block. A new mode takes effect on the next drive tick.
    pub fn drive(&self, now_ms: u32, mut write: impl FnMut(bool, bool)) {
        let outputs = self.with_state(|state| state.next_output(now_ms));
        write(outputs.0, outputs.1);
        self.with_state(|state| state.record_output(outputs));
    }

    pub(crate) fn ring(&self, now: u32) {
        self.with_state(|s| s.alarm_since = Some(now));
    }

    pub(crate) fn dismiss_alarm(&self) {
        self.with_state(|s| s.alarm_since = None);
    }

    // Snapshot of emergency mode, clock notification and physical DS0 level.
    pub(crate) fn signals(&self) -> (bool, bool, bool) {
        self.with_state(|s| {
            (
                s.status.mode == Mode::Sos,
                s.alarm_since.is_some(),
                s.status.outputs.0,
            )
        })
    }

    pub(crate) fn mute(&self) {
        self.with_state(|s| {
            s.alarm_since = None;
            s.chime_since = None;
            s.select(Mode::Off);
        });
    }

    /// Trigger a single 90 ms active-buzzer chirp (e.g. on recognized face match).
    /// Respects mute (`Mode::Off`) and yields seamlessly to SOS or daily alarms.
    pub fn beep_short(&self, now_ms: u32) {
        self.with_state(|s| {
            if s.status.mode != Mode::Off && s.alarm_since.is_none() && s.status.mode != Mode::Sos {
                s.chime_since = Some(now_ms);
            }
        });
    }

    pub fn record_vision_intent(&self, intent: VisionIntent) {
        self.with_state(|s| s.vision_intent = Some(intent));
    }

    pub fn take_vision_intent(&self) -> Option<VisionIntent> {
        self.with_state(|s| s.vision_intent.take())
    }

    /// One screen sample. This never performs device I/O, and in particular
    /// never takes an I²C lease while the rendering service owns the display.
    pub fn snapshot(
        &self,
        sensors: &sensing::Sensors,
        led1: bool,
    ) -> gienah_service::tft::monitor::Snapshot {
        use gienah_os_core::{kernel, watchdog};
        use gienah_service::tft::monitor::{Motion, Snapshot};
        let status = self.with_state(|state| state.status);
        let readings = sensors.snapshot();
        let heap = kernel::SYSTEM_HEAP.stats();
        let tasks = kernel::task_resource_stats();
        let wd = watchdog::status();
        Snapshot {
            link: None,
            vision: None,
            panel: self.with_state(|state| state.controls),
            mode: status.mode.name(),
            led0: status.outputs.0,
            led1,
            buzzer: status.outputs.1,
            pressed: status.pressed,
            counts: status.keys,
            light: readings.light_pct,
            automatic: readings.automatic,
            dark: readings.dark,
            motion: readings.motion.map(|m| Motion {
                heading: readings.motion_heading,
                accel_mg: m.accel_mg,
                gyro_mdps: m.gyro_mdps,
                temp_centi_c: m.temp_centi_c,
            }),
            heap_used: heap.used_bytes as u32,
            heap_total: heap.total_bytes as u32,
            tasks: tasks.active_tasks as u8,
            task_limit: tasks.max_tasks as u8,
            watchdog: wd.enabled.then_some(!wd.expired),
        }
    }

    /// Execute a command or emit a snapshot of the last applied output levels.
    pub fn command(&self, args: &str, out: &mut dyn Write) {
        let args = args.trim();
        if args.is_empty() || args == "status" {
            let status = self.with_state(|state| state.status);
            let level = |on| if on { "on" } else { "off" };
            let _ = writeln!(
                out,
                "mode={} led={} beep={} pressed=0x{:x} events={} switches={} led_edges={} beep_edges={} key0={} key1={} key2={} key_up={}",
                status.mode.name(),
                level(status.outputs.0),
                level(status.outputs.1),
                status.pressed,
                status.events,
                status.switches,
                status.led_edges,
                status.beep_edges,
                status.keys[0],
                status.keys[1],
                status.keys[2],
                status.keys[3],
            );
            return;
        }

        let mode = self.with_state(|state| {
            let mode = match args {
                "slow" => Mode::Slow,
                "fast" => Mode::Fast,
                "double" => Mode::Double,
                "on" => Mode::On,
                "off" => Mode::Off,
                "sos" => Mode::Sos,
                "next" => state.ordinary.advance(true),
                "prev" => state.ordinary.advance(false),
                _ => return None,
            };
            if mode == Mode::Off {
                state.alarm_since = None;
            }
            state.select(mode);
            Some(mode)
        });
        if let Some(mode) = mode {
            let _ = writeln!(out, "mode={}", mode.name());
        } else {
            let _ = writeln!(
                out,
                "Usage: panel [status|slow|fast|double|on|off|sos|next|prev]"
            );
        }
    }
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;

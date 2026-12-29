//! Independent periodic input and output workers. Neither takes a display
//! lease or calls the console, including while an SOS signal is sounding.
use crate::Panel;
use gienah_os_core::{cell::SyncCell, periodic::PeriodicTask, watchdog};

/// Active-high logical mask in KEY0, KEY1, KEY2, KEY_UP order.
pub trait Keys: Sync + 'static {
    fn pressed(&self) -> u8;
}

/// Apply both logical levels in one nonblocking hardware transaction.
pub trait Signals: Send + 'static {
    fn write(&mut self, led: bool, buzzer: bool);
}

pub struct KeyTask<K> {
    app: &'static Panel,
    keys: K,
    heartbeat: Option<watchdog::Client>,
}

impl<K: Keys> KeyTask<K> {
    pub fn new(app: &'static Panel, keys: K, heartbeat: Option<watchdog::Client>) -> Self {
        Self {
            app,
            keys,
            heartbeat,
        }
    }
}

impl<K: Keys> PeriodicTask for KeyTask<K> {
    const NAME: &'static str = "panel_keys";
    const PRIORITY: u8 = 6;
    const PERIOD_TICKS: u32 = 5;

    fn step(&self, now: u32) {
        self.app.sample(now, self.keys.pressed());
        if let Some(client) = &self.heartbeat {
            client.pulse();
        }
    }
}

pub struct SignalTask<S> {
    app: &'static Panel,
    pins: SyncCell<S>,
    heartbeat: Option<watchdog::Client>,
}

impl<S: Signals> SignalTask<S> {
    pub fn new(app: &'static Panel, signals: S, heartbeat: Option<watchdog::Client>) -> Self {
        Self {
            app,
            pins: SyncCell::new(signals),
            heartbeat,
        }
    }
}

impl<S: Signals> PeriodicTask for SignalTask<S> {
    const NAME: &'static str = "panel_signal";
    const PRIORITY: u8 = 5;
    const PERIOD_TICKS: u32 = 5;

    fn step(&self, now: u32) {
        self.pins.try_with(|pins| {
            self.app.drive(now, |led, beep| pins.write(led, beep));
            if let Some(client) = &self.heartbeat {
                client.pulse();
            }
        });
    }
}

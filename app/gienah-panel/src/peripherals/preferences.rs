//! Version-one payload for panel settings. Exclude live readings, clock
//! counters, PA1 hardware mode, calibration and momentary output state.
use super::{lights::Bar, *};
use crate::rtc::Alarm;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(super) theme: Theme,
    pub(super) mode: u8,
    pub(super) brightness: u8,
    pub(super) running: bool,
    pub(super) serpentine: bool,
    pub(super) bar: Bar,
    pub(super) alarm: Option<Alarm>,
}

impl Preferences {
    pub(crate) const DEFAULT: Self = Self {
        theme: Theme::Auto,
        mode: 4,
        brightness: 58,
        running: true,
        serpentine: false,
        bar: Bar::Follow,
        alarm: Some(Alarm {
            hour: 7,
            minute: 0,
            second: 0,
            enabled: false,
        }),
    };

    pub(crate) fn with_brightness(self, brightness: u8) -> Self {
        Self { brightness, ..self }
    }

    pub(crate) fn encode(self) -> [u8; 18] {
        let mut bytes = [0xff; 18];
        bytes[0] = match self.theme {
            Theme::Auto => 0,
            Theme::Light => 1,
            Theme::Dark => 2,
        };
        bytes[1] = self.mode;
        bytes[2] = self.brightness;
        bytes[3] = u8::from(self.running) | (u8::from(self.serpentine) << 1);
        let (bar, mask) = match self.bar {
            Bar::Follow => (0, 0),
            Bar::Chase => (1, 0),
            Bar::Level => (2, 0),
            Bar::Fixed(mask) => (3, mask),
        };
        bytes[4] = bar;
        bytes[5] = mask;
        match self.alarm {
            Some(alarm) => {
                bytes[6] = 1 + u8::from(alarm.enabled);
                bytes[7..10].copy_from_slice(&[alarm.hour, alarm.minute, alarm.second]);
            }
            None => bytes[6..10].fill(0),
        }
        bytes
    }

    pub(crate) fn decode(bytes: &[u8; 18]) -> Option<Self> {
        let theme = match bytes[0] {
            0 => Theme::Auto,
            1 => Theme::Light,
            2 => Theme::Dark,
            _ => return None,
        };
        if bytes[1] > 4 || bytes[2] > 100 || bytes[3] > 3 || bytes[10..] != [0xff; 8] {
            return None;
        }
        let bar = match (bytes[4], bytes[5]) {
            (0, 0) => Bar::Follow,
            (1, 0) => Bar::Chase,
            (2, 0) => Bar::Level,
            (3, mask) => Bar::Fixed(mask),
            _ => return None,
        };
        let alarm = match bytes[6] {
            0 if bytes[7..10] == [0; 3] => None,
            enabled @ (1 | 2) if bytes[7] < 24 && bytes[8] < 60 && bytes[9] < 60 => Some(Alarm {
                hour: bytes[7],
                minute: bytes[8],
                second: bytes[9],
                enabled: enabled == 2,
            }),
            _ => return None,
        };
        Some(Self {
            theme,
            mode: bytes[1],
            brightness: bytes[2],
            running: bytes[3] & 1 != 0,
            serpentine: bytes[3] & 2 != 0,
            bar,
            alarm,
        })
    }
}

// Debounce a burst of buttons/commands. Bound programming frequency and
// retry writes interrupted by contention or an I2C failure.
const BRIGHTNESS_IDLE_MS: u32 = 1_000;
const BRIGHTNESS_WRITE_INTERVAL_MS: u32 = 5_000;
const BRIGHTNESS_MAX_ATTEMPTS: u8 = 3;

struct PendingBrightness {
    value: u8,
    changed_at: u32,
    attempts: u8,
}

#[derive(Default)]
pub(super) struct BrightnessStorage {
    saved: Option<u8>,
    pending: Option<PendingBrightness>,
    writing: Option<(u8, storage::IncrementalSave)>,
    last_attempt: Option<u32>,
    error: Option<HalError>,
}

impl BrightnessStorage {
    pub(super) fn restore(&mut self, value: Option<u8>) {
        self.saved = value;
        self.pending = None;
        self.error = None;
    }

    pub(super) fn cancel_pending(&mut self) {
        self.pending = None;
        self.error = None;
    }

    pub(super) fn busy(&self) -> bool {
        self.writing.is_some()
    }

    pub(super) fn mark_saved(&mut self, value: u8) {
        self.saved = Some(value);
        if self.pending.as_ref().is_none_or(|p| p.value == value) {
            self.cancel_pending();
        }
    }

    pub(super) fn changed(&mut self, value: u8, now: u32) {
        // Even a target equal to the last known committed value may arrive
        // while a shell save is in flight. Keep the latest target queued.
        // Storage checks the actual committed bytes and skips identical writes.
        if self.pending.as_ref().is_none_or(|pending| {
            pending.value != value || pending.attempts >= BRIGHTNESS_MAX_ATTEMPTS
        }) {
            self.pending = Some(PendingBrightness {
                value,
                changed_at: now,
                attempts: 0,
            });
            self.error = None;
        }
    }

    pub(super) fn status(
        &self,
        current: u8,
        knob_linked: bool,
    ) -> (BrightnessStore, Option<HalError>) {
        let state = if knob_linked {
            BrightnessStore::KnobLive
        } else if self.writing.is_some() {
            BrightnessStore::Saving
        } else if self.pending.is_some() && self.error.is_some() {
            BrightnessStore::Error
        } else if self.pending.is_some() {
            BrightnessStore::Pending
        } else if self.saved == Some(current) {
            BrightnessStore::Saved
        } else if self.saved.is_none() && current == Preferences::DEFAULT.brightness {
            BrightnessStore::Default
        } else {
            BrightnessStore::RamOnly
        };
        (state, self.error)
    }

    fn due(&self, now: u32) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.attempts < BRIGHTNESS_MAX_ATTEMPTS
                && now.wrapping_sub(pending.changed_at) >= BRIGHTNESS_IDLE_MS
        }) && self
            .last_attempt
            .is_none_or(|last| now.wrapping_sub(last) >= BRIGHTNESS_WRITE_INTERVAL_MS)
    }

    fn failed(&mut self, error: HalError, value: u8) {
        // A newer setpoint may already be queued. The old transaction's
        // result must never consume the newer request.
        if let Some(pending) = self.pending.as_mut().filter(|p| p.value == value) {
            self.error = Some(error);
            // A foreign/incompatible record must never be rewritten by an
            // automatic retry. Keep the running setpoint and report failure.
            if matches!(error, HalError::ProtocolError | HalError::InvalidChannel) {
                pending.attempts = BRIGHTNESS_MAX_ATTEMPTS;
            }
        }
    }

    pub(super) fn poll(&mut self, bus: DeviceHandle, now: u32) {
        if let Some((value, save)) = self.writing.as_mut() {
            let value = *value;
            match save.poll(bus, now) {
                Ok(false) => return,
                Ok(true) => self.mark_saved(value),
                Err(error) => self.failed(error, value),
            }
            self.writing = None;
            return;
        }
        if !self.due(now) {
            return;
        }
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        let value = pending.value;
        self.last_attempt = Some(now);
        match storage::IncrementalSave::start_brightness(bus, value) {
            Ok(None) => self.mark_saved(value),
            Ok(Some(save)) => {
                pending.attempts += 1;
                self.writing = Some((value, save));
            }
            // Another legitimate EEPROM writer owns the device. This is
            // scheduling contention, not a failed programming attempt.
            Err(HalError::Busy) => {}
            Err(error) => {
                pending.attempts += 1;
                self.failed(error, value);
            }
        }
    }
}

impl<B: ClockBackend, I: ExtraInputs, T: TouchScreen, L: LightOutputs> Runtime<B, I, T, L> {
    pub(super) fn preferences(&self, sensors: &Sensors) -> Preferences {
        let reading = sensors.snapshot();
        Preferences {
            theme: if reading.automatic {
                Theme::Auto
            } else if reading.dark {
                Theme::Dark
            } else {
                Theme::Light
            },
            mode: self.view.mode,
            brightness: self.view.brightness,
            running: self.view.running,
            serpentine: self.lights.serpentine,
            bar: self.lights.bar,
            alarm: self.clock.snapshot().alarm,
        }
    }

    pub(super) fn apply_preferences(
        &mut self,
        prefs: Preferences,
        panel: &Panel,
        sensors: &Sensors,
    ) -> Result<(), HalError> {
        if let Some(alarm) = prefs.alarm {
            self.clock.set_alarm_at(alarm)?;
        } else {
            self.clock.clear_alarm();
        }
        self.refresh_clock();
        if !self.view.alarm_enabled {
            panel.dismiss_alarm();
        }
        // A saved brightness is fixed until the user explicitly enables
        // the knob again. Do not restore any jumper-specific PA1 mode.
        self.view.knob_linked = false;
        self.view.mode = prefs.mode;
        self.view.brightness = prefs.brightness;
        self.view.running = prefs.running;
        self.lights.serpentine = prefs.serpentine;
        self.lights.bar = prefs.bar;
        self.apply(Action::SetTheme(prefs.theme), 0, panel, sensors);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brightness_save_debounces_and_bounds_retries() {
        let mut persistence = BrightnessStorage::default();
        persistence.restore(Some(58));
        persistence.changed(60, u32::MAX - 400);
        persistence.changed(70, 200);
        persistence.changed(70, 300); // identical repeat does not restart debounce
        assert!(!persistence.due(1199));
        assert!(persistence.due(1200));
        persistence.last_attempt = Some(1200);
        persistence.mark_saved(60); // older completed write leaves the 70 request intact
        assert!(!persistence.due(6199));
        assert!(persistence.due(6200));
        persistence.failed(HalError::ProtocolError, 70);
        assert_eq!(
            persistence.status(70, false),
            (BrightnessStore::Error, Some(HalError::ProtocolError))
        );
        assert!(!persistence.due(100_000));
        persistence.changed(72, 100_000);
        assert!(persistence.due(101_000));
        persistence.mark_saved(72);
        assert_eq!(
            persistence.status(72, false),
            (BrightnessStore::Saved, None)
        );
        persistence.changed(65, 102_000);
        persistence.changed(72, 102_100);
        assert!(persistence.due(110_000));
        persistence.mark_saved(72);
        assert!(!persistence.due(110_000));
    }

    #[test]
    fn preferences_codec_checks_all_fields_and_reserved_bytes() {
        let values = Preferences {
            theme: Theme::Dark,
            mode: 2,
            brightness: 0,
            running: false,
            serpentine: true,
            bar: Bar::Fixed(0x55),
            alarm: Some(Alarm {
                hour: 23,
                minute: 59,
                second: 58,
                enabled: true,
            }),
        };
        assert_eq!(Preferences::decode(&values.encode()), Some(values));
        assert_eq!(
            Preferences::decode(&Preferences::DEFAULT.encode()),
            Some(Preferences::DEFAULT)
        );
        let without_alarm = Preferences {
            theme: Theme::Light,
            alarm: None,
            ..values
        };
        assert_eq!(
            Preferences::decode(&without_alarm.encode()),
            Some(without_alarm)
        );
        for (index, invalid) in [
            (0, 3),
            (1, 5),
            (2, 101),
            (3, 4),
            (4, 4),
            (6, 3),
            (7, 24),
            (8, 60),
            (9, 60),
            (10, 0),
        ] {
            let mut bytes = values.encode();
            bytes[index] = invalid;
            assert_eq!(Preferences::decode(&bytes), None);
        }
    }
}

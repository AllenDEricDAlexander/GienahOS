//! Shell control uses the same application state as touch and IR. Never
//! keep a device reservation while printing a reply to a slow console.
use super::{lights::Bar, *};
use core::fmt::Write;
use gienah_os_core::kernel::tick_count;

#[derive(Clone, Copy)]
struct Report {
    view: Controls,
    cpu: Option<CpuTemperature>,
    pot: Option<u16>,
    pa1: Pa1Mode,
    pa1_error: Option<HalError>,
    cap: Option<(u32, u32)>,
    cap_events: u32,
    ir: bool,
    frames: u32,
    ir_frames: u32,
    learn: Option<Key>,
    matrix_error: Option<HalError>,
    serpentine: bool,
    bar: Bar,
    raw: Option<(u16, u16)>,
    point: Option<(u16, u16)>,
    taps: u32,
    diagnostics: TouchDiagnostics,
    source: &'static str,
    brightness_store: (BrightnessStore, Option<HalError>),
}

impl Report {
    fn write(&self, out: &mut dyn Write) -> core::fmt::Result {
        let v = &self.view;
        let page = match v.page {
            Page::Overview => "overview",
            Page::Lights => "lights",
            Page::Clock => "clock",
            Page::EditClock => "edit",
            Page::Communication => "communication",
            Page::Vision => "vision",
        };
        let mode = match v.mode {
            0 => "off",
            1 => "on",
            2 => "chase",
            3 => "breathe",
            _ => "pattern",
        };
        writeln!(
            out,
            "page={page} mode={mode} brightness={} running={} knob={} alarm_ringing={}",
            v.brightness, v.running, v.knob_linked, v.pending_alarm
        )?;
        writeln!(
            out,
            "brightness_store={} error={:?}",
            self.brightness_store.0.name(),
            self.brightness_store.1
        )?;
        writeln!(
            out,
            "matrix_frames={} matrix_error={:?} layout={} bar=0x{:02X} policy={:?} polarity=low",
            self.frames,
            self.matrix_error,
            if self.serpentine { "snake" } else { "rows" },
            v.lights,
            self.bar,
        )?;
        writeln!(
            out,
            "pa1={} raw={:?} pct={:?} cap={} cycles={:?} cap_events={} error={:?}",
            self.pa1.name(),
            self.pot,
            v.potentiometer,
            v.touch_pressed,
            self.cap,
            self.cap_events,
            self.pa1_error
        )?;
        if let Some(cpu) = self.cpu {
            writeln!(out, "mcu_centi_c={} vdda_mv={}", cpu.centi_c, cpu.vdda_mv)?;
        } else {
            writeln!(out, "mcu_centi_c=-- vdda_mv=--")?;
        }
        write!(out, "ir={} frames={} code=", self.ir, self.ir_frames)?;
        match v.ir_code {
            Some(code) => write!(out, "0x{code:06X}")?,
            None => write!(out, "--")?,
        }
        writeln!(out, " learning={:?}", self.learn)?;
        writeln!(
            out,
            "touch={} taps={} raw={:?} point={:?} cal={:?}",
            self.source, self.taps, self.raw, self.point, v.calibration
        )?;
        let d = self.diagnostics;
        writeln!(
            out,
            "touch_xy={} noise={} x_rail={} last_rail={:?} limited={} nav_holds={}",
            d.points, d.noise, d.saturated, d.last_fault, v.touch_limited, d.nav_holds
        )
    }
}

const HELP: &str = "Usage: io [status|config status/save/load/defaults|page overview/lights/clock|mode off/on/chase/breathe/pattern|brightness 0..100|pause|run|knob on/off|bar follow/chase/level/0xNN|layout snake/rows|pa1 pot/touch/off|touch cal/cancel/save|ir learn next/prev/play/up/down/mute|ir reset]";

impl<B: ClockBackend, I: ExtraInputs, T: TouchScreen, L: LightOutputs> Runtime<B, I, T, L> {
    pub(super) fn manual_brightness(&mut self, value: u8, now: u32) -> Result<u8, HalError> {
        if value > 100 {
            return Err(HalError::InvalidChannel);
        }
        if self.loading_preferences != 0 {
            return Err(HalError::Busy);
        }
        self.brightness_storage.changed(value, now);
        self.view.brightness = value;
        self.view.knob_linked = false;
        Ok(self.view.brightness)
    }

    fn report(&self) -> Report {
        Report {
            view: self.view,
            cpu: self.cpu,
            pot: self.pot_raw,
            pa1: self.inputs.pa1_mode(),
            pa1_error: self.pa1_error,
            cap: self.inputs.touch_diagnostics(),
            cap_events: self.cap_events,
            ir: self.inputs.ir_online(),
            frames: self.lights.frames,
            ir_frames: self.remote.received,
            learn: self.remote.learning,
            matrix_error: self.lights.error,
            serpentine: self.lights.serpentine,
            bar: self.lights.bar,
            raw: self.last_raw,
            point: self.last_pixel,
            taps: self.taps,
            diagnostics: self.touch_diagnostics,
            source: self.calibration_source,
            brightness_store: self
                .brightness_storage
                .status(self.view.brightness, self.view.knob_linked),
        }
    }

    fn change(
        &mut self,
        args: &str,
        now: u32,
        panel: &Panel,
        sensors: &Sensors,
    ) -> Result<(), HalError> {
        let action = match args {
            "page overview" => Action::Page(Page::Overview),
            "page lights" => Action::Page(Page::Lights),
            "page clock" => Action::Page(Page::Clock),
            #[cfg(feature = "panel-link")]
            "page communication" => Action::Page(Page::Communication),
            #[cfg(feature = "panel-link")]
            "page vision" | "page cam" => Action::Page(Page::Vision),
            "mode off" => Action::SetMode(0),
            "mode on" => Action::SetMode(1),
            "mode chase" => Action::SetMode(2),
            "mode breathe" => Action::SetMode(3),
            "mode pattern" => Action::SetMode(4),
            "touch cal" => Action::StartCalibration,
            "knob on" | "knob off" => {
                let enabled = args == "knob on";
                if enabled && self.inputs.pa1_mode() != Pa1Mode::Potentiometer {
                    return Err(HalError::Unsupported);
                }
                if enabled == self.view.knob_linked {
                    return Ok(());
                }
                Action::ToggleKnob
            }
            _ => {
                match args {
                    "" | "status" => {}
                    "run" | "pause" => self.view.running = args == "run",
                    "touch cancel" => {
                        self.calibration = None;
                        self.press.inhibit();
                    }
                    "ir reset" => self.remote = Remote::default(),
                    "bar follow" => self.lights.bar = Bar::Follow,
                    "bar chase" => self.lights.bar = Bar::Chase,
                    "bar level" => self.lights.bar = Bar::Level,
                    "layout snake" | "layout rows" => {
                        self.lights.serpentine = args == "layout snake"
                    }
                    "pa1 touch" | "pa1 off" | "pa1 pot" => {
                        let mode = match args {
                            "pa1 touch" => Pa1Mode::Touch,
                            "pa1 pot" => Pa1Mode::Potentiometer,
                            _ => Pa1Mode::Off,
                        };
                        self.inputs.set_pa1_mode(mode)?;
                        self.pot_raw = None;
                        self.last_pot = None;
                        self.pa1_error = None;
                        self.view.knob_linked = false;
                        self.view.potentiometer = None;
                        self.view.touch_pressed = false;
                        self.cap_run = 0;
                    }
                    _ => {
                        if let Some(value) = args.strip_prefix("brightness ") {
                            self.manual_brightness(
                                value.parse().map_err(|_| HalError::InvalidChannel)?,
                                now,
                            )?;
                        } else if let Some(mask) =
                            args.strip_prefix("bar 0x").filter(|m| m.len() == 2)
                        {
                            self.lights.bar = Bar::Fixed(
                                u8::from_str_radix(mask, 16)
                                    .map_err(|_| HalError::InvalidChannel)?,
                            );
                        } else if let Some(key) = args.strip_prefix("ir learn ") {
                            self.remote.learning =
                                Some(Key::parse(key).ok_or(HalError::InvalidChannel)?);
                        } else {
                            return Err(HalError::InvalidChannel);
                        }
                    }
                }
                return Ok(());
            }
        };
        self.apply(action, now, panel, sensors);
        self.view.calibration = self.calibration.map(|c| c.index);
        Ok(())
    }
}

impl<B: ClockBackend, I: ExtraInputs, T: TouchScreen, L: LightOutputs> PeripheralTask<B, I, T, L> {
    /// Accept only an explicit brightness setpoint. Do not dispatch remote
    /// strings to the shell or overwrite preferences that are still loading.
    pub fn set_brightness(&self, value: u8) -> Result<u8, HalError> {
        self.runtime
            .try_with(|slot| {
                let rt = slot.as_mut().ok_or(HalError::NotAttached)?;
                let actual = rt.manual_brightness(value, tick_count())?;
                rt.view.brightness_store = rt.brightness_storage.status(actual, false).0;
                self.panel.with_state(|s| {
                    s.controls.brightness = actual;
                    s.controls.brightness_store = rt.view.brightness_store;
                    s.controls.knob_linked = false;
                });
                Ok(actual)
            })
            .unwrap_or(Err(HalError::Busy))
    }

    fn configure(&self, args: &str) -> Result<(&'static str, Preferences), HalError> {
        let (bus, current) = self
            .runtime
            .try_with(|slot| {
                let rt = slot.as_ref().ok_or(HalError::NotAttached)?;
                if rt.loading_preferences != 0 || rt.brightness_storage.busy() {
                    return Err(HalError::Busy);
                }
                Ok((rt.bus, rt.preferences(self.sensors)))
            })
            .ok_or(HalError::Busy)??;

        // EEPROM operations may wait for the bus or its programming cycle.
        // Keep the peripheral runtime unreserved so touch and lights continue.
        let (store, preferences) = match args {
            "" | "status" => {
                let store = match storage::load_preferences(bus)? {
                    Some(saved) if saved == current => "saved",
                    Some(_) => "modified",
                    None => "empty",
                };
                return Ok((store, current));
            }
            "save" => {
                storage::save_preferences(bus, current)?;
                let _ = self.runtime.try_with(|slot| {
                    if let Some(rt) = slot {
                        rt.brightness_storage.mark_saved(current.brightness);
                    }
                });
                return Ok(("saved", current));
            }
            "load" => match storage::load_preferences(bus)? {
                Some(saved) => ("loaded", saved),
                None => return Ok(("empty", current)),
            },
            "defaults" => ("defaults-ram", Preferences::DEFAULT),
            _ => return Err(HalError::InvalidChannel),
        };
        self.runtime
            .try_with(|slot| {
                let rt = slot.as_mut().ok_or(HalError::NotAttached)?;
                if rt.brightness_storage.busy() {
                    return Err(HalError::Busy);
                }
                rt.apply_preferences(preferences, self.panel, self.sensors)?;
                if store == "loaded" {
                    rt.brightness_storage.restore(Some(preferences.brightness));
                } else {
                    // Defaults are explicitly RAM-only.
                    rt.brightness_storage.cancel_pending();
                }
                Ok(())
            })
            .ok_or(HalError::Busy)??;
        Ok((store, preferences))
    }

    fn config_command(&self, args: &str, out: &mut dyn Write) {
        match self.configure(args) {
            Ok((store, prefs)) => {
                let _ = writeln!(out, "config store={store} theme={} mode={} brightness={} running={} layout={} bar={:?}",
                    match prefs.theme { Theme::Auto => "auto", Theme::Light => "light", Theme::Dark => "dark" },
                    prefs.mode, prefs.brightness, prefs.running,
                    if prefs.serpentine { "snake" } else { "rows" }, prefs.bar);
                if let Some(alarm) = prefs.alarm {
                    let _ = writeln!(
                        out,
                        "alarm={:02}:{:02}:{:02} enabled={}",
                        alarm.hour, alarm.minute, alarm.second, alarm.enabled
                    );
                } else {
                    let _ = writeln!(out, "alarm=unset enabled=false");
                }
            }
            Err(HalError::InvalidChannel) => {
                let _ = writeln!(out, "Usage: io config [status|save|load|defaults]");
            }
            Err(error) => {
                let _ = writeln!(out, "config error={error:?}");
            }
        }
    }

    pub fn rtc_command(&self, args: &str, out: &mut dyn Write) {
        let reply = self
            .runtime
            .try_with(|slot| {
                let rt = slot.as_mut()?;
                let reply = rt.clock.command(
                    tick_count(),
                    if args == "silence" { "status" } else { args },
                );
                rt.refresh_clock();
                if !rt.view.alarm_enabled || args == "silence" {
                    self.panel.dismiss_alarm();
                }
                Some(reply)
            })
            .flatten();
        if let Some(value) = reply {
            let _ = writeln!(out, "{value}");
        } else {
            let _ = writeln!(out, "rtc busy");
        }
    }

    pub fn command(&self, args: &str, out: &mut dyn Write) {
        let args = args.trim();
        if args == "config" || args.starts_with("config ") {
            self.config_command(args.get(6..).unwrap_or("").trim(), out);
            return;
        }
        if args == "touch save" {
            let save = self
                .runtime
                .try_with(|slot| {
                    slot.as_ref()
                        .filter(|rt| rt.calibration.is_none())
                        .map(|rt| (rt.bus, rt.mapping.points))
                })
                .flatten();
            let Some((bus, points)) = save else {
                let _ = writeln!(out, "io busy");
                return;
            };
            if let Err(e) = storage::save_touch(bus, points) {
                let _ = writeln!(out, "touch save error={e:?}");
                return;
            }
            self.runtime.try_with(|slot| {
                if let Some(rt) = slot.as_mut().filter(|rt| rt.mapping.points == points) {
                    rt.calibration_source = "eeprom";
                }
            });
        }
        let result = self
            .runtime
            .try_with(|slot| {
                let rt = slot.as_mut().ok_or(HalError::NotAttached)?;
                if args != "touch save" {
                    rt.change(args, tick_count(), self.panel, self.sensors)?;
                }
                Ok(rt.report())
            })
            .unwrap_or(Err(HalError::Busy));
        match result {
            Ok(report) => {
                let _ = report.write(out);
            }
            Err(HalError::InvalidChannel) => {
                let _ = writeln!(out, "{HELP}");
                #[cfg(feature = "panel-link")]
                let _ = writeln!(out, "Communication page: io page communication");
            }
            Err(e) => {
                let _ = writeln!(out, "io error={e:?}");
            }
        }
    }
}

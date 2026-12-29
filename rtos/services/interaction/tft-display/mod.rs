//! 480×320 GienahOS boot and status display service. The board supplies the display bus,
//! labels and stack. Only the panel adapter knows how to operate the pins.
mod banner;
#[cfg(feature = "tft-monitor")]
pub mod monitor;
use banner::effects;
use gienah_hal::HalError;
use gienah_os_core::{
    cell::SyncCell,
    kernel::{config::TICK_RATE_HZ, Mutex, Timeout},
    periodic::PeriodicTask,
};

pub type Blit<'a> = dyn FnMut(u16, u16, u16, &[u16]) + 'a;

/// The callbacks emit row-major RGB565 runs and rectangles synchronously.
pub trait Panel: Send + 'static {
    fn show(
        &mut self,
        mode: u8,
        draw: impl FnOnce(&mut dyn FnMut(u16, u16)),
    ) -> Result<(), HalError>;
    fn update(&mut self, draw: impl FnOnce(&mut Blit<'_>)) -> Result<(), HalError>;
    fn backlight(&mut self, on: bool);
}

#[derive(Clone, Copy)]
pub struct Config {
    pub chip: &'static str,
    pub clock: &'static str,
    pub version: &'static str,
    pub landscape: u8,
}

struct State<P> {
    panel: P,
    config: Config,
    mode: u8,
    online: bool,
    lit: bool,
    stack: Option<&'static mut [u8]>,
    worker: bool,
    animation: effects::Animation,
    #[cfg(feature = "tft-monitor")]
    monitor: Option<&'static mut monitor::Monitor>,
}

impl<P: Panel> State<P> {
    fn light(&mut self, on: bool) {
        self.panel.backlight(on);
        self.lit = on;
    }

    fn batch(&mut self, _now: u32) -> Result<bool, HalError> {
        if !self.online || !self.lit {
            return Ok(false);
        }
        #[cfg(feature = "tft-monitor")]
        if let Some(monitor) = self.monitor.as_deref_mut() {
            return monitor.batch(&mut self.panel, _now, self.config, &mut self.animation);
        }
        let Some((part, time, lit)) = self.animation.next() else {
            return Ok(false);
        };
        self.panel
            .update(|blit| effects::batch(part, time, lit, blit))?;
        Ok(self.animation.complete())
    }
}

/// One instance per display. The state cell also supports startup before
/// the scheduler runs. After startup each batch shares a priority-inheriting
/// lock with reconfiguration and other clients of the physical bus.
/// A board can prioritize a foreground panel above a busy serial console.
pub struct Display<P, const PRIO: u8 = 1> {
    state: SyncCell<Option<State<P>>>,
    access: Mutex<()>,
}

impl<P: Panel, const PRIO: u8> Default for Display<P, PRIO> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Panel, const PRIO: u8> Display<P, PRIO> {
    pub const fn new() -> Self {
        Self {
            state: SyncCell::new(None),
            access: Mutex::new(()),
        }
    }

    /// Attach once during boot. No stack requests a static image. An absent
    /// panel is retained for later probing without consuming a task slot.
    pub fn attach(
        &'static self,
        panel: P,
        config: Config,
        stack: Option<&'static mut [u8]>,
    ) -> Result<(), HalError> {
        self.attach_inner(
            panel,
            config,
            stack,
            #[cfg(feature = "tft-monitor")]
            None,
        )
    }

    /// Use the normal transport and task for a boot console and live view.
    #[cfg(feature = "tft-monitor")]
    pub fn attach_monitor(
        &'static self,
        panel: P,
        config: Config,
        stack: &'static mut [u8],
        monitor: &'static mut monitor::Monitor,
    ) -> Result<(), HalError> {
        self.attach_inner(panel, config, Some(stack), Some(monitor))
    }

    fn attach_inner(
        &'static self,
        panel: P,
        config: Config,
        stack: Option<&'static mut [u8]>,
        #[cfg(feature = "tft-monitor")] monitor: Option<&'static mut monitor::Monitor>,
    ) -> Result<(), HalError> {
        self.state
            .try_with(|slot| {
                if slot.is_some() {
                    return Err(HalError::Busy);
                }
                let state = slot.insert(State {
                    panel,
                    config,
                    mode: config.landscape,
                    online: false,
                    lit: false,
                    stack,
                    worker: false,
                    animation: effects::Animation::default(),
                    #[cfg(feature = "tft-monitor")]
                    monitor,
                });
                self.redraw(state)
            })
            .unwrap_or(Err(HalError::Busy))
    }

    fn redraw(&'static self, state: &mut State<P>) -> Result<(), HalError> {
        state.light(false);
        state.online = false;
        let c = state.config;
        #[cfg(feature = "tft-monitor")]
        if let Some(m) = state.monitor.as_deref_mut() {
            m.select(m.view);
        }
        state.panel.show(state.mode, |emit| {
            #[cfg(feature = "tft-monitor")]
            if state.monitor.is_some() {
                for _ in 0..320 {
                    emit(0x0884, 480);
                }
                return;
            }
            banner::paint(c.chip, c.clock, c.version, emit);
        })?;
        state.animation.reset();
        state.online = true;
        state.light(true);
        if let Some(stack) = state.stack.take() {
            state.worker = self.start(stack).is_ok();
            state.animation.enabled = state.worker;
            // Boot diagnostics must stay visible even if task allocation
            // fails. A static logo needs no task or additional stack.
            #[cfg(feature = "tft-monitor")]
            if !state.worker {
                if let Some(monitor) = state.monitor.take() {
                    monitor.release_external_tile();
                    return self.redraw_static(state);
                }
            }
        }
        Ok(())
    }

    #[cfg(feature = "tft-monitor")]
    fn redraw_static(&self, state: &mut State<P>) -> Result<(), HalError> {
        state.light(false);
        state.online = false;
        let c = state.config;
        state.panel.show(state.mode, |emit| {
            banner::paint(c.chip, c.clock, c.version, emit)
        })?;
        state.online = true;
        state.light(true);
        Ok(())
    }

    fn locked<T>(
        &self,
        f: impl FnOnce(&mut State<P>) -> Result<T, HalError>,
    ) -> Result<T, HalError> {
        let _guard = self
            .access
            .lock(Timeout::from_ms(15))
            .map_err(|_| HalError::Busy)?;
        self.state
            .try_with(|slot| f(slot.as_mut().ok_or(HalError::NotAttached)?))
            .unwrap_or(Err(HalError::Busy))
    }

    /// Poll without waiting on a redraw. Ignore input on the splash, on a
    /// blank screen or during diagnostic scan-direction experiments.
    #[cfg(feature = "tft-monitor")]
    pub fn accepts_touch(&self, page: monitor::Page, calibration: Option<u8>) -> Option<bool> {
        self.state.try_with(|slot| {
            slot.as_ref().is_some_and(|state| {
                state.online
                    && state.lit
                    && state.mode == state.config.landscape
                    && state
                        .monitor
                        .as_deref()
                        .is_some_and(|m| m.accepts_touch(page, calibration))
            })
        })
    }

    /// Borrow the transport for a short transaction such as an SRAM probe,
    /// even if the display itself was absent at boot.
    pub fn with_panel<T>(
        &self,
        f: impl FnOnce(&mut P) -> Result<T, HalError>,
    ) -> Result<T, HalError> {
        self.locked(|state| f(&mut state.panel))
    }

    /// Start a complete redraw of the live monitor while configuring an
    /// optional board-specific observation under the same display lease.
    /// The next frame uses a fresh, coherent Snapshot across all tiles.
    #[cfg(feature = "tft-monitor")]
    pub fn refresh_monitor<R>(
        &self,
        prepare: impl FnOnce(&mut P) -> Result<R, HalError>,
    ) -> Result<R, HalError> {
        self.locked(|state| {
            if !state.online || !state.lit || state.mode != state.config.landscape || !state.worker
            {
                return Err(HalError::NotAttached);
            }
            let monitor = state.monitor.as_deref_mut().ok_or(HalError::Unsupported)?;
            if monitor.view != monitor::View::Live {
                return Err(HalError::Busy);
            }
            let result = prepare(&mut state.panel)?;
            monitor.select(monitor::View::Live);
            Ok(result)
        })
    }

    pub fn command(&'static self, action: &str, out: &mut dyn core::fmt::Write) {
        let result = self.locked(|state| {
            if !state.online && action != "reset" {
                return Err(HalError::NotAttached);
            }
            match action {
                "" => {}
                "on" => state.light(true),
                "off" => state.light(false),
                "fx on" if !state.worker => return Err(HalError::Unsupported),
                "fx on" => state.animation.enabled = true,
                "fx off" => state.animation.enabled = false,
                #[cfg(feature = "tft-monitor")]
                "logo" | "monitor" if state.monitor.is_some() => {
                    let m = state.monitor.as_deref_mut().unwrap();
                    m.select(if action == "logo" {
                        monitor::View::Logo
                    } else {
                        monitor::View::Live
                    });
                }
                "mirror" | "flip" | "reset" => {
                    state.mode = match action {
                        "mirror" => state.mode ^ 0x80,
                        "flip" => state.mode ^ 0xc0,
                        _ => state.config.landscape,
                    };
                    self.redraw(state)?;
                }
                _ => return Err(HalError::InvalidChannel),
            }
            let info = (state.animation.frames, "logo", "dark", "internal");
            #[cfg(feature = "tft-monitor")]
            let info = state
                .monitor
                .as_deref()
                .map(|m| (m.frames, m.view.name(), m.theme(), m.buffer_kind()))
                .unwrap_or(info);
            Ok((state.lit, state.mode, state.animation.enabled, info))
        });
        // Never hold the display bus while writing to a serial console.
        match result {
            Ok((lit, mode, enabled, (frames, view, theme, buffer))) => {
                let lamp = if lit { "on" } else { "off" };
                let fx = if !enabled {
                    "off"
                } else if lit {
                    "on"
                } else {
                    "paused"
                };
                let _ = writeln!(
                    out,
                    "TFT 480x320 RGB565 backlight={} MADCTL={:#04x} fx={} frames={} view={} theme={} buffer={}",
                    lamp, mode, fx, frames, view, theme, buffer
                );
            }
            Err(HalError::InvalidChannel) => {
                let extra = if cfg!(feature = "tft-monitor") {
                    "|monitor|logo"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "Usage: board lcd [on|off|fx on|fx off|mirror|flip|reset{extra}]"
                );
            }
            Err(HalError::Busy) => {
                let _ = writeln!(out, "TFT busy");
            }
            Err(HalError::Unsupported) if action == "fx on" => {
                let _ = writeln!(out, "TFT effects unavailable (clock or task slot)");
            }
            Err(e) => {
                let _ = writeln!(out, "TFT offline: {:?}", e);
            }
        }
    }
}

impl<P: Panel, const PRIO: u8> PeriodicTask for Display<P, PRIO> {
    const NAME: &'static str = "tft_anim";
    const PRIORITY: u8 = PRIO;
    const PERIOD_TICKS: u32 = TICK_RATE_HZ / 25;

    fn step(&self, now: u32) {
        // A theme change needs 80 bounded tiles. Give other bus users a
        // chance between them. Normal updates only touch changed fields.
        let budget = if cfg!(feature = "tft-monitor") {
            80
        } else {
            effects::BATCHES
        };
        for _ in 0..budget {
            if !matches!(self.locked(|s| s.batch(now)), Ok(true)) {
                break;
            }
        }
    }
}

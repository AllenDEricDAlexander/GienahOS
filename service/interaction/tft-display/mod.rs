//! 480×320 GienahOS banner service. The board supplies the display bus,
//! labels and stack. Only the panel adapter knows how to operate the pins.
mod banner;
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
}

impl<P: Panel> State<P> {
    fn light(&mut self, on: bool) {
        self.panel.backlight(on);
        self.lit = on;
    }

    fn batch(&mut self) -> Result<bool, HalError> {
        if !self.online || !self.lit {
            return Ok(false);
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
                });
                self.redraw(state)
            })
            .unwrap_or(Err(HalError::Busy))
    }

    fn redraw(&'static self, state: &mut State<P>) -> Result<(), HalError> {
        state.light(false);
        state.online = false;
        let c = state.config;
        state.panel.show(state.mode, |emit| {
            banner::paint(c.chip, c.clock, c.version, emit);
        })?;
        state.animation.reset();
        state.online = true;
        state.light(true);
        if let Some(stack) = state.stack.take() {
            state.worker = self.start(stack).is_ok();
            state.animation.enabled = state.worker;
        }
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

    /// Borrow the transport for a short transaction such as an SRAM probe,
    /// even if the display itself was absent at boot.
    pub fn with_panel<T>(
        &self,
        f: impl FnOnce(&mut P) -> Result<T, HalError>,
    ) -> Result<T, HalError> {
        self.locked(|state| f(&mut state.panel))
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
            Ok((
                state.lit,
                state.mode,
                state.animation.enabled,
                state.animation.frames,
            ))
        });
        // Never hold the display bus while writing to a serial console.
        match result {
            Ok((lit, mode, enabled, frames)) => {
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
                    "TFT 480x320 RGB565 backlight={} MADCTL={:#04x} fx={} frames={}",
                    lamp, mode, fx, frames
                );
            }
            Err(HalError::InvalidChannel) => {
                let _ = writeln!(
                    out,
                    "Usage: board lcd [on|off|fx on|fx off|mirror|flip|reset]"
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

    fn step(&self, _: u32) {
        for _ in 0..effects::BATCHES {
            if !matches!(self.locked(State::batch), Ok(true)) {
                break;
            }
        }
    }
}

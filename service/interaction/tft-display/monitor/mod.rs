//! Timed power-on console, opal splash, and a live 480×320 status surface.
//! All I/O happens in the caller's tasks. A snapshot never touches a sensor.
mod canvas;
mod paint;
use super::{effects, Config, Panel};
use canvas::{rect, Canvas, Rect, FULL};
use gienah_hal::HalError;

pub const SPLASH_MS: u32 = 3000;
const LINE_MS: u32 = 140;
const LINES: u8 = 10;
const CONSOLE_MS: u32 = LINE_MS * LINES as u32 + 620;
const TILE_PIXELS: usize = 1920; // four full-width scan lines
const MAX_AREAS: usize = 24;

/// Board facts. Flash and RAM counts are byte lengths, not simulated usage.
#[derive(Clone, Copy, Debug)]
pub struct BoardInfo {
    pub reset: &'static str,
    pub flash_used: u32,
    pub flash_total: u32,
    pub static_ram: u32,
    pub ram_total: u32,
    pub nor: Option<&'static str>,
    pub eeprom: bool,
    pub simulated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    /// Sensor name or short calibration progress label from the application.
    pub heading: &'static str,
    pub accel_mg: [i32; 3],
    pub gyro_mdps: [i32; 3],
    pub temp_centi_c: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub mode: &'static str,
    pub led0: bool,
    pub led1: bool,
    pub buzzer: bool,
    pub pressed: u8,
    pub counts: [u32; 4],
    pub light: Option<u8>,
    pub automatic: bool,
    pub dark: bool,
    pub motion: Option<Motion>,
    pub heap_used: u32,
    pub heap_total: u32,
    pub tasks: u8,
    pub task_limit: u8,
    pub watchdog: Option<bool>,
}
impl Snapshot {
    const EMPTY: Self = Self {
        mode: "",
        led0: false,
        led1: false,
        buzzer: false,
        pressed: 0,
        counts: [0; 4],
        light: None,
        automatic: true,
        dark: true,
        motion: None,
        heap_used: 0,
        heap_total: 0,
        tasks: 0,
        task_limit: 0,
        watchdog: None,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Boot,
    Splash,
    Live,
    Logo,
}
impl View {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Splash => "splash",
            Self::Live => "monitor",
            Self::Logo => "logo",
        }
    }
}

struct Areas {
    list: [Rect; MAX_AREAS],
    len: usize,
    pos: usize,
}
impl Areas {
    const fn new() -> Self {
        Self {
            list: [FULL; MAX_AREAS],
            len: 0,
            pos: 0,
        }
    }
    fn clear(&mut self) {
        self.len = 0;
        self.pos = 0;
    }
    fn add(&mut self, r: Rect) {
        if self.len == MAX_AREAS {
            self.len = 0;
            self.add(FULL);
            return;
        }
        self.list[self.len] = r;
        self.len += 1;
    }
    fn next(&self) -> Option<Rect> {
        if self.pos == self.len {
            return None;
        }
        let mut r = self.list[self.pos];
        r.h = r.h.min((TILE_PIXELS / r.w as usize) as i16);
        Some(r)
    }
    fn done(&mut self, height: i16) {
        let r = &mut self.list[self.pos];
        r.y += height;
        r.h -= height;
        if r.h == 0 {
            self.pos += 1;
        }
    }
}

/// Caller-owned static storage. One scratch tile, no framebuffer or heap.
pub struct Monitor {
    source: fn() -> Snapshot,
    board: BoardInfo,
    pub(super) view: View,
    pub(super) frames: u32,
    current: Snapshot,
    seconds: u32,
    elapsed_ms: u32,
    previous_tick: u32,
    stage_start: Option<u32>,
    lines: u8,
    progress: u8,
    motion_tick: u32,
    recent: [Option<u32>; 4],
    highlighted: u8,
    refresh: bool,
    busy: bool,
    animate: bool,
    areas: Areas,
    tile: [u16; TILE_PIXELS],
}

impl Monitor {
    pub const fn new(board: BoardInfo, source: fn() -> Snapshot) -> Self {
        Self {
            source,
            board,
            view: View::Boot,
            frames: 0,
            current: Snapshot::EMPTY,
            seconds: 0,
            elapsed_ms: 0,
            previous_tick: 0,
            stage_start: None,
            lines: 0,
            progress: 0,
            motion_tick: 0,
            recent: [None; 4],
            highlighted: 0,
            refresh: true,
            busy: false,
            animate: false,
            areas: Areas::new(),
            tile: [0; TILE_PIXELS],
        }
    }
    pub(super) fn select(&mut self, view: View) {
        self.view = view;
        self.stage_start = None;
        self.refresh = true;
        self.busy = false;
        self.lines = 0;
        self.progress = 0;
        self.areas.clear();
    }
    pub(super) fn theme(&self) -> &'static str {
        if self.view != View::Live || self.current.dark {
            "dark"
        } else {
            "light"
        }
    }

    fn begin(&mut self, now: u32, anim: &mut effects::Animation) {
        let dt = now.wrapping_sub(self.previous_tick);
        self.previous_tick = now;
        let previous_seconds = self.seconds;
        self.elapsed_ms += dt % 1000;
        self.seconds = self
            .seconds
            .wrapping_add(dt / 1000 + self.elapsed_ms / 1000);
        self.elapsed_ms %= 1000;
        let age = now.wrapping_sub(*self.stage_start.get_or_insert(now));
        if self.view == View::Boot && age >= CONSOLE_MS {
            self.select(View::Splash);
        } else if self.view == View::Splash && age >= SPLASH_MS {
            self.select(View::Live);
        }
        self.areas.clear();
        self.animate = false;
        let mut next = (self.source)();
        match self.view {
            View::Boot => {
                let count = (age / LINE_MS).min(u32::from(LINES)) as u8;
                if !self.refresh && count > self.lines {
                    let start = 45 + 22 * i16::from(self.lines);
                    self.areas
                        .add(rect(0, start, 480, 22 * i16::from(count - self.lines)));
                    if count == LINES {
                        self.areas.add(rect(0, 267, 480, 53));
                    }
                }
                self.lines = count;
            }
            View::Logo | View::Splash => {
                if self.refresh {
                    anim.reset();
                } else {
                    if self.view == View::Splash {
                        // Hold the completed indicator for the last 240 ms.
                        self.progress = (age * 100 / (SPLASH_MS - 240)).min(100) as u8;
                        self.areas.add(rect(67, 264, 349, 18));
                    }
                    self.animate = anim.next().is_some();
                }
            }
            View::Live => {
                let old = &self.current;
                if next.dark != old.dark {
                    self.refresh = true;
                }
                let mut mask = next.pressed;
                for (i, stamp) in self.recent.iter_mut().enumerate() {
                    if next.counts[i] != old.counts[i] {
                        *stamp = Some(now);
                    }
                    if stamp.is_some_and(|start| now.wrapping_sub(start) < 220) {
                        mask |= 1 << i;
                    } else {
                        *stamp = None;
                    }
                }
                if !self.refresh {
                    let a = &mut self.areas;
                    if previous_seconds != self.seconds {
                        a.add(rect(356, 9, 119, 28));
                    }
                    if (next.light, next.automatic) != (old.light, old.automatic) {
                        a.add(rect(182, 6, 159, 33));
                    }
                    if old.mode != next.mode {
                        a.add(rect(118, 49, 101, 32));
                    }
                    if old.led0 != next.led0 || old.mode != next.mode {
                        a.add(rect(12, 83, 24, 25));
                    }
                    if old.led1 != next.led1 {
                        a.add(rect(77, 83, 24, 25));
                    }
                    if old.buzzer != next.buzzer {
                        a.add(rect(142, 83, 24, 25));
                    }
                    for i in 0..4 {
                        let x = 14 + 51 * i as i16;
                        if (self.highlighted ^ mask) & (1 << i) != 0 {
                            a.add(rect(x, 113, 48, 39));
                        }
                        if old.counts[i] != next.counts[i]
                            || (self.highlighted ^ mask) & (1 << i) != 0
                        {
                            a.add(rect(x, 153, 48, 34));
                        }
                    }
                    if old.motion.is_some() == next.motion.is_some()
                        && now.wrapping_sub(self.motion_tick) < 160
                    {
                        next.motion = old.motion;
                    } else {
                        self.motion_tick = now;
                        if old.motion.is_some() != next.motion.is_some() {
                            a.add(rect(228, 45, 252, 150));
                        } else if let (Some(a0), Some(a1)) = (old.motion, next.motion) {
                            if a0.heading != a1.heading {
                                a.add(rect(254, 50, 119, 27));
                            }
                            if a0.temp_centi_c / 10 != a1.temp_centi_c / 10 {
                                a.add(rect(373, 50, 103, 27));
                            }
                            for i in 0..3 {
                                let y = 104 + 28 * i as i16;
                                if a0.accel_mg[i] != a1.accel_mg[i] {
                                    a.add(rect(268, y, 92, 28));
                                }
                                if a0.gyro_mdps[i] / 100 != a1.gyro_mdps[i] / 100 {
                                    a.add(rect(371, y, 103, 28));
                                }
                            }
                        }
                    }
                    if (old.heap_used, old.heap_total) != (next.heap_used, next.heap_total) {
                        a.add(rect(157, 198, 164, 80));
                    }
                    if (old.watchdog, old.tasks, old.task_limit)
                        != (next.watchdog, next.tasks, next.task_limit)
                    {
                        a.add(rect(0, 280, 260, 40));
                    }
                }
                self.highlighted = mask;
            }
        }
        if self.refresh {
            self.areas.clear();
            self.areas.add(FULL);
        }
        self.current = next;
        self.refresh = false;
        self.busy = self.areas.len != 0 || self.animate;
    }

    /// Transfer at most one small tile while the transport lease is held.
    /// A failed transaction never advances the tile or animation cursor.
    pub(super) fn batch<P: Panel>(
        &mut self,
        panel: &mut P,
        now: u32,
        cfg: Config,
        anim: &mut effects::Animation,
    ) -> Result<bool, HalError> {
        if !self.busy {
            self.begin(now, anim);
        }
        if !self.busy {
            return Ok(false);
        }
        if let Some(r) = self.areas.next() {
            let mut c = Canvas {
                area: r,
                pixels: &mut self.tile[..(r.w * r.h) as usize],
            };
            match self.view {
                View::Boot => paint::boot(&mut c, &self.board, cfg, &self.current, self.lines),
                View::Splash | View::Logo => {
                    paint::logo(&mut c, cfg, self.view == View::Splash, self.progress)
                }
                View::Live => paint::live(
                    &mut c,
                    &self.board,
                    cfg,
                    &self.current,
                    self.seconds,
                    self.highlighted,
                ),
            }
            panel.update(|send| send(r.x as u16, r.y as u16, r.w as u16, c.pixels))?;
            self.areas.done(r.h);
        } else if self.animate {
            if let Some((part, t, lit)) = anim.next() {
                panel.update(|send| effects::batch(part, t, lit, send))?;
                self.animate = anim.complete();
            } else {
                self.animate = false;
            }
        }
        self.busy = self.areas.pos < self.areas.len || self.animate;
        if !self.busy {
            self.frames = self.frames.wrapping_add(1);
        }
        Ok(self.busy)
    }
}

#[cfg(test)]
mod tests;

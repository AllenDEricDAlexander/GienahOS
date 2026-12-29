//! Timed power-on console, opal splash, and a live 480×320 status surface.
//! All I/O happens in the caller's tasks. A snapshot never touches a sensor.
mod canvas;
mod controls;
mod paint;
use super::{effects, Config, Panel};
use canvas::{rect, Canvas, Rect, FULL};
pub use controls::{
    calibration_target, hit_test, hit_test_with_link, hit_test_with_vision, navigation_column,
    navigation_column_with_link, Action, BrightnessStore, Controls, DateTime, InputMode, Page,
    Theme,
};
use gienah_hal::HalError;
use gienah_os_core::memory::external::{Buffer, Pool};

pub const SPLASH_MS: u32 = 3000;
const LINE_MS: u32 = 140;
const LINES: u8 = 10;
const CONSOLE_MS: u32 = LINE_MS * LINES as u32 + 620;
// Four full-width scan lines per LCD transfer.
const TILE_PIXELS: usize = 1920;
// External RAM allows twice the render area per paint operation. Keep
// the LCD transfer chunks bounded and use the same internal tile for staging
// or for rendering when the optional RAM bank is absent.
const EXTERNAL_TILE_PIXELS: usize = TILE_PIXELS * 2;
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

/// Current endpoint observations. Remote status fields are optional and
/// must expire independently of the local UART session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkView {
    pub online: bool,
    pub wifi: Option<bool>,
    pub mqtt: Option<bool>,
    pub rssi: Option<i8>,
    pub rtt_ms: Option<u32>,
    /// Age of the latest UART heartbeat, even after link loss.
    pub age_s: Option<u32>,
    /// Age of the current UART session's latest network status report.
    pub gateway_age_s: Option<u32>,
    pub rx_frames: u32,
    pub tx_frames: u32,
    pub rx_bytes: u32,
    pub tx_bytes: u32,
    pub crc_errors: u32,
    pub format_errors: u32,
    pub rx_overflow: u32,
    pub duplicates: u32,
    pub applied: u32,
    pub stale: u32,
    pub retries: Option<u32>,
    pub timeouts: Option<u32>,
    pub recent: [Option<LinkEvent>; 3],
}

impl LinkView {
    fn gateway_report_stale(&self) -> bool {
        self.online && self.gateway_age_s.is_some() && self.wifi.is_none()
    }

    fn metrics(&self) -> [Option<u32>; 12] {
        [
            Some(self.rx_frames),
            Some(self.tx_frames),
            Some(self.crc_errors),
            Some(self.rx_bytes),
            Some(self.tx_bytes),
            Some(self.format_errors),
            Some(self.applied),
            Some(self.duplicates),
            Some(self.rx_overflow),
            self.retries,
            self.timeouts,
            Some(self.stale),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkEvent {
    pub at_s: u32,
    pub seq: u16,
    pub kind: &'static str,
    pub value: u32,
}

#[derive(Clone, Copy)]
pub struct VisionRowReader(pub fn(u8, &mut [u8; 80]) -> bool);

impl core::fmt::Debug for VisionRowReader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("VisionRowReader(..)")
    }
}

impl PartialEq for VisionRowReader {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for VisionRowReader {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisionView {
    pub online: bool,
    pub revision: u32,
    pub frame_id: u16,
    pub mode: u8,
    pub status: u8,
    pub uid: u8,
    pub enroll_step: u8,
    pub db_count: u8,
    pub fps_tenths: u8,
    pub dist: u16,
    pub box_rect: Option<[u8; 4]>,
    pub rx_frames: u32,
    pub rows: Option<VisionRowReader>,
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
    pub panel: Controls,
    pub link: Option<LinkView>,
    pub vision: Option<VisionView>,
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
        panel: Controls::EMPTY,
        link: None,
        vision: None,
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
    fn next(&self, tile_pixels: usize) -> Option<Rect> {
        if self.pos == self.len {
            return None;
        }
        let mut r = self.list[self.pos];
        r.h = r.h.min((tile_pixels / r.w as usize) as i16);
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

/// Caller-owned static storage with an optional managed external render tile.
/// The internal tile stages transfers across exclusive SRAM/LCD bus leases
/// and provides a complete renderer fallback if external memory is absent.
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
    layout_ready: bool,
    busy: bool,
    animate: bool,
    areas: Areas,
    tile: [u16; TILE_PIXELS],
    external_tile: Option<Buffer<'static>>,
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
            layout_ready: false,
            busy: false,
            animate: false,
            areas: Areas::new(),
            tile: [0; TILE_PIXELS],
            external_tile: None,
        }
    }
    /// Allocate the optional larger tile from the OS application-memory
    /// pool before starting the display task.
    pub fn enable_external_tile(&mut self, pool: &'static Pool) -> Result<(), HalError> {
        if self.external_tile.is_some() {
            return Err(HalError::Busy);
        }
        self.external_tile = Some(pool.allocate(EXTERNAL_TILE_PIXELS)?);
        Ok(())
    }

    pub(super) fn release_external_tile(&mut self) {
        self.external_tile = None;
    }

    pub(super) fn buffer_kind(&self) -> &'static str {
        if self.external_tile.is_some() {
            "external"
        } else {
            "internal"
        }
    }

    pub(super) fn select(&mut self, view: View) {
        self.view = view;
        self.layout_ready = false;
        self.stage_start = None;
        self.refresh = true;
        self.busy = false;
        self.lines = 0;
        self.progress = 0;
        self.areas.clear();
    }
    /// Only a complete layout may receive a tap. Continue to accept input
    /// during routine partial updates of numbers and LED previews.
    pub(super) fn accepts_touch(&self, page: Page, calibration: Option<u8>) -> bool {
        self.layout_ready
            && self.view == View::Live
            && (self.current.panel.page, self.current.panel.calibration) == (page, calibration)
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
                if next.dark != old.dark
                    || next.panel.page != old.panel.page
                    || next.panel.calibration != old.panel.calibration
                    || next.link.is_some() != old.link.is_some()
                {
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
                if !self.refresh && next.panel.calibration.is_none() {
                    let a = &mut self.areas;
                    if next.panel.datetime != old.panel.datetime
                        || (next.panel.datetime.is_none() && previous_seconds != self.seconds)
                    {
                        a.add(rect(345, 0, 135, 44));
                    }
                    if (next.light, next.automatic, next.panel.touch_limited)
                        != (old.light, old.automatic, old.panel.touch_limited)
                    {
                        a.add(if next.link.is_some() {
                            rect(168, 0, 176, 44)
                        } else {
                            rect(182, 6, 159, 33)
                        });
                        if next.link.is_some() && next.panel.page == Page::Overview {
                            a.add(rect(0, 44, 147, 38));
                        }
                    }
                    let network = |link: Option<LinkView>| {
                        link.map(|l| {
                            (
                                l.online,
                                l.age_s.is_some(),
                                l.wifi,
                                l.mqtt,
                                l.gateway_report_stale(),
                            )
                        })
                    };
                    if network(next.link) != network(old.link) {
                        a.add(rect(168, 0, 176, 44));
                    }
                    match next.panel.page {
                        Page::Communication => {
                            let (before, after) =
                                (old.link.unwrap_or_default(), next.link.unwrap_or_default());
                            if (before.online, before.age_s, before.rtt_ms)
                                != (after.online, after.age_s, after.rtt_ms)
                            {
                                a.add(rect(0, 44, 164, 72));
                            }
                            if (
                                before.wifi,
                                before.rssi,
                                before.online,
                                before.gateway_report_stale(),
                            ) != (
                                after.wifi,
                                after.rssi,
                                after.online,
                                after.gateway_report_stale(),
                            ) {
                                a.add(rect(164, 44, 156, 72));
                            }
                            if (before.mqtt, before.online, before.gateway_age_s)
                                != (after.mqtt, after.online, after.gateway_age_s)
                            {
                                a.add(rect(320, 44, 160, 72));
                            }
                            for (i, (a0, a1)) in before
                                .metrics()
                                .into_iter()
                                .zip(after.metrics())
                                .enumerate()
                            {
                                if a0 != a1 {
                                    a.add(rect(
                                        12 + 156 * (i % 3) as i16,
                                        116 + 25 * (i / 3) as i16,
                                        144,
                                        25,
                                    ));
                                }
                            }
                            if before.recent != after.recent {
                                a.add(rect(0, 216, 480, 62));
                            }
                        }
                        Page::Overview => {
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
                                    if a0.temp_centi_c != a1.temp_centi_c {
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
                            if (old.heap_used, old.heap_total) != (next.heap_used, next.heap_total)
                            {
                                a.add(rect(157, 195, 164, 53));
                            }
                            if (
                                old.watchdog,
                                old.tasks,
                                old.task_limit,
                                old.panel.mcu_temp_centi_c,
                            ) != (
                                next.watchdog,
                                next.tasks,
                                next.task_limit,
                                next.panel.mcu_temp_centi_c,
                            ) {
                                a.add(rect(0, 248, 480, 30));
                            }
                        }
                        Page::Lights => {
                            let (a0, a1) = (&old.panel, &next.panel);
                            if a0.matrix != a1.matrix {
                                a.add(rect(16, 65, 150, 125));
                            }
                            if a0.lights != a1.lights {
                                a.add(rect(16, 207, 158, 15));
                            }
                            if a0.mode != a1.mode {
                                for mode in [a0.mode, a1.mode] {
                                    if let Some((region, _)) = controls::MODES.get(mode as usize) {
                                        a.add(*region);
                                    }
                                }
                            }
                            if a0.running != a1.running {
                                a.add(controls::RUN);
                            }
                            if (a0.brightness, a0.brightness_store)
                                != (a1.brightness, a1.brightness_store)
                            {
                                a.add(rect(238, 141, 180, 34));
                            }
                            if old.automatic != next.automatic {
                                a.add(rect(188, 181, 280, 35));
                            }
                            if (
                                a0.input_mode,
                                a0.potentiometer,
                                a0.touch_pressed,
                                a0.ir_code,
                            ) != (
                                a1.input_mode,
                                a1.potentiometer,
                                a1.touch_pressed,
                                a1.ir_code,
                            ) {
                                a.add(rect(0, 223, 300, 55));
                            }
                            if a0.knob_linked != a1.knob_linked || a0.input_mode != a1.input_mode {
                                a.add(controls::KNOB);
                            }
                        }
                        Page::Clock => {
                            let (a0, a1) = (&old.panel, &next.panel);
                            if a0.datetime != a1.datetime {
                                a.add(controls::CLOCK_CARD);
                            }
                            if (a0.alarm, a0.alarm_enabled, a0.pending_alarm)
                                != (a1.alarm, a1.alarm_enabled, a1.pending_alarm)
                            {
                                a.add(rect(12, 140, 456, 130));
                            }
                        }
                        Page::EditClock => {
                            let before = old.panel.edit_time.map(DateTime::fields);
                            let after = next.panel.edit_time.map(DateTime::fields);
                            if before.is_some() != after.is_some() {
                                a.add(controls::CLOCK_SAVE);
                            }
                            for (i, field) in controls::EDIT_FIELDS.iter().enumerate() {
                                if before.map(|v| v[i]) != after.map(|v| v[i]) {
                                    a.add(field.value);
                                }
                            }
                        }
                        Page::Vision => {
                            let v0 = old.vision.unwrap_or_default();
                            let v1 = next.vision.unwrap_or_default();
                            if (v0.online, v0.revision, v0.frame_id, v0.box_rect, v0.status)
                                != (v1.online, v1.revision, v1.frame_id, v1.box_rect, v1.status)
                            {
                                a.add(rect(12, 48, 244, 188));
                            }
                            if v0 != v1 {
                                a.add(rect(264, 48, 204, 188));
                                a.add(rect(12, 240, 456, 32));
                            }
                        }
                    }
                }
                self.highlighted = mask;
            }
        }
        if self.refresh {
            self.layout_ready = false;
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
        // Keep Page::Vision renders in the internal tile so VisionRowReader can
        // borrow the external FSMC SRAM framebuffer without a nested bus lease.
        let use_external = self.external_tile.is_some() && self.current.panel.page != Page::Vision;
        let capacity = if use_external {
            EXTERNAL_TILE_PIXELS
        } else {
            TILE_PIXELS
        };
        if let Some(r) = self.areas.next(capacity) {
            let (view, board, current, lines, progress, seconds, highlighted) = (
                self.view,
                &self.board,
                &self.current,
                self.lines,
                self.progress,
                self.seconds,
                self.highlighted,
            );
            if use_external {
                let external = self.external_tile.as_mut().expect("checked external tile");
                let len = (r.w * r.h) as usize;
                external.with_range(0, len, |pixels| {
                    paint_tile(
                        view,
                        board,
                        cfg,
                        current,
                        lines,
                        progress,
                        seconds,
                        highlighted,
                        r,
                        pixels,
                    );
                })?;
                let rows_per_transfer = TILE_PIXELS / r.w as usize;
                for first in (0..r.h as usize).step_by(rows_per_transfer) {
                    let rows = rows_per_transfer.min(r.h as usize - first);
                    let pixels = &mut self.tile[..rows * r.w as usize];
                    external.read(first * r.w as usize, pixels)?;
                    // The external-memory lease ended before starting
                    // the LCD write. No simultaneous NE3/NE4 selection.
                    panel.update(|send| {
                        send(r.x as u16, r.y as u16 + first as u16, r.w as u16, pixels)
                    })?;
                }
            } else {
                let pixels = &mut self.tile[..(r.w * r.h) as usize];
                paint_tile(
                    view,
                    board,
                    cfg,
                    current,
                    lines,
                    progress,
                    seconds,
                    highlighted,
                    r,
                    pixels,
                );
                panel.update(|send| send(r.x as u16, r.y as u16, r.w as u16, pixels))?;
            }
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
            self.layout_ready = true;
            self.frames = self.frames.wrapping_add(1);
        }
        Ok(self.busy)
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn paint_tile(
    view: View,
    board: &BoardInfo,
    cfg: Config,
    current: &Snapshot,
    lines: u8,
    progress: u8,
    seconds: u32,
    highlighted: u8,
    r: Rect,
    pixels: &mut [u16],
) {
    let mut c = Canvas { area: r, pixels };
    match view {
        View::Boot => paint::boot(&mut c, board, cfg, current, lines),
        View::Splash | View::Logo => paint::logo(&mut c, cfg, view == View::Splash, progress),
        View::Live => paint::live(&mut c, board, cfg, current, seconds, highlighted),
    }
}

#[cfg(test)]
mod tests;

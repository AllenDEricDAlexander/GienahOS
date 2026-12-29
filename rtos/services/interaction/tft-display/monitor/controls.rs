//! Application-supplied control state and touch geometry for the monitor.
//! A hit yields an intent. Applying it is the application's responsibility.

use super::canvas::{rect, Rect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Overview,
    Lights,
    Clock,
    EditClock,
    Communication,
    Vision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Auto,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    Off,
    Potentiometer,
    Touch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// Monday = 1, Sunday = 7.
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl DateTime {
    pub(super) fn fields(self) -> [u16; 6] {
        [
            self.year,
            u16::from(self.month),
            u16::from(self.day),
            u16::from(self.hour),
            u16::from(self.minute),
            u16::from(self.second),
        ]
    }
}

/// Local brightness preference state, independent of its active output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrightnessStore {
    Default,
    Pending,
    Saving,
    Saved,
    Error,
    RamOnly,
    KnobLive,
}

impl BrightnessStore {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Pending => "pending",
            Self::Saving => "saving",
            Self::Saved => "saved",
            Self::Error => "error",
            Self::RamOnly => "ram-only",
            Self::KnobLive => "knob-live",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    pub page: Page,
    pub datetime: Option<DateTime>,
    pub edit_time: Option<DateTime>,
    pub mcu_temp_centi_c: Option<i32>,
    /// Logical row-major RGB565 preview of the five-by-five matrix.
    pub matrix: [u16; 25],
    /// Logical eight-LED bitmap.
    pub lights: u8,
    /// Off, on, chase, breathe, pattern (0–4).
    pub mode: u8,
    pub brightness: u8,
    pub brightness_store: BrightnessStore,
    pub running: bool,
    pub potentiometer: Option<u8>,
    pub input_mode: InputMode,
    pub touch_pressed: bool,
    /// The last screen contact had only a usable horizontal coordinate.
    pub touch_limited: bool,
    pub ir_code: Option<u32>,
    pub alarm: Option<(u8, u8)>,
    pub alarm_enabled: bool,
    pub pending_alarm: bool,
    pub knob_linked: bool,
    /// Active calibration point index, 0–3.
    pub calibration: Option<u8>,
}

impl Controls {
    pub const EMPTY: Self = Self {
        page: Page::Overview,
        datetime: None,
        edit_time: None,
        mcu_temp_centi_c: None,
        matrix: [0; 25],
        lights: 0,
        mode: 0,
        brightness: 0,
        brightness_store: BrightnessStore::Default,
        running: false,
        potentiometer: None,
        input_mode: InputMode::Off,
        touch_pressed: false,
        touch_limited: false,
        ir_code: None,
        alarm: None,
        alarm_enabled: false,
        pending_alarm: false,
        knob_linked: false,
        calibration: None,
    };
}
impl Default for Controls {
    fn default() -> Self {
        Self::EMPTY
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Page(Page),
    SetMode(u8),
    AdjustBrightness(i8),
    SetTheme(Theme),
    ToggleRun,
    ToggleAlarm,
    AdjustAlarmHour(i8),
    AdjustAlarmMinute(i8),
    StartCalibration,
    SilenceAlarm,
    ToggleKnob,
    EditClock,
    AdjustClock(u8, i8),
    SaveClock,
    CancelClock,
    VisionToggleRun,
    VisionEnrollNext,
}

// A single source of geometry for drawing and hit testing.
pub(super) const NAV: [(Rect, Page, &str); 3] = [
    (rect(12, 284, 148, 31), Page::Overview, "监测"),
    (rect(166, 284, 148, 31), Page::Lights, "外设控制"),
    (rect(320, 284, 148, 31), Page::Clock, "时间"),
];
// Four equally sized tabs are used when the physical link is enabled.
const LINK_NAV: [(Rect, Page, &str); 4] = [
    (rect(12, 284, 109, 31), Page::Overview, "监测"),
    (rect(128, 284, 109, 31), Page::Lights, "外设控制"),
    (rect(244, 284, 109, 31), Page::Clock, "时间"),
    (rect(360, 284, 108, 31), Page::Communication, "通信"),
];

pub(super) fn navigation(link: bool) -> &'static [(Rect, Page, &'static str)] {
    if link {
        &LINK_NAV
    } else {
        &NAV
    }
}

pub(super) const MODES: [(Rect, &str); 5] = [
    (rect(188, 64, 88, 32), "关闭"),
    (rect(284, 64, 88, 32), "常亮"),
    (rect(380, 64, 88, 32), "流水"),
    (rect(188, 102, 88, 32), "呼吸"),
    (rect(284, 102, 88, 32), "图案"),
];
pub(super) const RUN: Rect = rect(380, 102, 88, 32);
pub(super) const BRIGHT_MINUS: Rect = rect(188, 141, 45, 34);
pub(super) const BRIGHT_PLUS: Rect = rect(423, 141, 45, 34);
pub(super) const THEMES: [(Rect, Theme, &str); 3] = [
    (rect(188, 181, 88, 35), Theme::Auto, "自动"),
    (rect(284, 181, 88, 35), Theme::Light, "明亮"),
    (rect(380, 181, 88, 35), Theme::Dark, "暗色"),
];
pub(super) const KNOB: Rect = rect(306, 233, 162, 37);
pub(super) const ALARM_H_MINUS: Rect = rect(16, 166, 50, 35);
pub(super) const ALARM_H_PLUS: Rect = rect(149, 166, 50, 35);
pub(super) const ALARM_M_MINUS: Rect = rect(281, 166, 50, 35);
pub(super) const ALARM_M_PLUS: Rect = rect(414, 166, 50, 35);
pub(super) const ALARM_TOGGLE: Rect = rect(16, 209, 214, 50);
pub(super) const CALIBRATE: Rect = rect(250, 209, 214, 50);
pub(super) const CLOCK_CARD: Rect = rect(12, 48, 456, 88);
pub(super) const CLOCK_SET: Rect = rect(182, 52, 116, 28);
pub(super) const CLOCK_CANCEL: Rect = rect(12, 233, 222, 37);
pub(super) const CLOCK_SAVE: Rect = rect(246, 233, 222, 37);
pub(super) const VISION_VIEWPORT: Rect = rect(14, 52, 240, 180);
pub(super) const VISION_TOGGLE: Rect = rect(272, 192, 90, 34);
pub(super) const VISION_ENROLL: Rect = rect(370, 192, 90, 34);

pub(super) struct EditField {
    pub card: Rect,
    pub value: Rect,
    pub minus: Rect,
    pub plus: Rect,
    pub label: &'static str,
}
const fn edit_field(x: i16, y: i16, label: &'static str) -> EditField {
    EditField {
        card: rect(x, y, 148, 88),
        value: rect(x + 2, y + 18, 144, 34),
        minus: rect(x + 2, y + 52, 70, 34),
        plus: rect(x + 76, y + 52, 70, 34),
        label,
    }
}
pub(super) const EDIT_FIELDS: [EditField; 6] = [
    edit_field(12, 48, "年"),
    edit_field(166, 48, "月"),
    edit_field(320, 48, "日"),
    edit_field(12, 140, "时"),
    edit_field(166, 140, "分"),
    edit_field(320, 140, "秒"),
];

fn contains(r: Rect, x: i16, y: i16) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

/// Single-axis navigation is confined to the interior of a tab's column.
/// In particular it cannot produce a control action or an editing command.
pub fn navigation_column(x: u16) -> Option<Page> {
    navigation_column_with_link(x, false)
}

pub fn navigation_column_with_link(x: u16, link: bool) -> Option<Page> {
    let x = i16::try_from(x).ok()?;
    navigation(link)
        .iter()
        .find(|(r, _, _)| (r.x + 8..r.x + r.w - 8).contains(&x))
        .map(|(_, page, _)| *page)
}

/// Translate a debounced point in landscape panel coordinates into an intent.
/// During calibration the caller routes points to its calibration procedure.
pub fn hit_test(page: Page, x: u16, y: u16) -> Option<Action> {
    hit_test_with_link(page, x, y, false)
}

pub fn hit_test_with_link(page: Page, x: u16, y: u16, link: bool) -> Option<Action> {
    hit_test_with_vision(page, x, y, link, false)
}

pub fn hit_test_with_vision(
    page: Page,
    x: u16,
    y: u16,
    link: bool,
    vision: bool,
) -> Option<Action> {
    if x >= 480 || y >= 320 {
        return None;
    }
    let (x, y) = (x as i16, y as i16);
    for &(r, target, _) in navigation(link) {
        if contains(r, x, y) {
            if vision && target == Page::Communication && page == Page::Communication {
                return Some(Action::Page(Page::Vision));
            }
            return Some(Action::Page(target));
        }
    }
    match page {
        Page::Overview | Page::Communication => None,
        Page::Vision => [
            (VISION_TOGGLE, Action::VisionToggleRun),
            (VISION_ENROLL, Action::VisionEnrollNext),
        ]
        .into_iter()
        .find_map(|(r, action)| contains(r, x, y).then_some(action)),
        Page::Lights => {
            for (i, (r, _)) in MODES.into_iter().enumerate() {
                if contains(r, x, y) {
                    return Some(Action::SetMode(i as u8));
                }
            }
            for (r, theme, _) in THEMES {
                if contains(r, x, y) {
                    return Some(Action::SetTheme(theme));
                }
            }
            [
                (RUN, Action::ToggleRun),
                (BRIGHT_MINUS, Action::AdjustBrightness(-10)),
                (BRIGHT_PLUS, Action::AdjustBrightness(10)),
                (KNOB, Action::ToggleKnob),
            ]
            .into_iter()
            .find_map(|(r, action)| contains(r, x, y).then_some(action))
        }
        Page::Clock => [
            (CLOCK_CARD, Action::EditClock),
            (ALARM_H_MINUS, Action::AdjustAlarmHour(-1)),
            (ALARM_H_PLUS, Action::AdjustAlarmHour(1)),
            (ALARM_M_MINUS, Action::AdjustAlarmMinute(-1)),
            (ALARM_M_PLUS, Action::AdjustAlarmMinute(1)),
            (ALARM_TOGGLE, Action::ToggleAlarm),
            (CALIBRATE, Action::StartCalibration),
        ]
        .into_iter()
        .find_map(|(r, action)| contains(r, x, y).then_some(action)),
        Page::EditClock => {
            for (index, field) in EDIT_FIELDS.iter().enumerate() {
                if contains(field.minus, x, y) {
                    return Some(Action::AdjustClock(index as u8, -1));
                }
                if contains(field.plus, x, y) {
                    return Some(Action::AdjustClock(index as u8, 1));
                }
            }
            [
                (CLOCK_CANCEL, Action::CancelClock),
                (CLOCK_SAVE, Action::SaveClock),
            ]
            .into_iter()
            .find_map(|(r, action)| contains(r, x, y).then_some(action))
        }
    }
}

pub fn calibration_target(index: u8) -> Option<(u16, u16)> {
    [(30, 30), (450, 30), (450, 290), (30, 290)]
        .get(index as usize)
        .copied()
}

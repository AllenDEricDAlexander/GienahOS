//! Run the firmware renderer, including all partial transfers, on the host.
extern crate std;
use super::*;
use std::{sync::Mutex, vec, vec::Vec};
const BOARD: BoardInfo = BoardInfo {
    reset: "NRST",
    flash_used: 165124,
    flash_total: 524288,
    static_ram: 33792,
    ram_total: 65536,
    nor: Some("GD25Q128"),
    eeprom: true,
    simulated: false,
};
const CONFIG: Config = Config {
    chip: "STM32F103ZET6",
    clock: "72 MHz",
    version: "0.3.0",
    landscape: 0xe0,
};
const FIXTURE: Snapshot = Snapshot {
    mode: "SLOW",
    led0: true,
    led1: false,
    buzzer: false,
    pressed: 0,
    counts: [0, 1, 2, 0],
    light: Some(62),
    automatic: true,
    dark: false,
    motion: Some(Motion {
        heading: "MPU6050",
        accel_mg: [28, -31, 851],
        gyro_mdps: [-2378, -427, -1220],
        temp_centi_c: 2127,
    }),
    heap_used: 2320,
    heap_total: 16384,
    tasks: 6,
    task_limit: 8,
    watchdog: Some(true),
    panel: Controls::EMPTY,
    link: None,
    vision: None,
};
static SOURCE: Mutex<Snapshot> = Mutex::new(FIXTURE);

struct Mock {
    pixels: Vec<u16>,
    writes: usize,
    calls: usize,
    fail: bool,
}
impl Panel for Mock {
    fn show(&mut self, _: u8, _: impl FnOnce(&mut dyn FnMut(u16, u16))) -> Result<(), HalError> {
        unreachable!()
    }
    fn update(&mut self, draw: impl FnOnce(&mut crate::tft::Blit<'_>)) -> Result<(), HalError> {
        if core::mem::take(&mut self.fail) {
            return Err(HalError::Busy);
        }
        let mut transferred = 0;
        draw(&mut |x, y, w, pixels| {
            let w = usize::from(w);
            assert!(
                w > 0 && usize::from(x) + w <= 480 && !pixels.is_empty() && pixels.len() % w == 0
            );
            for (i, row) in pixels.chunks_exact(w).enumerate() {
                let p = (y as usize + i) * 480 + x as usize;
                self.pixels[p..p + w].copy_from_slice(row);
            }
            transferred += pixels.len();
        });
        assert!((1..=2304).contains(&transferred));
        self.writes += transferred;
        self.calls += 1;
        Ok(())
    }
    fn backlight(&mut self, _: bool) {}
}

impl Mock {
    fn draw(&mut self, monitor: &mut Monitor, anim: &mut effects::Animation, now: u32) {
        self.writes = 0;
        self.calls = 0;
        while monitor.batch(self, now, CONFIG, anim).unwrap() {
            assert!(self.calls < 80, "frame exceeded transfer budget");
        }
    }
    fn check_live(&self, m: &Monitor) {
        // Independent, unconditional repaint at a different strip height.
        let mut expected = vec![0; 480 * 320];
        for (index, pixels) in expected.chunks_mut(480 * 10).enumerate() {
            let mut canvas = Canvas {
                area: rect(0, 10 * index as i16, 480, 10),
                pixels,
            };
            paint::live(
                &mut canvas,
                &m.board,
                CONFIG,
                &m.current,
                m.seconds,
                m.highlighted,
            );
        }
        if let Some(i) = expected.iter().zip(&self.pixels).position(|(a, b)| a != b) {
            panic!(
                "stale pixel at ({}, {}) after partial update: expected {:04x}, got {:04x}",
                i % 480,
                i / 480,
                expected[i],
                self.pixels[i]
            );
        }
    }
    fn save(&self, name: &str) {
        if let Some(dir) = std::env::var_os("GIENAH_TFT_PREVIEW_DIR") {
            let data: Vec<u8> = self.pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
            std::fs::write(std::path::PathBuf::from(dir).join(name), data).unwrap();
        }
    }
}

#[test]
fn boot_splash_and_live_dirty_rectangles_match_full_repaints() {
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: true,
    };
    let mut m = Monitor::new(BOARD, || *SOURCE.lock().unwrap());
    let mut anim = effects::Animation::default();
    anim.enabled = true;
    let start: u32 = 0;
    let at = |dt| start.wrapping_add(dt);
    assert_eq!(
        m.batch(&mut lcd, start, CONFIG, &mut anim),
        Err(HalError::Busy)
    );
    assert_eq!(m.frames, 0);
    lcd.draw(&mut m, &mut anim, start);
    for i in 1..=LINES {
        lcd.draw(&mut m, &mut anim, at(u32::from(i) * LINE_MS));
    }
    assert_eq!(m.view, View::Boot);
    lcd.save("console.raw");
    lcd.draw(&mut m, &mut anim, at(CONSOLE_MS));
    assert_eq!(m.view, View::Splash);
    let begin = CONSOLE_MS + 40;
    for n in 0..75 {
        lcd.draw(&mut m, &mut anim, at(begin + 40 * n));
        assert_eq!(m.view, View::Splash);
        if n == 48 {
            lcd.save("splash.raw");
        }
    }
    assert_eq!(anim.frames, 75);
    assert_eq!(m.progress, 100);
    lcd.save("ready.raw");
    let live = begin + SPLASH_MS;
    lcd.draw(&mut m, &mut anim, at(live));
    assert_eq!(m.view, View::Live);
    lcd.check_live(&m);
    lcd.save("day.raw");
    lcd.draw(&mut m, &mut anim, at(live + 40));
    assert_eq!(lcd.writes, 0);
    for (i, mode) in ["SOS", "OFF", "FAST", "DOUBLE", "ON", "SLOW"]
        .iter()
        .enumerate()
    {
        {
            let mut s = SOURCE.lock().unwrap();
            s.mode = mode;
            s.buzzer = i == 0;
            s.led0 = i % 2 == 0;
            s.led1 = i % 3 == 0;
            s.counts[i % 4] += 1;
            s.pressed = 1 << (i % 4);
            s.light = Some((i * 13) as u8);
            s.motion = Some(Motion {
                heading: [
                    "GYRO ZERO",
                    "CAL 0/6",
                    "CAL 1/6",
                    "CAL 4/6",
                    "CAL 5/6",
                    "MPU6050 OK",
                ][i],
                accel_mg: [-2000, 1999, 0],
                gyro_mdps: [-1998049, 1997988, 0],
                temp_centi_c: -1250,
            });
        }
        let now = live + 200 + 500 * i as u32;
        lcd.draw(&mut m, &mut anim, at(now));
        assert!(lcd.writes < 480 * 320 / 2);
        lcd.check_live(&m);
        if i == 0 {
            lcd.save("alarm.raw");
        }
        SOURCE.lock().unwrap().pressed = 0;
        lcd.draw(&mut m, &mut anim, at(now + 240));
        lcd.check_live(&m);
    }
    *SOURCE.lock().unwrap() = Snapshot {
        dark: true,
        light: Some(8),
        ..FIXTURE
    };
    lcd.draw(&mut m, &mut anim, at(live + 3600));
    lcd.check_live(&m);
    lcd.draw(&mut m, &mut anim, at(live + 3840));
    lcd.check_live(&m);
    lcd.save("night.raw");
    *SOURCE.lock().unwrap() = Snapshot {
        dark: true,
        light: None,
        motion: None,
        watchdog: Some(false),
        automatic: false,
        heap_used: 15880,
        tasks: 7,
        counts: [20, 233, u32::MAX, 0],
        ..FIXTURE
    };
    lcd.draw(&mut m, &mut anim, at(live + 4060));
    lcd.check_live(&m);
    lcd.draw(&mut m, &mut anim, at(live + 4320));
    lcd.check_live(&m);
    lcd.save("offline.raw");
    *SOURCE.lock().unwrap() = Snapshot {
        dark: true,
        ..FIXTURE
    };
    lcd.draw(&mut m, &mut anim, at(live + 4500));
    lcd.check_live(&m);
    m.select(View::Logo);
    lcd.draw(&mut m, &mut anim, at(live + 4600));
    lcd.draw(&mut m, &mut anim, at(live + 10000));
    assert_eq!(m.view, View::Logo);
    m.select(View::Live);
    lcd.draw(&mut m, &mut anim, at(live + 10100));
    lcd.check_live(&m);
}

#[test]
fn splash_timeout_and_uptime_survive_tick_wrap() {
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let mut m = Monitor::new(BOARD, || FIXTURE);
    let mut fx = effects::Animation::default();
    let t = u32::MAX - 2500;
    lcd.draw(&mut m, &mut fx, t);
    lcd.draw(&mut m, &mut fx, t + CONSOLE_MS);
    let first = t + CONSOLE_MS + 40;
    lcd.draw(&mut m, &mut fx, first);
    lcd.draw(&mut m, &mut fx, first.wrapping_add(SPLASH_MS - 1));
    assert_eq!(m.view, View::Splash);
    lcd.draw(&mut m, &mut fx, first.wrapping_add(SPLASH_MS));
    assert_eq!(m.view, View::Live);
    assert_eq!(
        m.seconds,
        ((u64::from(first) + u64::from(SPLASH_MS)) / 1000) as u32
    );
}

#[test]
fn touch_intents_match_button_geometry_and_reject_gaps() {
    for page in [Page::Overview, Page::Lights, Page::Clock, Page::EditClock] {
        assert_eq!(hit_test(page, 85, 300), Some(Action::Page(Page::Overview)));
        assert_eq!(hit_test(page, 240, 300), Some(Action::Page(Page::Lights)));
        assert_eq!(hit_test(page, 392, 300), Some(Action::Page(Page::Clock)));
        assert_eq!(hit_test(page, 163, 300), None);
        assert_eq!(hit_test(page, 480, 300), None);
        assert_eq!(hit_test(page, 100, 320), None);
        assert_eq!(hit_test(page, u16::MAX, u16::MAX), None);
    }
    for (index, (x, y)) in [(232, 80), (328, 80), (424, 80), (232, 118), (328, 118)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            hit_test(Page::Lights, x, y),
            Some(Action::SetMode(index as u8))
        );
        assert_eq!(hit_test(Page::Overview, x, y), None);
    }
    assert_eq!(hit_test(Page::Lights, 424, 118), Some(Action::ToggleRun));
    assert_eq!(
        hit_test(Page::Lights, 210, 158),
        Some(Action::AdjustBrightness(-10))
    );
    assert_eq!(
        hit_test(Page::Lights, 445, 158),
        Some(Action::AdjustBrightness(10))
    );
    assert_eq!(
        hit_test(Page::Lights, 232, 200),
        Some(Action::SetTheme(Theme::Auto))
    );
    assert_eq!(
        hit_test(Page::Lights, 328, 200),
        Some(Action::SetTheme(Theme::Light))
    );
    assert_eq!(
        hit_test(Page::Lights, 424, 200),
        Some(Action::SetTheme(Theme::Dark))
    );
    assert_eq!(hit_test(Page::Lights, 387, 252), Some(Action::ToggleKnob));
    assert_eq!(hit_test(Page::Lights, 34, 77), None); // Matrix preview.
    assert_eq!(
        hit_test(Page::Clock, 41, 184),
        Some(Action::AdjustAlarmHour(-1))
    );
    assert_eq!(
        hit_test(Page::Clock, 174, 184),
        Some(Action::AdjustAlarmHour(1))
    );
    assert_eq!(
        hit_test(Page::Clock, 306, 184),
        Some(Action::AdjustAlarmMinute(-1))
    );
    assert_eq!(
        hit_test(Page::Clock, 439, 184),
        Some(Action::AdjustAlarmMinute(1))
    );
    assert_eq!(hit_test(Page::Clock, 123, 235), Some(Action::ToggleAlarm));
    assert_eq!(
        hit_test(Page::Clock, 355, 235),
        Some(Action::StartCalibration)
    );
    assert_eq!(hit_test(Page::Clock, 240, 66), Some(Action::EditClock));
    assert_eq!(hit_test(Page::Clock, 240, 117), Some(Action::EditClock));
    assert_eq!(hit_test(Page::Clock, 240, 136), None);
    for (i, (x, y)) in [
        (49, 117),
        (203, 117),
        (357, 117),
        (49, 209),
        (203, 209),
        (357, 209),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            hit_test(Page::EditClock, x, y),
            Some(Action::AdjustClock(i as u8, -1))
        );
        assert_eq!(
            hit_test(Page::EditClock, x + 74, y),
            Some(Action::AdjustClock(i as u8, 1))
        );
        assert_eq!(hit_test(Page::EditClock, x + 37, y), None);
    }
    assert_eq!(hit_test(Page::EditClock, 86, 90), None);
    assert_eq!(
        hit_test(Page::EditClock, 123, 251),
        Some(Action::CancelClock)
    );
    assert_eq!(hit_test(Page::EditClock, 357, 251), Some(Action::SaveClock));
    assert_eq!(hit_test(Page::EditClock, 240, 251), None);
    assert_eq!(calibration_target(0), Some((30, 30)));
    assert_eq!(calibration_target(1), Some((450, 30)));
    assert_eq!(calibration_target(2), Some((450, 290)));
    assert_eq!(calibration_target(3), Some((30, 290)));
    assert_eq!(calibration_target(4), None);
}

#[test]
fn control_pages_repaint_consistently() {
    const DATE: DateTime = DateTime {
        year: 2026,
        month: 12,
        day: 26,
        weekday: 6,
        hour: 18,
        minute: 42,
        second: 59,
    };
    static INTERACTIVE_SOURCE: Mutex<Snapshot> = Mutex::new(FIXTURE);
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let mut m = Monitor::new(BOARD, || *INTERACTIVE_SOURCE.lock().unwrap());
    let mut anim = effects::Animation::default();
    m.select(View::Live);
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.datetime = Some(DATE);
        s.panel.mcu_temp_centi_c = Some(3275);
    }
    lcd.draw(&mut m, &mut anim, 1000);
    lcd.check_live(&m);
    lcd.save("overview-clock.raw");
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.datetime = Some(DateTime {
            minute: 43,
            second: 0,
            ..DATE
        });
        s.panel.mcu_temp_centi_c = Some(-45);
    }
    lcd.draw(&mut m, &mut anim, 1040);
    assert!(lcd.writes < 480 * 320 / 3);
    lcd.check_live(&m);
    for (now, limited) in [(1050, true), (1060, false)] {
        INTERACTIVE_SOURCE.lock().unwrap().panel.touch_limited = limited;
        lcd.draw(&mut m, &mut anim, now);
        lcd.check_live(&m);
        assert!(lcd.writes < 480 * 44);
        if limited {
            lcd.save("touch-limited.raw");
        }
    }

    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel = Controls {
            page: Page::Lights,
            datetime: Some(DATE),
            mode: 4,
            running: true,
            matrix: core::array::from_fn(|i| [0x07e0, 0xf800, 0x001f, 0xffe0, 0x0000][i % 5]),
            lights: 0b01010101,
            brightness: 58,
            potentiometer: Some(73),
            input_mode: InputMode::Potentiometer,
            ir_code: Some(0x12345678),
            ..Controls::EMPTY
        };
    }
    lcd.draw(&mut m, &mut anim, 1080);
    lcd.check_live(&m);
    lcd.save("lights-day.raw");
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.matrix = [0x1234; 25];
        s.panel.lights ^= 0xff;
        s.panel.mode = 3;
        s.panel.running = false;
        s.panel.brightness = 100;
        s.panel.potentiometer = Some(100);
        s.panel.knob_linked = true;
        s.automatic = false;
        s.panel.ir_code = None;
    }
    lcd.draw(&mut m, &mut anim, 1120);
    assert!(lcd.writes < 480 * 320 / 2);
    lcd.check_live(&m);
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.dark = true;
        s.panel.input_mode = InputMode::Touch;
        s.panel.touch_pressed = true;
    }
    lcd.draw(&mut m, &mut anim, 1160);
    lcd.check_live(&m);
    lcd.save("lights-night.raw");
    for (i, store) in [
        BrightnessStore::Pending,
        BrightnessStore::Saving,
        BrightnessStore::Saved,
        BrightnessStore::Error,
        BrightnessStore::RamOnly,
        BrightnessStore::KnobLive,
    ]
    .into_iter()
    .enumerate()
    {
        INTERACTIVE_SOURCE.lock().unwrap().panel.brightness_store = store;
        lcd.draw(&mut m, &mut anim, 1161 + i as u32);
        lcd.check_live(&m);
        assert!(lcd.writes <= 180 * 34);
    }
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.touch_pressed = false;
    }
    lcd.draw(&mut m, &mut anim, 1200);
    lcd.check_live(&m);

    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.page = Page::Clock;
        s.panel.alarm = Some((7, 15));
    }
    lcd.draw(&mut m, &mut anim, 1240);
    lcd.check_live(&m);
    lcd.save("clock-night.raw");
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel.datetime = Some(DateTime {
            minute: 43,
            second: 0,
            ..DATE
        });
        s.panel.alarm = Some((8, 0));
        s.panel.alarm_enabled = true;
        s.panel.pending_alarm = true;
    }
    lcd.draw(&mut m, &mut anim, 1280);
    assert!(lcd.writes < 480 * 320 * 3 / 4);
    lcd.check_live(&m);
    lcd.save("clock-alarm.raw");
    for i in 0..4 {
        INTERACTIVE_SOURCE.lock().unwrap().panel.calibration = Some(i);
        lcd.draw(&mut m, &mut anim, 1320 + u32::from(i) * 40);
        lcd.check_live(&m);
        lcd.draw(&mut m, &mut anim, 1330 + u32::from(i) * 40);
        assert_eq!(lcd.writes, 0);
    }
    lcd.save("calibration.raw");
    {
        let mut s = INTERACTIVE_SOURCE.lock().unwrap();
        s.panel = Controls {
            page: Page::Clock,
            ..Controls::EMPTY
        };
    }
    lcd.draw(&mut m, &mut anim, 1560);
    lcd.check_live(&m);
    lcd.save("clock-unsynced.raw");
}

#[test]
fn clock_editor_dual_theme_and_field_updates_match_full_repaint() {
    const DRAFT: DateTime = DateTime {
        year: 2026,
        month: 12,
        day: 26,
        weekday: 6,
        hour: 19,
        minute: 57,
        second: 30,
    };
    static EDIT_SOURCE: Mutex<Snapshot> = Mutex::new(Snapshot {
        panel: Controls {
            page: Page::Clock,
            datetime: Some(DRAFT),
            ..Controls::EMPTY
        },
        ..FIXTURE
    });
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let mut m = Monitor::new(BOARD, || *EDIT_SOURCE.lock().unwrap());
    let mut anim = effects::Animation::default();
    m.select(View::Live);
    lcd.draw(&mut m, &mut anim, 1000);
    lcd.check_live(&m);
    lcd.save("clock-set-day.raw");
    {
        let mut s = EDIT_SOURCE.lock().unwrap();
        s.panel.page = Page::EditClock;
        s.panel.edit_time = Some(DRAFT);
    }
    lcd.draw(&mut m, &mut anim, 1020);
    lcd.check_live(&m);
    lcd.save("clock-edit-day.raw");
    lcd.draw(&mut m, &mut anim, 1040);
    assert_eq!(lcd.writes, 0);

    for (i, draft) in [
        DateTime {
            year: 2106,
            ..DRAFT
        },
        DateTime {
            year: 2106,
            month: 10,
            ..DRAFT
        },
        DateTime {
            year: 2106,
            month: 10,
            day: 9,
            ..DRAFT
        },
        DateTime {
            year: 2106,
            month: 10,
            day: 9,
            hour: 23,
            ..DRAFT
        },
        DateTime {
            year: 2106,
            month: 10,
            day: 9,
            hour: 23,
            minute: 1,
            ..DRAFT
        },
        DateTime {
            year: 2106,
            month: 10,
            day: 9,
            hour: 23,
            minute: 1,
            second: 0,
            ..DRAFT
        },
    ]
    .into_iter()
    .enumerate()
    {
        EDIT_SOURCE.lock().unwrap().panel.edit_time = Some(draft);
        lcd.draw(&mut m, &mut anim, 1060 + i as u32 * 20);
        assert!(lcd.writes > 0 && lcd.writes < 5000);
        lcd.check_live(&m);
    }
    EDIT_SOURCE.lock().unwrap().dark = true;
    lcd.draw(&mut m, &mut anim, 1200);
    lcd.check_live(&m);
    lcd.save("clock-edit-night.raw");
    EDIT_SOURCE.lock().unwrap().panel.edit_time = None;
    lcd.draw(&mut m, &mut anim, 1220);
    lcd.check_live(&m);
    lcd.save("clock-edit-empty.raw");
    {
        let mut s = EDIT_SOURCE.lock().unwrap();
        s.panel.page = Page::Clock;
        s.panel.datetime = None;
    }
    lcd.draw(&mut m, &mut anim, 1240);
    lcd.check_live(&m);
    lcd.save("clock-set-empty.raw");
}

#[test]
fn touch_follows_completed_layout_even_after_rejected_transfer() {
    static VIEW: Mutex<Snapshot> = Mutex::new(FIXTURE);
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let mut m = Monitor::new(BOARD, || *VIEW.lock().unwrap());
    let mut anim = effects::Animation::default();
    m.select(View::Live);
    assert!(!m.accepts_touch(Page::Overview, None));
    lcd.draw(&mut m, &mut anim, 20);
    assert!(m.accepts_touch(Page::Overview, None));
    VIEW.lock().unwrap().panel.page = Page::Clock;
    assert!(!m.accepts_touch(Page::Clock, None));
    assert_eq!(m.batch(&mut lcd, 40, CONFIG, &mut anim), Ok(true));
    assert!(!m.accepts_touch(Page::Clock, None));
    assert!(!m.accepts_touch(Page::Overview, None));
    lcd.fail = true;
    assert_eq!(
        m.batch(&mut lcd, 40, CONFIG, &mut anim),
        Err(HalError::Busy)
    );
    assert!(!m.accepts_touch(Page::Clock, None));
    lcd.draw(&mut m, &mut anim, 60);
    assert!(m.accepts_touch(Page::Clock, None));
    VIEW.lock().unwrap().panel.alarm = Some((7, 30));
    assert_eq!(m.batch(&mut lcd, 80, CONFIG, &mut anim), Ok(true));
    assert!(m.accepts_touch(Page::Clock, None));
    lcd.draw(&mut m, &mut anim, 100);
    VIEW.lock().unwrap().panel.calibration = Some(0);
    assert_eq!(m.batch(&mut lcd, 120, CONFIG, &mut anim), Ok(true));
    assert!(!m.accepts_touch(Page::Clock, Some(0)));
    lcd.draw(&mut m, &mut anim, 140);
    assert!(m.accepts_touch(Page::Clock, Some(0)));
    assert!(!m.accepts_touch(Page::Clock, Some(1)));
}

#[test]
fn external_render_tile_matches_internal_and_retries_partial_transfer() {
    use gienah_os_core::memory::external::ExternalRam;
    use std::{
        boxed::Box,
        sync::atomic::{AtomicBool, Ordering},
    };

    struct Ram {
        words: Vec<u16>,
        leased: &'static AtomicBool,
    }

    impl ExternalRam for Ram {
        fn words(&self) -> usize {
            self.words.len()
        }

        fn with_words(
            &mut self,
            offset: usize,
            count: usize,
            access: &mut dyn FnMut(&mut [u16]),
        ) -> Result<(), HalError> {
            assert!(!self.leased.swap(true, Ordering::SeqCst));
            access(&mut self.words[offset..offset + count]);
            self.leased.store(false, Ordering::SeqCst);
            Ok(())
        }
    }

    struct ExclusiveLcd {
        inner: Mock,
        leased: &'static AtomicBool,
        fail_after_one: bool,
    }

    impl Panel for ExclusiveLcd {
        fn show(
            &mut self,
            _: u8,
            _: impl FnOnce(&mut dyn FnMut(u16, u16)),
        ) -> Result<(), HalError> {
            unreachable!()
        }
        fn update(&mut self, draw: impl FnOnce(&mut crate::tft::Blit<'_>)) -> Result<(), HalError> {
            assert!(!self.leased.load(Ordering::SeqCst));
            if self.fail_after_one && self.inner.calls == 1 {
                self.fail_after_one = false;
                return Err(HalError::Busy);
            }
            self.inner.update(draw)
        }
        fn backlight(&mut self, _: bool) {}
    }

    let make_lcd = || Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let leased = Box::leak(Box::new(AtomicBool::new(false)));
    let pool = Box::leak(Box::new(Pool::new()));
    let mut external = Monitor::new(BOARD, || FIXTURE);
    assert_eq!(
        external.enable_external_tile(pool),
        Err(HalError::NotAttached)
    );
    assert_eq!(external.buffer_kind(), "internal");

    let driver = Box::leak(Box::new(Ram {
        words: vec![0xffff; EXTERNAL_TILE_PIXELS * 2],
        leased,
    }));
    pool.attach(driver).unwrap();
    external.enable_external_tile(pool).unwrap();
    assert_eq!(external.buffer_kind(), "external");
    assert_eq!(pool.stats().unwrap().used_bytes, EXTERNAL_TILE_PIXELS * 2);

    let mut lcd = ExclusiveLcd {
        inner: make_lcd(),
        leased,
        fail_after_one: true,
    };
    let mut safe = Monitor::new(BOARD, || FIXTURE);
    let mut expected = make_lcd();
    let mut ext_anim = effects::Animation::default();
    let mut safe_anim = effects::Animation::default();
    assert_eq!(
        external.batch(&mut lcd, 0, CONFIG, &mut ext_anim),
        Err(HalError::Busy)
    );
    assert_eq!(lcd.inner.calls, 1);
    assert_eq!(external.frames, 0);
    assert!(!leased.load(Ordering::SeqCst));

    for time in [
        0,
        CONSOLE_MS,
        CONSOLE_MS + 40,
        CONSOLE_MS + 80,
        CONSOLE_MS + 40 + SPLASH_MS,
    ] {
        expected.draw(&mut safe, &mut safe_anim, time);
        lcd.inner.calls = 0;
        lcd.inner.writes = 0;
        while external
            .batch(&mut lcd, time, CONFIG, &mut ext_anim)
            .unwrap()
        {
            assert!(lcd.inner.calls < 80);
        }
        assert_eq!(&lcd.inner.pixels, &expected.pixels);
    }
    assert_eq!(external.view, View::Live);
    external.release_external_tile();
    assert_eq!(pool.stats().unwrap().used_bytes, 0);
}

#[test]
fn paired_monitor_geometry_and_partial_updates() {
    const LINK: LinkView = LinkView {
        online: true,
        wifi: Some(true),
        mqtt: Some(true),
        rssi: Some(-58),
        rtt_ms: Some(12),
        age_s: Some(0),
        gateway_age_s: Some(0),
        rx_frames: 1382,
        tx_frames: 1101,
        rx_bytes: 125_825,
        tx_bytes: 375_825,
        crc_errors: 2,
        format_errors: 0,
        rx_overflow: 0,
        duplicates: 1,
        applied: 12,
        stale: 1,
        retries: Some(2),
        timeouts: Some(1),
        recent: [
            Some(LinkEvent {
                at_s: 123,
                seq: 1234,
                kind: "SET",
                value: 57,
            }),
            Some(LinkEvent {
                at_s: 111,
                seq: 1233,
                kind: "DUPLICATE",
                value: 51,
            }),
            Some(LinkEvent {
                at_s: 95,
                seq: 0,
                kind: "CRC",
                value: 2,
            }),
        ],
    };
    static PAIR: Mutex<Snapshot> = Mutex::new(Snapshot {
        link: Some(LINK),
        dark: true,
        ..FIXTURE
    });
    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    let mut m = Monitor::new(BOARD, || *PAIR.lock().unwrap());
    let mut anim = effects::Animation::default();
    m.select(View::Live);
    for page in [
        Page::Overview,
        Page::Lights,
        Page::Clock,
        Page::Communication,
    ] {
        for (x, target) in [
            (65, Page::Overview),
            (182, Page::Lights),
            (295, Page::Clock),
            (412, Page::Communication),
        ] {
            assert_eq!(
                hit_test_with_link(page, x, 300, true),
                Some(Action::Page(target))
            );
            assert_eq!(navigation_column_with_link(x, true), Some(target));
        }
        assert_eq!(hit_test_with_link(page, 241, 300, true), None);
        PAIR.lock().unwrap().panel.page = page;
        lcd.draw(&mut m, &mut anim, 1000);
        lcd.check_live(&m);
    }
    lcd.save("paired-link-online.raw");
    {
        let mut s = PAIR.lock().unwrap();
        let link = s.link.as_mut().unwrap();
        link.rx_frames += 1;
        link.tx_bytes += 56;
    }
    lcd.draw(&mut m, &mut anim, 1040);
    assert!(
        lcd.writes <= 7200,
        "two changing metrics should only repaint two cells, got {}",
        lcd.writes
    );
    lcd.check_live(&m);

    let mut stale = LINK;
    stale.gateway_age_s = Some(3);
    stale.wifi = None;
    stale.mqtt = None;
    stale.rssi = None;
    stale.rtt_ms = None;
    stale.retries = None;
    stale.timeouts = None;
    PAIR.lock().unwrap().link = Some(stale);
    lcd.draw(&mut m, &mut anim, 1050);
    lcd.check_live(&m);
    lcd.save("paired-link-stale.raw");
    let mut waiting = stale;
    waiting.gateway_age_s = None;
    PAIR.lock().unwrap().link = Some(waiting);
    lcd.draw(&mut m, &mut anim, 1060);
    lcd.check_live(&m);
    let unbound = LinkView::default();
    PAIR.lock().unwrap().link = Some(unbound);
    lcd.draw(&mut m, &mut anim, 1070);
    lcd.check_live(&m);
    PAIR.lock().unwrap().link = Some(LINK);
    lcd.draw(&mut m, &mut anim, 1075);
    lcd.check_live(&m);

    let mut offline = LINK;
    offline.online = false;
    offline.wifi = None;
    offline.mqtt = None;
    offline.rssi = None;
    offline.rtt_ms = None;
    offline.retries = None;
    offline.timeouts = None;
    offline.age_s = Some(8);
    offline.gateway_age_s = None;
    offline.recent[0] = Some(LinkEvent {
        at_s: 198,
        seq: 0,
        kind: "OFFLINE",
        value: 0,
    });
    PAIR.lock().unwrap().link = Some(offline);
    lcd.draw(&mut m, &mut anim, 1080);
    lcd.check_live(&m);
    lcd.save("paired-link-offline.raw");

    PAIR.lock().unwrap().dark = false;
    lcd.draw(&mut m, &mut anim, 1120);
    lcd.check_live(&m);
    lcd.save("paired-link-day.raw");

    {
        let mut s = PAIR.lock().unwrap();
        s.panel.page = Page::Overview;
        s.dark = true;
        s.link = Some(LINK);
    }
    lcd.draw(&mut m, &mut anim, 1160);
    lcd.check_live(&m);
    lcd.save("paired-overview.raw");
    {
        let mut s = PAIR.lock().unwrap();
        s.light = Some(13);
        s.panel.touch_limited = true;
    }
    lcd.draw(&mut m, &mut anim, 1200);
    lcd.check_live(&m);
    PAIR.lock().unwrap().panel.touch_limited = false;
    lcd.draw(&mut m, &mut anim, 1240);
    lcd.check_live(&m);
    PAIR.lock().unwrap().link = Some(offline);
    lcd.draw(&mut m, &mut anim, 1280);
    lcd.check_live(&m);
}

#[test]
fn paired_qemu_network_identity_and_footer_spacing() {
    // Exercise every localized event name with maximum-width wire values.
    // Missing glyphs panic in the host renderer, as do malformed areas.
    let qemu = BoardInfo {
        simulated: true,
        ..BOARD
    };
    let config = Config {
        clock: "12.5 MHz",
        ..CONFIG
    };
    let mut s = Snapshot {
        panel: Controls {
            page: Page::Communication,
            mcu_temp_centi_c: Some(3013),
            ..Controls::EMPTY
        },
        link: Some(LinkView {
            online: true,
            wifi: Some(true),
            mqtt: Some(true),
            rssi: Some(-100),
            rtt_ms: Some(3),
            age_s: Some(0),
            rx_frames: 18,
            tx_frames: 18,
            rx_bytes: 491,
            tx_bytes: 1413,
            applied: 1,
            retries: Some(0),
            timeouts: Some(0),
            recent: [
                Some(LinkEvent {
                    at_s: 8,
                    seq: 12,
                    kind: "SET",
                    value: 57,
                }),
                Some(LinkEvent {
                    at_s: 4,
                    seq: 2,
                    kind: "MQTT_UP",
                    value: 0,
                }),
                Some(LinkEvent {
                    at_s: 2,
                    seq: 0,
                    kind: "ONLINE",
                    value: 3,
                }),
            ],
            ..LinkView::default()
        }),
        dark: false,
        ..FIXTURE
    };
    let render = |b: &BoardInfo, s: &Snapshot| {
        let mut pixels = vec![0; 480 * 320];
        for (i, strip) in pixels.chunks_mut(480 * 10).enumerate() {
            let mut canvas = Canvas {
                area: rect(0, i as i16 * 10, 480, 10),
                pixels: strip,
            };
            paint::live(&mut canvas, b, config, s, 10, 0);
        }
        pixels
    };

    let simulated = render(&qemu, &s);
    let physical = render(&BOARD, &s);
    // A real radio renders its measured RSSI. QEMU identifies the wired
    // medium without exposing synthetic signal values.
    assert_ne!(simulated, physical);
    s.link.as_mut().unwrap().rssi = Some(-58);
    assert_eq!(render(&qemu, &s), simulated);
    assert_ne!(render(&BOARD, &s), physical);
    s.link.as_mut().unwrap().rssi = Some(i8::MIN);
    let unknown = render(&BOARD, &s);
    s.link.as_mut().unwrap().rssi = None;
    assert_eq!(render(&BOARD, &s), unknown);
    let mut screenshot = Mock {
        pixels: render(&qemu, &s),
        writes: 0,
        calls: 0,
        fail: false,
    };
    screenshot.save("paired-qemu-network.raw");

    for kind in [
        "ONLINE",
        "OFFLINE",
        "SET",
        "REJECTED",
        "DUPLICATE",
        "CRC",
        "FORMAT",
        "OVERFLOW",
        "STALE",
        "TX_BUSY",
        "MQTT_UP",
        "MQTT_DOWN",
        "WIFI_UP",
        "WIFI_DOWN",
        "TIMEOUT",
    ] {
        s.link.as_mut().unwrap().recent[0] = Some(LinkEvent {
            at_s: u32::MAX / 1000,
            seq: u16::MAX,
            kind,
            value: u32::MAX,
        });
        screenshot.pixels = render(&qemu, &s);
        let _ = render(&BOARD, &s);
    }

    s.panel.page = Page::Overview;
    screenshot.pixels = render(&qemu, &s);
    // The widest supported clock label must leave a real blank gutter
    // between its right edge and the NOR status.
    for y in 248..278 {
        let row = &screenshot.pixels[y * 480..(y + 1) * 480];
        assert!(
            row[370..380].iter().all(|value| *value == row[0]),
            "clock/NOR gutter is occupied at row {y}"
        );
    }
    screenshot.save("paired-qemu-overview.raw");
    let offline_nor = BoardInfo { nor: None, ..qemu };
    let pixels = render(&offline_nor, &s);
    for y in 248..278 {
        let row = &pixels[y * 480..(y + 1) * 480];
        assert!(row[370..380].iter().all(|value| *value == row[0]));
    }
}

#[test]
fn vision_page_renders_rgb332_viewport_face_box_and_touch_controls() {
    static VISION_SOURCE: Mutex<Snapshot> = Mutex::new(FIXTURE);
    fn synth_row(ry: u8, out: &mut [u8; 80]) -> bool {
        for (rx, slot) in out.iter_mut().enumerate() {
            *slot = ry.wrapping_mul(3).wrapping_add(rx as u8);
        }
        true
    }

    assert_eq!(
        hit_test_with_vision(Page::Communication, 400, 296, true, true),
        Some(Action::Page(Page::Vision))
    );
    assert_eq!(
        hit_test_with_vision(Page::Vision, 400, 296, true, true),
        Some(Action::Page(Page::Communication))
    );
    assert_eq!(
        hit_test_with_vision(Page::Vision, 310, 208, true, true),
        Some(Action::VisionToggleRun)
    );
    assert_eq!(
        hit_test_with_vision(Page::Vision, 410, 208, true, true),
        Some(Action::VisionEnrollNext)
    );

    let mut lcd = Mock {
        pixels: vec![0; 480 * 320],
        writes: 0,
        calls: 0,
        fail: false,
    };
    *VISION_SOURCE.lock().unwrap() = Snapshot {
        panel: Controls {
            page: Page::Vision,
            ..Controls::EMPTY
        },
        link: Some(LinkView {
            online: true,
            ..Default::default()
        }),
        vision: Some(VisionView {
            online: true,
            revision: 1,
            frame_id: 7,
            mode: 2,
            status: 2,
            uid: 1,
            enroll_step: 0,
            db_count: 2,
            fps_tenths: 185,
            dist: 6420,
            box_rect: Some([18, 12, 26, 32]),
            rx_frames: 68,
            rows: Some(VisionRowReader(synth_row)),
        }),
        ..FIXTURE
    };
    let mut m = Monitor::new(BOARD, || *VISION_SOURCE.lock().unwrap());
    let mut anim = effects::Animation::default();
    let ready = CONSOLE_MS + SPLASH_MS + 100;
    m.view = View::Live;
    m.refresh = true;
    lcd.draw(&mut m, &mut anim, ready);
    lcd.check_live(&m);

    // Partial update when face box moves and revision increments.
    {
        let mut s = VISION_SOURCE.lock().unwrap();
        let v = s.vision.as_mut().unwrap();
        v.revision = 2;
        v.status = 3;
        v.uid = 0;
        v.box_rect = Some([24, 14, 24, 30]);
    }
    lcd.draw(&mut m, &mut anim, ready + 100);
    lcd.check_live(&m);
}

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

//! Logical RGB and discrete LED effects. The preview uses full-scale RGB565.
//! Only the final board frame is scaled to the USB-powered module's budget.
use gienah_os_core::hal::HalError;
use gienah_service::tft::monitor::Controls;

pub trait LightOutputs: Send + 'static {
    fn write(&mut self, pixels: &[[u8; 3]; 25], bar: u8) -> Result<(), HalError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Bar {
    Follow,
    Chase,
    Level,
    Fixed(u8),
}

pub(super) struct Lights {
    pub serpentine: bool,
    pub bar: Bar,
    pub error: Option<HalError>,
    pub frames: u32,
    phase: u32,
    last_tick: Option<u32>,
    last_alert: Option<bool>,
    match_until: Option<u32>,
}

fn wheel(step: u8) -> [u8; 3] {
    let i = (step % 85) * 3;
    match step / 85 {
        0 => [255 - i, i, 0],
        1 => [0, 255 - i, i],
        2 => [i, 0, 255 - i],
        _ => [255, 0, 0],
    }
}
fn rgb565([r, g, b]: [u8; 3]) -> u16 {
    (u16::from(r >> 3) << 11) | (u16::from(g >> 2) << 5) | u16::from(b >> 3)
}
fn dim(c: [u8; 3], pct: u8) -> [u8; 3] {
    c.map(|n| ((u16::from(n) * u16::from(pct) + 50) / 100) as u8)
}
fn level(pct: u8) -> u8 {
    let count = (u16::from(pct) * 8 + 50) / 100;
    ((1u16 << count) - 1) as u8
}
impl Lights {
    pub fn new() -> Self {
        Self {
            serpentine: false,
            bar: Bar::Follow,
            error: None,
            frames: 0,
            phase: 0,
            last_tick: None,
            last_alert: None,
            match_until: None,
        }
    }

    pub fn pulse_match(&mut self, now: u32) {
        self.match_until = Some(now.wrapping_add(1200));
        self.last_tick = None;
    }

    pub fn render(
        &mut self,
        now: u32,
        view: &mut Controls,
        signals: (bool, bool, bool),
        leds: &mut impl LightOutputs,
    ) {
        let (sos, alarm, on) = signals;
        let alert = (sos || alarm).then_some(on);
        let elapsed = now.wrapping_sub(self.last_tick.unwrap_or(now));
        if self.last_tick.is_some() && elapsed < 50 && alert == self.last_alert {
            return;
        }
        self.last_tick = Some(now);
        self.last_alert = alert;
        if view.running && alert.is_none() {
            // All animation periods divide 24 minutes, including the colour wheel.
            self.phase = (self.phase + elapsed % 1_440_000) % 1_440_000;
        }
        let phase = self.phase;
        let step = (phase / 150) as usize;
        let mut frame = [[0; 3]; 25];
        let breath = (phase % 3200).abs_diff(1600);
        let breath = (6 + breath * 47 / 800) as u8;
        let hue = (phase / 25) as u8;
        if let Some(until) = self.match_until {
            if until.wrapping_sub(now) as i32 <= 0 {
                self.match_until = None;
            }
        }
        let match_badge = alert.is_none() && self.match_until.is_some();
        let brightness = if alert.is_some() || match_badge {
            view.brightness.max(36)
        } else {
            view.brightness
        };
        for i in 0usize..25 {
            let x = i % 5;
            let y = i / 5;
            let radius = x.abs_diff(2usize) + y.abs_diff(2);
            let color = match alert {
                Some(false) => [0; 3],
                Some(true) if sos => [255, 8, 2],
                Some(true) => [255, 144, 12],
                None if match_badge => {
                    // 5x5 checkmark badge on confirmed face recognition match.
                    if matches!(i, 9 | 13 | 15 | 17 | 21) {
                        [16, 245, 160]
                    } else {
                        [0, 18, 12]
                    }
                }
                None => match view.mode {
                    1 => [0, 202, 240],
                    2 => {
                        let j = if y % 2 == 0 { i } else { y * 5 + 4 - x };
                        let distance = (step + 25 - j) % 25;
                        let intensity =
                            [100, 78, 56, 34, 15, 6].get(distance).copied().unwrap_or(0);
                        dim(wheel(hue.wrapping_add(j as u8 * 10)), intensity)
                    }
                    3 => dim([15, 130, 255], breath),
                    4 if radius == 2 => wheel(hue.wrapping_add((x * 19 + y * 13) as u8)),
                    4 if radius == 0 => [155, 228, 255],
                    _ => [0; 3],
                },
            };
            let logical = dim(color, brightness);
            view.matrix[i] = rgb565(logical);
            let physical = if self.serpentine && y % 2 != 0 {
                y * 5 + 4 - x
            } else {
                i
            };
            // 24/255 hard limit even with the knob and UI both at maximum.
            frame[physical] = logical.map(|n| ((u16::from(n) * 24 + 127) / 255) as u8);
        }

        let chase = 1u8.rotate_left((step % 8) as u32);
        view.lights = match alert {
            Some(true) => 0xff,
            Some(false) => 0,
            None => match self.bar {
                Bar::Fixed(value) => value,
                Bar::Level => level(view.potentiometer.unwrap_or(view.brightness)),
                Bar::Chase => chase,
                Bar::Follow if brightness == 0 => 0,
                Bar::Follow => match view.mode {
                    1 => 0xff,
                    2 => chase,
                    3 => level(breath),
                    4 => {
                        let pair = 1u8 << ((step % 6).abs_diff(3));
                        pair | pair.reverse_bits()
                    }
                    _ => 0,
                },
            },
        };
        self.error = leds.write(&frame, view.lights).err();
        if self.error.is_none() {
            self.frames = self.frames.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Output([[u8; 3]; 25], u8);
    impl LightOutputs for Output {
        fn write(&mut self, rgb: &[[u8; 3]; 25], mask: u8) -> Result<(), HalError> {
            self.0 = *rgb;
            self.1 = mask;
            assert!(rgb.iter().flatten().all(|c| *c <= 24));
            Ok(())
        }
    }
    #[test]
    fn emergency_tracks_led_overrides_pause_and_restores_pattern() {
        let mut lights = Lights::new();
        let mut view = Controls {
            mode: 4,
            brightness: 100,
            ..Controls::EMPTY
        };
        let mut out = Output::default();
        let ordinary = (false, false, false);
        lights.render(0, &mut view, ordinary, &mut out);
        let before = out.0;
        assert_eq!(before.iter().filter(|p| **p != [0; 3]).count(), 9);
        lights.render(5, &mut view, (true, false, true), &mut out);
        assert_eq!(out.1, 255);
        assert!(out.0.iter().all(|p| p[0] > p[1]));
        lights.render(10, &mut view, (true, false, false), &mut out);
        assert_eq!(out.1, 0);
        assert_eq!(out.0, [[0; 3]; 25]);
        lights.render(20, &mut view, ordinary, &mut out);
        assert_eq!(out.0, before);
    }
    #[test]
    fn chase_and_gauge_cover_all_eight_outputs_and_wrap() {
        let mut lights = Lights::new();
        let mut view = Controls {
            running: true,
            mode: 2,
            brightness: 100,
            ..Controls::EMPTY
        };
        let mut out = Output::default();
        for i in 0..8 {
            lights.render(
                (u32::MAX - 600).wrapping_add(i * 150),
                &mut view,
                (false, false, false),
                &mut out,
            );
            assert_eq!(out.1, 1 << i);
        }
        lights.bar = Bar::Level;
        assert_eq!((level(0), level(50), level(100)), (0, 15, 255));
        for i in 0..1000 {
            view.mode = (i % 5) as u8;
            lights.render(i * 50, &mut view, (false, false, false), &mut out);
        }
    }
}

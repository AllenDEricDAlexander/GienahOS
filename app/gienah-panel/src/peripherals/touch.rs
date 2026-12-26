//! Resistive touch policy in panel coordinates. Fit both axes from opposing
//! edges, retaining axis swap, sign and the small skew of the installed glass.
use gienah_service::tft::monitor::calibration_target;

pub type Points = [(u16, u16); 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchSample {
    Up,
    Noise,
    Down(u16, u16),
}
pub trait TouchScreen: Send + 'static {
    const DEFAULT_POINTS: Points;
    fn sample(&mut self) -> TouchSample;
}

type Vector = (i32, i32);
fn cross(a: Vector, b: Vector) -> i64 {
    i64::from(a.0) * i64::from(b.1) - i64::from(a.1) * i64::from(b.0)
}

#[derive(Clone, Copy)]
pub(super) struct Mapping {
    pub points: Points,
    origin: Vector,
    horizontal: Vector,
    vertical: Vector,
}

impl Mapping {
    pub fn fit(points: Points) -> Option<Self> {
        if !points
            .iter()
            .all(|&(x, y)| (16..4080).contains(&x) && (16..4080).contains(&y))
        {
            return None;
        }
        let [a, b, c, d] = points.map(|(x, y)| (i32::from(x), i32::from(y)));
        let origin = (a.0 + b.0 + c.0 + d.0, a.1 + b.1 + c.1 + d.1);
        let horizontal = (b.0 + c.0 - a.0 - d.0, b.1 + c.1 - a.1 - d.1);
        let vertical = (c.0 + d.0 - a.0 - b.0, c.1 + d.1 - a.1 - b.1);
        // Four well-separated corners must form a parallelogram. Reject a
        // duplicate, an accidental fifth finger or a crossing order.
        if cross(horizontal, vertical).abs() < 8_000_000
            || (a.0 + c.0 - b.0 - d.0).abs() > 400
            || (a.1 + c.1 - b.1 - d.1).abs() > 400
        {
            return None;
        }
        let map = Self {
            points,
            origin,
            horizontal,
            vertical,
        };
        for (i, p) in points.iter().enumerate() {
            let (x, y) = map.position(*p)?;
            let (tx, ty) = calibration_target(i as u8)?;
            if x.abs_diff(tx) > 16 || y.abs_diff(ty) > 16 {
                return None;
            }
        }
        Some(map)
    }

    pub fn position(&self, raw: (u16, u16)) -> Option<(u16, u16)> {
        let p = (
            i32::from(raw.0) * 4 - self.origin.0,
            i32::from(raw.1) * 4 - self.origin.1,
        );
        let det = cross(self.horizontal, self.vertical);
        let (ax, ay) = calibration_target(0)?;
        let (bx, by) = calibration_target(2)?;
        let screen = |value: i64, start: u16, end: u16| {
            i64::from(start + end) / 2 + value * i64::from(end - start) / (2 * det)
        };
        let x = screen(cross(p, self.vertical), ax, bx);
        let y = screen(cross(self.horizontal, p), ay, by);
        ((-18..498).contains(&x) && (-18..338).contains(&y))
            .then_some((x.clamp(0, 479) as u16, y.clamp(0, 319) as u16))
    }
}

#[derive(Default)]
pub(super) struct Press {
    down: bool,
    candidate: Option<(u16, u16)>,
    count: u8,
    released: u8,
}

impl Press {
    /// A held contact generates a single intent even across a page change.
    /// A noisy conversion cannot re-arm the gesture.
    pub fn sample(&mut self, sample: TouchSample, calibrating: bool) -> Option<(u16, u16)> {
        match sample {
            TouchSample::Up => {
                self.candidate = None;
                self.released = self.released.saturating_add(1);
                if self.released >= 3 {
                    self.down = false;
                }
                None
            }
            TouchSample::Noise => {
                self.released = 0;
                self.candidate = None;
                None
            }
            TouchSample::Down(x, y) => {
                self.released = 0;
                if self.down {
                    return None;
                }
                let mut point = (x, y);
                if let Some((px, py)) = self
                    .candidate
                    .filter(|&(px, py)| px.abs_diff(x) <= 130 && py.abs_diff(y) <= 130)
                {
                    self.count += 1;
                    point = (
                        ((u32::from(px) + u32::from(x)) / 2) as u16,
                        ((u32::from(py) + u32::from(y)) / 2) as u16,
                    );
                } else {
                    self.count = 1;
                }
                self.candidate = Some(point);
                if self.count >= if calibrating { 4 } else { 2 } {
                    self.down = true;
                    return self.candidate.take();
                }
                None
            }
        }
    }
    pub fn inhibit(&mut self) {
        self.down = true;
        self.released = 0;
        self.candidate = None;
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Calibration {
    pub index: u8,
    pub points: Points,
    pub last: u32,
}
impl Calibration {
    pub fn started(now: u32) -> Self {
        Self {
            last: now,
            ..Self::default()
        }
    }
    pub fn insert(&mut self, now: u32, point: (u16, u16)) -> bool {
        self.last = now;
        self.points[self.index as usize] = point;
        self.index += 1;
        self.index == 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measured_panel_swaps_axes_and_reverses_x() {
        let points = [(733, 3592), (885, 586), (3581, 660), (3488, 3615)];
        let map = Mapping::fit(points).unwrap();
        let (x, y) = map.position((2203, 2168)).unwrap();
        assert!(x.abs_diff(240) < 11 && y.abs_diff(160) < 8);
        assert_eq!(map.position((0, 0)), None);
        assert!(Mapping::fit([points[0]; 4]).is_none());
        assert!(Mapping::fit([points[0], points[3], points[1], points[2]]).is_none());
        assert!(Mapping::fit([(100, 100), (3500, 100), (3500, 3500), (1750, 3500)]).is_none());
    }
    #[test]
    fn screen_extremes_are_reachable_in_both_orientations() {
        let m = Mapping::fit([(840, 3490), (840, 550), (2920, 550), (2920, 3490)]).unwrap();
        for (x, y) in [(0, 0), (479, 319), (240, 160), (223, 296), (451, 156)] {
            assert_eq!(m.position((600 + y * 8, 3700 - x * 7)), Some((x, y)));
        }
        let other = Mapping::fit([(300, 400), (3800, 400), (3800, 3700), (300, 3700)]).unwrap();
        assert_eq!(other.position((2050, 2050)), Some((240, 160)));
    }
    #[test]
    fn press_requires_debounce_and_release() {
        let mut p = Press::default();
        let down = TouchSample::Down(950, 1222);
        assert_eq!(p.sample(down, false), None);
        assert_eq!(p.sample(down, false), Some((950, 1222)));
        for s in [down, TouchSample::Up, TouchSample::Noise, down, down] {
            assert!(p.sample(s, false).is_none());
        }
        for _ in 0..3 {
            p.sample(TouchSample::Up, false);
        }
        for _ in 0..3 {
            assert_eq!(p.sample(down, true), None);
        }
        assert_eq!(p.sample(down, true), Some((950, 1222)));
    }
}

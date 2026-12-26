//! Resistive touch policy in panel coordinates. Fit both axes from opposing
//! edges, retaining axis swap, sign and the small skew of the installed glass.
use gienah_drivers::xpt2046::Contact;
use gienah_service::tft::monitor::{calibration_target, navigation_column_with_link, Page};

pub type Points = [(u16, u16); 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchSample {
    Up,
    Noise,
    Down(u16, u16),
    SaturatedX(Contact),
}

impl TouchSample {
    pub fn from_contact(c: Contact) -> Self {
        if let Some((x, y)) = c.position() {
            Self::Down(x, y)
        } else if c.pressure_saturated() && c.x >= 3000 && (16..4080).contains(&c.y) {
            // X and both pressure measurements share the X- drive path.
            // Raw Y can remain usable across the width of the Z400 display.
            Self::SaturatedX(c)
        } else {
            Self::Noise
        }
    }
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

    /// Raw Y alone can select a column only if the top and bottom
    /// calibration edges agree. Never invent a vertical coordinate.
    fn column(&self, raw_y: u16) -> Option<Page> {
        let [a, b, c, d] = self.points;
        let left = i32::from(calibration_target(0)?.0);
        let right = i32::from(calibration_target(1)?.0);
        let project = |start: u16, end: u16| {
            let width = i32::from(end) - i32::from(start);
            if width.abs() < 1000 {
                return None;
            }
            let x = left + (i32::from(raw_y) - i32::from(start)) * (right - left) / width;
            navigation_column_with_link(u16::try_from(x).ok()?, cfg!(feature = "panel-link"))
        };
        let top = project(a.1, b.1)?;
        (top == project(d.1, c.1)?).then_some(top)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gesture {
    Point(u16, u16),
    Navigate(Page),
}

struct Hold {
    page: Page,
    since: u32,
    last: u32,
    samples: u8,
}

#[derive(Default)]
pub(super) struct Press {
    down: bool,
    candidate: Option<(u16, u16)>,
    count: u8,
    released: u8,
    limited: bool,
    hold: Option<Hold>,
}

impl Press {
    pub fn limited_contact(&self) -> bool {
        self.hold.as_ref().is_some_and(|h| h.samples >= 3)
    }

    /// A held contact generates a single intent even across a page change.
    /// A noisy conversion cannot re-arm the gesture.
    pub fn sample(
        &mut self,
        sample: TouchSample,
        now: u32,
        map: &Mapping,
        calibrating: bool,
    ) -> Option<Gesture> {
        match sample {
            TouchSample::Up => {
                self.candidate = None;
                self.hold = None;
                self.released = self.released.saturating_add(1);
                if self.released >= 3 {
                    self.down = false;
                    self.limited = false;
                }
                None
            }
            TouchSample::Noise => {
                self.released = 0;
                self.candidate = None;
                None
            }
            TouchSample::SaturatedX(contact) => {
                self.released = 0;
                self.candidate = None;
                if self.down || calibrating {
                    self.hold = None;
                    return None;
                }
                // If the failed axis briefly recovers while sliding, do not
                // accidentally arm a button under the same contact.
                self.limited = true;
                let Some(page) = map.column(contact.y) else {
                    self.hold = None;
                    return None;
                };
                let hold = self.hold.get_or_insert(Hold {
                    page,
                    since: now,
                    last: now,
                    samples: 0,
                });
                if hold.page != page || now.wrapping_sub(hold.last) > 70 {
                    hold.page = page;
                    hold.since = now;
                    hold.samples = 0;
                }
                hold.last = now;
                hold.samples = hold.samples.saturating_add(1);
                if hold.samples >= 12 && now.wrapping_sub(hold.since) >= 400 {
                    self.inhibit();
                    return Some(Gesture::Navigate(page));
                }
                None
            }
            TouchSample::Down(x, y) => {
                self.released = 0;
                self.hold = None;
                if self.down || self.limited {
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
                    return Some(Gesture::Point(point.0, point.1));
                }
                None
            }
        }
    }
    pub fn inhibit(&mut self) {
        self.down = true;
        self.released = 0;
        self.candidate = None;
        self.hold = None;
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
    const PANEL: Points = [(733, 3592), (885, 586), (3581, 660), (3488, 3615)];

    fn bad(y: u16) -> TouchSample {
        TouchSample::from_contact(Contact {
            x: 4091,
            y,
            z1: 4087,
            z2: 4091,
        })
    }

    #[test]
    fn measured_panel_swaps_axes_and_reverses_x() {
        let points = PANEL;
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
        assert_eq!(other.column(2050), None);
    }
    #[test]
    fn press_requires_debounce_and_release() {
        let mut p = Press::default();
        let map = Mapping::fit(PANEL).unwrap();
        let down = TouchSample::Down(950, 1222);
        assert_eq!(p.sample(down, 0, &map, false), None);
        assert_eq!(
            p.sample(down, 10, &map, false),
            Some(Gesture::Point(950, 1222))
        );
        for s in [down, TouchSample::Up, TouchSample::Noise, down, down] {
            assert!(p.sample(s, 20, &map, false).is_none());
        }
        for _ in 0..3 {
            p.sample(TouchSample::Up, 30, &map, false);
        }
        for _ in 0..3 {
            assert_eq!(p.sample(down, 40, &map, true), None);
        }
        assert_eq!(
            p.sample(down, 50, &map, true),
            Some(Gesture::Point(950, 1222))
        );
    }

    #[test]
    fn damaged_axis_requires_a_hold_in_one_column_and_a_release_between_pages() {
        let mut press = Press::default();
        let map = Mapping::fit(PANEL).unwrap();
        let start = u32::MAX - 120;
        let points = if cfg!(feature = "panel-link") {
            &[
                (3310, Page::Overview),
                (2500, Page::Lights),
                (1680, Page::Clock),
                (870, Page::Communication),
            ][..]
        } else {
            &[
                (3200, Page::Overview),
                (2155, Page::Lights),
                (910, Page::Clock),
            ][..]
        };
        for &(y, page) in points {
            for t in (0..400).step_by(10) {
                assert_eq!(
                    press.sample(bad(y), start.wrapping_add(t), &map, false),
                    None
                );
            }
            assert_eq!(
                press.sample(bad(y), start.wrapping_add(400), &map, false),
                Some(Gesture::Navigate(page))
            );
            for t in (410..980).step_by(10) {
                assert_eq!(
                    press.sample(bad(2155), start.wrapping_add(t), &map, false),
                    None
                );
            }
            for _ in 0..3 {
                press.sample(TouchSample::Up, 900, &map, false);
            }
        }
    }

    #[test]
    fn short_unstable_and_calibration_contacts_cannot_navigate() {
        let mut press = Press::default();
        let map = Mapping::fit(PANEL).unwrap();
        for t in (0..1300).step_by(10) {
            let input = match t {
                0..=190 => bad(2155),
                200..=430 => bad(910), // another column
                440..=550 => TouchSample::Noise,
                560..=800 => bad(910),              // interrupted hold
                810..=940 => bad(2650),             // between columns
                _ => TouchSample::Down(2203, 2168), // a transient recovery during a drag
            };
            assert_eq!(press.sample(input, t, &map, false), None);
        }
        for t in (1300..1330).step_by(10) {
            press.sample(TouchSample::Up, t, &map, false);
        }
        for t in (1330..1940).step_by(10) {
            assert_eq!(press.sample(bad(2155), t, &map, true), None);
        }
    }
}

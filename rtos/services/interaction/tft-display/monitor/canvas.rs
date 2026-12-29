//! Small, clipped RGB565 drawing surface. Each glyph has a 4-bit coverage
//! mask in Flash. The same pixels can therefore be drawn on either palette.
use core::fmt;
const FONT: &[u8] = include_bytes!("../assets/monitor.fnt");

#[derive(Copy, Clone, Debug)]
#[repr(u32)]
pub(super) enum Font {
    Mono,
    Number,
    Label,
    Brand,
    Clock,
}

pub(super) struct Line {
    text: [u8; 64],
    used: usize,
}
impl Line {
    pub(super) fn new(args: fmt::Arguments<'_>) -> Self {
        use fmt::Write;
        let mut line = Self {
            text: [0; 64],
            used: 0,
        };
        let _ = line.write_fmt(args);
        line
    }
    pub(super) fn text(&self) -> &str {
        core::str::from_utf8(&self.text[..self.used]).unwrap_or("")
    }
}
impl fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let next = self.used + s.len();
        let dest = self.text.get_mut(self.used..next).ok_or(fmt::Error)?;
        dest.copy_from_slice(s.as_bytes());
        self.used = next;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(super) struct Rect {
    pub x: i16,
    pub y: i16,
    pub w: i16,
    pub h: i16,
}
pub(super) const fn rect(x: i16, y: i16, w: i16, h: i16) -> Rect {
    Rect { x, y, w, h }
}
pub(super) const FULL: Rect = rect(0, 0, 480, 320);

pub(super) const fn rgb(hex: u32) -> u16 {
    (((hex >> 8) & 0xf800) | ((hex >> 5) & 0x07e0) | ((hex >> 3) & 31)) as u16
}

fn blend(base: u16, fg: u16, alpha: u8) -> u16 {
    if alpha == 15 {
        return fg;
    }
    if alpha == 0 {
        return base;
    }
    let weight = u32::from(alpha) + u32::from(alpha >= 8);
    let expand = |c: u16| u32::from(c & 0xf81f) | (u32::from(c & 0x7e0) << 16);
    let pixel = (expand(base) * (16 - weight) + expand(fg) * weight) >> 4;
    (pixel as u16 & 0xf81f) | ((pixel >> 16) as u16 & 0x7e0)
}

struct Glyph {
    mask: &'static [u8],
    left: i16,
    top: i16,
    width: i16,
    height: i16,
    advance: i16,
}

impl Font {
    fn find(self, c: char) -> Option<Glyph> {
        let key = (self as u32) << 16 | c as u32;
        let n = u16::from_le_bytes([FONT[0], FONT[1]]) as usize;
        let (mut lo, mut hi) = (0, n);
        while lo < hi {
            let i = (lo + hi) / 2;
            let pos = 2 + 11 * i;
            let h = &FONT[pos..pos + 11];
            match u32::from_le_bytes([h[0], h[1], h[2], h[3]]).cmp(&key) {
                core::cmp::Ordering::Less => lo = i + 1,
                core::cmp::Ordering::Greater => hi = i,
                core::cmp::Ordering::Equal => {
                    let offset = u16::from_le_bytes([h[4], h[5]]) as usize;
                    return Some(Glyph {
                        mask: &FONT[2 + 11 * n + offset..],
                        left: i16::from(h[6] as i8),
                        top: i16::from(h[7] as i8),
                        width: i16::from(h[8]),
                        height: i16::from(h[9]),
                        advance: i16::from(h[10]),
                    });
                }
            }
        }
        None
    }
    fn glyph(self, c: char) -> Glyph {
        self.find(c).unwrap_or_else(|| {
            debug_assert!(false, "missing {self:?} glyph {c}");
            Font::Mono.find('?').unwrap()
        })
    }
    pub(super) fn width(self, text: &str) -> i16 {
        text.chars().map(|c| self.glyph(c).advance).sum()
    }
}

pub(super) struct Canvas<'a> {
    pub area: Rect,
    pub pixels: &'a mut [u16],
}
impl Canvas<'_> {
    pub fn overlaps(&self, r: Rect) -> bool {
        let a = self.area;
        r.y + r.h > a.y && r.y < a.y + a.h && r.x + r.w > a.x && r.x < a.x + a.w
    }
    pub fn fill(&mut self, r: Rect, c: u16) {
        let a = self.area;
        let left = r.x.max(a.x) - a.x;
        let right = (r.x + r.w).min(a.x + a.w) - a.x;
        if right <= left {
            return;
        }
        for y in r.y.max(a.y)..(r.y + r.h).min(a.y + a.h) {
            let p = ((y - a.y) * a.w + left) as usize;
            self.pixels[p..p + (right - left) as usize].fill(c);
        }
    }
    pub fn dot(&mut self, x: i16, y: i16, r: i16, c: u16) {
        if !self.overlaps(rect(x - r, y - r, r * 2 + 1, r * 2 + 1)) {
            return;
        }
        for i in -r..=r {
            let mut j = r;
            while i * i + j * j > r * r + r / 2 {
                j -= 1;
            }
            self.fill(rect(x - j, y + i, 2 * j + 1, 1), c);
        }
    }
    pub fn round(&mut self, r: Rect, radius: i16, c: u16) {
        if !self.overlaps(r) {
            return;
        }
        let radius = radius.min(r.h / 2).min(r.w / 2);
        self.fill(rect(r.x, r.y + radius, r.w, r.h - 2 * radius), c);
        for i in 0..radius {
            let y = radius - i;
            let mut j = 0;
            while (radius - j) * (radius - j) + y * y > radius * radius + radius / 2 {
                j += 1;
            }
            for row in [r.y + i, r.y + r.h - 1 - i] {
                self.fill(rect(r.x + j, row, r.w - 2 * j, 1), c);
            }
        }
    }
    fn letter(&mut self, x: i16, baseline: i16, g: &Glyph, fg: u16) {
        let left = x + g.left;
        let top = baseline + g.top;
        let a = self.area;
        let x0 = left.max(a.x);
        let x1 = (left + g.width).min(a.x + a.w);
        if x0 >= x1 {
            return;
        }
        for y in top.max(a.y)..(top + g.height).min(a.y + a.h) {
            let pos = ((y - a.y) * a.w + x0 - a.x) as usize;
            let start = ((y - top) * g.width + x0 - left) as usize;
            for (i, pixel) in self.pixels[pos..pos + (x1 - x0) as usize]
                .iter_mut()
                .enumerate()
            {
                let idx = start + i;
                let a = g.mask[idx >> 1];
                *pixel = blend(*pixel, fg, if idx & 1 == 0 { a >> 4 } else { a & 15 });
            }
        }
    }
    fn line_visible(&self, y: i16, font: Font) -> bool {
        let ascent = match font {
            Font::Clock => 35,
            _ => 23,
        };
        self.area.y <= y + 6 && self.area.y + self.area.h > y - ascent
    }

    pub fn text(&mut self, mut x: i16, y: i16, font: Font, color: u16, text: &str) {
        if !self.line_visible(y, font) {
            return;
        }
        for ch in text.chars() {
            if x >= self.area.x + self.area.w {
                break;
            }
            let g = font.glyph(ch);
            self.letter(x, y, &g, color);
            x += g.advance;
        }
    }
    pub fn right(&mut self, x: i16, y: i16, font: Font, color: u16, text: &str) {
        if self.line_visible(y, font) {
            self.text(x - font.width(text), y, font, color, text);
        }
    }
    pub fn center(&mut self, x: i16, y: i16, font: Font, color: u16, text: &str) {
        if self.line_visible(y, font) {
            self.text(x - font.width(text) / 2, y, font, color, text);
        }
    }
}

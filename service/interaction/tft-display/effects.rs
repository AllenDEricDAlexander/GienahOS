//! Incremental overlays for the 480 × 320 banner. No floating point, display
//! readback or frame storage. A batch owns the bus for only a few scanlines.
use super::{ART, SKY};

type Blit<'a> = dyn FnMut(u16, u16, u16, &[u16]) + 'a;

const WORD_X: usize = 89;
const WORD_Y: usize = 179;
const WORD_W: usize = 303;
const WORD_BATCHES: u8 = 7; // 49 scanlines
const PARTICLES: u8 = 68;
const STARS_PER_BATCH: u8 = 8;
pub const BATCHES: u8 = WORD_BATCHES + PARTICLES.div_ceil(STARS_PER_BATCH);

// Keep the next batch with the panel. A re-probe discards an unfinished
// frame, while turning the backlight off simply suspends it.
#[derive(Default)]
pub struct Animation {
    pub enabled: bool,
    pub frames: u32,
    part: u8,
    painted: bool,
}

impl Animation {
    pub fn reset(&mut self) {
        self.part = 0;
        self.painted = false;
    }

    /// Return (batch, phase, apply overlay). Finish a frame before changing
    /// effect state so the erase pass uses the same positions as the last draw.
    pub fn next(&self) -> Option<(u8, u8, bool)> {
        if self.part == 0 && !self.enabled && !self.painted {
            return None;
        }
        let lit = if self.part == 0 {
            self.enabled
        } else {
            self.painted
        };
        let phase = if lit {
            self.frames
        } else {
            self.frames.wrapping_sub(1)
        };
        Some((self.part, phase as u8, lit))
    }

    /// Only advance after a successful transfer.
    pub fn complete(&mut self) -> bool {
        if self.part == 0 {
            self.painted = self.enabled;
        }
        self.part += 1;
        if self.part == BATCHES {
            self.part = 0;
            self.frames = self.frames.wrapping_add(u32::from(self.painted));
        }
        self.part != 0
    }
}

// The RGB565 runs cross row boundaries. Index the first run and its
// already-consumed pixels for each scanline at compile time in flash.
const ROWS: [(u16, u8); 256] = {
    let mut rows = [(0, 0); 256];
    let (mut y, mut pos, mut skip) = (0, 0, 0);
    while y < rows.len() {
        rows[y] = (pos as u16, skip as u8);
        skip += 480;
        while pos < ART.len() && skip >= ART[pos] as usize {
            skip -= ART[pos] as usize;
            pos += 3;
        }
        y += 1;
    }
    assert!(pos == ART.len() && skip == 0);
    rows
};

// Restore the exact original underlay, including antialiased constellation
// lines. The particle lanes below 256 are outside the footer's glyph rows.
pub(crate) fn background(x: usize, y: usize, line: &mut [u16]) {
    if y >= WORD_Y + 49 {
        line.fill(SKY);
        return;
    }
    let (start, skip) = ROWS[y];
    let mut skip = x + skip as usize;
    let mut written = 0;
    for run in ART[start as usize..].chunks_exact(3) {
        let n = run[0] as usize;
        if skip < n {
            let end = line.len().min(written + n - skip);
            line[written..end].fill(u16::from_le_bytes([run[1], run[2]]));
            if end == line.len() {
                return;
            }
            written = end;
            skip = 0;
        } else {
            skip -= n;
        }
    }
}

// Interpolate packed RGB565 with five bits of coverage. Splitting green
// into the upper word leaves enough guard bits for all three channels.
#[inline]
fn mix(a: u16, b: u16, amount: u32) -> u16 {
    let expand = |c: u16| u32::from(c & 0xf81f) | (u32::from(c & 0x07e0) << 16);
    let p = (expand(a) * (32 - amount) + expand(b) * amount) >> 5;
    (p as u16 & 0xf81f) | ((p >> 16) as u16 & 0x07e0)
}

// Two related spectral ramps. A narrow white caustic crosses a wider field
// of mint, lilac and rose, with a more saturated turquoise base on "OS".
const fn palette(stops: [(usize, u32); 13]) -> [u16; 512] {
    let mut colors = [0; 512];
    let (mut i, mut p) = (0, 0);
    while p < colors.len() {
        let (lo, a) = stops[i];
        let (hi, b) = stops[i + 1];
        let mut rgb = 0;
        let mut shift = 0;
        while shift <= 16 {
            let c = (((a >> shift) & 255) * (hi - p) as u32
                + ((b >> shift) & 255) * (p - lo) as u32)
                / (hi - lo) as u32;
            rgb |= c << shift;
            shift += 8;
        }
        colors[p] = (((rgb >> 8) & 0xf800) | ((rgb >> 5) & 0x07e0) | ((rgb >> 3) & 31)) as u16;
        p += 1;
        if p == hi {
            i += 1;
        }
    }
    colors
}
static PEARL: [u16; 512] = palette([
    (0, 0xf0f6ff),
    (46, 0xc2dcff),
    (82, 0xa5ffef),
    (110, 0x8fe3ff),
    (138, 0xc6b1ff),
    (164, 0xffc7ed),
    (179, 0xffedc5),
    (187, 0xffffff),
    (200, 0xc0fff8),
    (229, 0x8cd9ff),
    (277, 0xd0c4ff),
    (352, 0xfefbff),
    (512, 0xf0f6ff),
]);
static ICE: [u16; 512] = palette([
    (0, 0x43d8ff),
    (46, 0x63abff),
    (82, 0x80ffef),
    (110, 0x41edff),
    (138, 0x899eff),
    (164, 0xe6c1ff),
    (179, 0xffdfdf),
    (187, 0xffffff),
    (200, 0x99fff6),
    (229, 0x5fbaff),
    (277, 0x42ebee),
    (352, 0x84ffed),
    (512, 0x43d8ff),
]);

// Smooth periodic displacement, -256..256. Time wraps seamlessly at 256.
const fn wave(t: i32) -> i32 {
    let x = (t & 127) - 64;
    let h = 256 - ((x * x) >> 4);
    if t & 128 == 0 {
        h
    } else {
        -h
    }
}

// Skip the spaces around and inside the letters. Index the artwork once,
// at compile time, as seven-row strips of contiguous nonempty columns.
const STRIP: usize = 7;
const TILE: usize = 44;
struct Strip {
    sky: [u16; STRIP],
    spans: [(u16, u8); 16],
    alpha: [u8; 224 * STRIP],
}

const fn make_strip(top: usize) -> Strip {
    let mut strip = Strip {
        sky: [0; STRIP],
        spans: [(0, 0); 16],
        alpha: [0; 224 * STRIP],
    };
    let mut columns = [[0u8; STRIP]; WORD_W];
    let mut used = [false; WORD_W];
    let mut y = 0;
    while y < STRIP {
        let (offset, consumed) = ROWS[top + y];
        let mut pos = offset as usize;
        let mut x = 0;
        let mut remaining = ART[pos] as usize - consumed as usize;
        while x < WORD_X + WORD_W {
            if remaining == 0 {
                pos += 3;
                remaining = ART[pos] as usize;
            }
            let rgb = u16::from_le_bytes([ART[pos + 1], ART[pos + 2]]);
            if x == WORD_X - 1 {
                strip.sky[y] = rgb;
            }
            if x >= WORD_X {
                // Both SVG fills have nearly full blue. Recover antialiasing
                // from its distance to the background on this scanline.
                let b = ((rgb & 31).saturating_sub(strip.sky[y] & 31)) as u8;
                used[x - WORD_X] |= b > 0;
                columns[x - WORD_X][y] = if b >= 25 { 32 } else { b * 5 / 4 };
            }
            remaining -= 1;
            x += 1;
        }
        y += 1;
    }
    let mut x = 0;
    let mut n = 0;
    let mut offset = 0;
    while x < WORD_W {
        let start = x;
        while x < WORD_W && used[x] {
            x += 1;
        }
        let width = x - start;
        if width > 0 {
            assert!(width <= TILE && offset + width * STRIP <= strip.alpha.len());
            strip.spans[n] = (start as u16, width as u8);
            let mut i = 0;
            while i < width * STRIP {
                strip.alpha[offset + i] = columns[start + i % width][i / width];
                i += 1;
            }
            offset += width * STRIP;
            n += 1;
        }
        x += 1;
    }
    strip
}

static MASK: [Strip; WORD_BATCHES as usize] = {
    let mut mask = [const { make_strip(WORD_Y) }; WORD_BATCHES as usize];
    let mut i = 1;
    while i < mask.len() {
        mask[i] = make_strip(WORD_Y + i * STRIP);
        i += 1;
    }
    mask
};
static RIPPLE: [i8; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        table[i] = (wave(i as i32) >> 4) as i8;
        i += 1;
    }
    table
};

fn word(part: u8, time: u8, blit: &mut Blit<'_>) {
    let band = &MASK[part as usize];
    let mut tile = [0; TILE * STRIP];
    let mut offset = 0;
    let top = part as usize * STRIP;
    let t = i32::from(time);
    for &(x, w) in &band.spans {
        if w == 0 {
            break;
        }
        let size = w as usize * STRIP;
        let pixels = &mut tile[..size];
        for (row, line) in pixels.chunks_exact_mut(w as usize).enumerate() {
            let v = (top + row) as i32;
            let start = 278 - t * 4 + v + (wave(t * 2 + v * 2) >> 4);
            let sky = band.sky[row];
            let alpha = &band.alpha[offset..offset + line.len()];
            for (i, (pixel, &a)) in line.iter_mut().zip(alpha).enumerate() {
                *pixel = if a == 0 {
                    sky
                } else {
                    let u = i as i32 + i32::from(x);
                    let bend = RIPPLE[(u + t * 3 - v) as u8 as usize] as i32;
                    let fine = RIPPLE[(3 * u - t * 4 + v * 2) as u8 as usize] as i32 >> 2;
                    let ramp = if u < 219 { &PEARL } else { &ICE };
                    let rgb = ramp[((start + u + bend + fine) & 511) as usize];
                    if a == 32 {
                        rgb
                    } else {
                        mix(sky, rgb, a as u32)
                    }
                };
            }
            offset += line.len();
        }
        blit(WORD_X as u16 + x, (WORD_Y + top) as u16, w as u16, pixels);
    }
}

// Each particle owns a disjoint cell around the jewel, lettering or footer.
// Sizes include the halo. Never erase another particle or the live labels.
fn cell(id: u8) -> (i32, i32, i32, i32) {
    let n = i32::from(id);
    match id {
        0..=9 => (48 * n, 0, 48, 32),
        10..=33 => {
            let col = (n - 10) % 6;
            (
                46 * col + if col >= 3 { 204 } else { 0 },
                32 + (n - 10) / 6 * 31,
                46,
                31,
            )
        }
        34..=43 => ((n - 34) * 48, 159, 48, 20),
        44..=47 => ((n - 44) * 40 + if n >= 46 { 320 } else { 0 }, 179, 40, 49),
        48..=57 => ((n - 48) * 48, 228, 48, 36),
        _ => ((n - 58) * 48, 282, 48, 38),
    }
}

fn particle(id: u8, time: u8, lit: bool, blit: &mut Blit<'_>) {
    let (x, y, w, h) = cell(id);
    let seed = (id as u32 + 5).wrapping_mul(0x9e3779b9);
    let seed = (seed ^ (seed >> 16)).wrapping_mul(0x85ebca6b);
    let age = (i32::from(time) * (1 + (seed % 3) as i32) + (seed >> 24) as i32) & 255;
    let hue = [0xa7ff, 0x7ffd, 0xd5df, 0xff9c][(seed >> 9 & 3) as usize];
    // Sixteenth-pixel coordinates. The halo moves by less than one pixel
    // per step, so the new 8×8 stamp also covers the previous footprint.
    // Both ends of each trajectory fade completely before wrapping.
    let u = 144 + (seed >> 12) as i32 % ((w - 18) * 16) + (wave(age + seed as u8 as i32) >> 2);
    let v = 64 + (((h - 9) * (255 - age)) >> 4);
    let left = (x + (u >> 4) - 3) as usize;
    let top = (y + (v >> 4) - 3) as usize;
    let fade = ((age.min(255 - age) - 4) * 2).clamp(0, 64);
    let pulse = (wave(3 * age + id as i32 * 5) + 256) >> 5;
    let power = if lit {
        // A bright seed and the pulse crest can coincide. Never extrapolate
        // past the foreground color or underflow the 5-bit blend weight.
        ((fade * (10 + ((seed >> 5) & 7) as i32 + pulse)) >> 6).min(32)
    } else {
        0
    };
    let mut patch = [0; 64];
    for (r, line) in patch.chunks_exact_mut(8).enumerate() {
        background(left, top + r, line);
        if power == 0 {
            continue;
        }
        let dy = ((r as i32 - 3) * 16 - (v & 15)).abs();
        for (col, pixel) in line.iter_mut().enumerate() {
            let dx = ((col as i32 - 3) * 16 - (u & 15)).abs();
            let d = dx * dx + dy * dy;
            if d > 1936 {
                continue;
            }
            let halo = (1764 - d).max(0) >> 8;
            let core = (32 - (d >> (3 + (seed & 1)))).max(0);
            let rays = if seed & 4 != 0 {
                (44 - dx.max(dy) - 4 * dx.min(dy)).max(0) >> 1
            } else {
                0
            };
            let strength = ((halo + core.max(rays)).min(32) * power) >> 5;
            if strength > 0 {
                *pixel = mix(*pixel, hue, strength as u32);
            }
        }
    }
    blit(left as u16, top as u16, 8, &patch);
}

/// Run all batches in order at a single phase. Passing lit=false at the
/// last displayed phase restores the static image, including particle sites.
pub fn batch(part: u8, time: u8, lit: bool, blit: &mut Blit<'_>) {
    if lit && part < WORD_BATCHES {
        word(part, time, blit);
    } else if part < WORD_BATCHES {
        let mut line = [0; WORD_W];
        let top = WORD_Y + part as usize * 7;
        for y in top..top + 7 {
            background(WORD_X, y, &mut line);
            blit(WORD_X as u16, y as u16, WORD_W as u16, &line);
        }
    } else {
        let first = (part - WORD_BATCHES) * STARS_PER_BATCH;
        for i in first..(first + STARS_PER_BATCH).min(PARTICLES) {
            particle(i, time, lit, blit);
        }
    }
}

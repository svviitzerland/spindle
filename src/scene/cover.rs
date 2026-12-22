//! Spindle ships no album covers.
//!
//! When nothing is playing, the sleeve and label show artwork drawn from a
//! seed: abstract, deterministic, and nobody's intellectual property but
//! yours. The same generator prints the framed pictures and the spines of
//! the other records in the room.

use crate::render::gpu::Image;

type Rgb = [f32; 3];

struct Inks {
    paper: Rgb,
    ink: Rgb,
    hues: [Rgb; 4],
}

const INKS: [Inks; 6] = [
    Inks { paper: [0.937, 0.890, 0.824], ink: [0.106, 0.071, 0.063], hues: [[0.831, 0.329, 0.184], [0.910, 0.537, 0.294], [0.941, 0.627, 0.294], [0.549, 0.184, 0.090]] },
    Inks { paper: [0.902, 0.922, 0.949], ink: [0.043, 0.063, 0.125], hues: [[0.176, 0.290, 0.541], [0.310, 0.525, 0.776], [0.561, 0.722, 0.878], [0.075, 0.125, 0.247]] },
    Inks { paper: [0.906, 0.914, 0.867], ink: [0.071, 0.102, 0.078], hues: [[0.290, 0.420, 0.263], [0.525, 0.627, 0.416], [0.765, 0.773, 0.549], [0.141, 0.196, 0.145]] },
    Inks { paper: [0.925, 0.886, 0.918], ink: [0.098, 0.059, 0.110], hues: [[0.420, 0.235, 0.431], [0.604, 0.310, 0.494], [0.816, 0.541, 0.690], [0.227, 0.110, 0.200]] },
    Inks { paper: [0.949, 0.925, 0.847], ink: [0.102, 0.086, 0.043], hues: [[0.788, 0.635, 0.153], [0.890, 0.776, 0.361], [0.490, 0.392, 0.078], [0.271, 0.227, 0.071]] },
    Inks { paper: [0.894, 0.894, 0.902], ink: [0.063, 0.063, 0.067], hues: [[0.235, 0.235, 0.251], [0.431, 0.431, 0.459], [0.608, 0.608, 0.639], [0.114, 0.114, 0.125]] },
];

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: &str) -> Rng {
        // FNV-1a, so a seed is the same record on every machine.
        let mut h = 0xcbf29ce484222325u64;
        for b in seed.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Rng(h)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    pub fn range(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.unit()
    }
    pub fn pick(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn hash(x: f32, y: f32) -> f32 {
    let v = (x * 127.1 + y * 311.7).sin() * 43758.547;
    v - v.floor()
}

/// One sleeve design, as a function of position.
struct Design {
    style: usize,
    inks: usize,
    flood: bool,
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    order: [usize; 4],
}

impl Design {
    fn new(seed: &str) -> Design {
        let mut r = Rng::new(seed);
        let inks = r.pick(INKS.len());
        let style = r.pick(5);
        let flood = r.unit() < 0.5;
        let mut order = [0, 1, 2, 3];
        for i in (1..4).rev() {
            order.swap(i, r.pick(i + 1));
        }
        Design { style, inks, flood, a: r.unit(), b: r.unit(), c: r.unit(), d: r.unit(), order }
    }

    fn at(&self, u: f32, v: f32) -> Rgb {
        let k = &INKS[self.inks];
        let hue = |i: usize| k.hues[self.order[i % 4]];
        let ground = if self.flood { hue(3) } else { k.paper };
        let (x, y) = (u - 0.5, v - 0.5);
        let mut col = ground;
        match self.style {
            0 => {
                // Rings round a sun that sits off centre.
                let (cx, cy) = (self.a * 0.3 - 0.15, self.b * 0.3 - 0.05);
                let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                let n = 5.0 + (self.c * 5.0).floor();
                let band = (r * n * 2.0).floor();
                if r < 0.47 {
                    col = if band as i32 % 2 == 0 { hue(band as usize / 2) } else { ground };
                }
                if y > 0.18 + self.d * 0.1 {
                    col = if self.flood { k.ink } else { hue(3) };
                }
            }
            1 => {
                // Waves, thickening and thinning as they cross.
                let n = 9.0 + (self.a * 8.0).floor();
                let wave = (x * (4.0 + self.b * 5.0)).sin() * 0.06 + ((x + y) * (2.0 + self.c * 3.0)).sin() * 0.05;
                let t = ((y + wave) * n).rem_euclid(1.0);
                let width = 0.5 + 0.28 * ((x * 3.1 + y * 2.3 + self.d * 6.0).sin());
                col = if t < width { hue(0) } else { ground };
            }
            2 => {
                // A grid of dots that grow toward one corner.
                let n = 6.0 + (self.a * 5.0).floor();
                let (gx, gy) = ((u * n).floor(), (v * n).floor());
                let (fx, fy) = ((u * n).fract() - 0.5, (v * n).fract() - 0.5);
                let grow = 0.12 + 0.34 * ((gx + gy * (0.4 + self.b)) / (n * 1.6)).clamp(0.0, 1.0);
                if (fx * fx + fy * fy).sqrt() < grow {
                    col = hue(((gx + gy * 2.0) as usize + (self.c * 4.0) as usize) % 3);
                }
            }
            3 => {
                // Three overlapping discs and a bar.
                let discs = [(-0.14 + self.a * 0.1, -0.08, 0.27), (0.13, 0.02 + self.b * 0.1, 0.22), (-0.02, 0.17, 0.16 + self.c * 0.06)];
                for (i, (cx, cy, r)) in discs.iter().enumerate() {
                    if ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() < *r {
                        col = if col == ground { hue(i) } else { lerp(col, hue(i), 0.55) };
                    }
                }
                if (y + 0.36).abs() < 0.018 && x.abs() < 0.38 {
                    col = k.ink;
                }
            }
            _ => {
                // Diagonal blocks of colour, like torn paper laid down.
                let t = (x * (0.6 + self.a) + y * (1.4 - self.a)) * (2.5 + self.b * 2.0) + self.c * 4.0;
                let band = t.floor();
                let edge = (t - band - 0.5).abs();
                col = hue(band.rem_euclid(4.0) as usize);
                if edge > 0.47 {
                    col = ground;
                }
            }
        }
        // A border on unflooded stock, the way a pressed sleeve frames its plate.
        if !self.flood && (x.abs() > 0.455 || y.abs() > 0.455) {
            col = k.paper;
        }
        // Ink never lies perfectly flat.
        let speck = hash((u * 900.0).floor(), (v * 900.0).floor());
        let g = 1.0 - 0.035 * speck;
        [col[0] * g, col[1] * g, col[2] * g]
    }
}

fn paint(img: &mut Image, x0: u32, y0: u32, size: u32, f: impl Fn(f32, f32) -> Rgb) {
    const S: u32 = 3;
    for y in 0..size {
        for x in 0..size {
            let mut acc = [0.0f32; 3];
            for sy in 0..S {
                for sx in 0..S {
                    let u = (x as f32 + (sx as f32 + 0.5) / S as f32) / size as f32;
                    let v = (y as f32 + (sy as f32 + 0.5) / S as f32) / size as f32;
                    let c = f(u, v);
                    for i in 0..3 {
                        acc[i] += c[i].powf(2.2);
                    }
                }
            }
            let o = (((y0 + y) * img.w + x0 + x) * 4) as usize;
            for (out, sum) in img.rgba[o..o + 3].iter_mut().zip(acc) {
                *out = ((sum / (S * S) as f32).powf(1.0 / 2.2) * 255.0 + 0.5) as u8;
            }
            img.rgba[o + 3] = 255;
        }
    }
}

/// The sleeve drawn for `seed`.
pub fn cover(seed: &str, size: u32) -> Image {
    let design = Design::new(seed);
    let mut img = Image::solid(size, size, [0, 0, 0, 255]);
    paint(&mut img, 0, 0, size, |u, v| design.at(u, v));
    img
}

pub const ATLAS_TILES: u32 = 4;

/// The rectangle of tile `i` in the atlas, as the material wants it.
pub fn tile(i: u32) -> [f32; 4] {
    let n = ATLAS_TILES as f32;
    let pad = 0.5 / 384.0 / n;
    [(i % ATLAS_TILES) as f32 / n + pad, (i / ATLAS_TILES) as f32 / n + pad, 1.0 / n - 2.0 * pad, 1.0 / n - 2.0 * pad]
}

/// Every printed thing in the room on one sheet: other sleeves, framed
/// prints, book jackets.
pub fn atlas() -> Image {
    let size = 384;
    let mut img = Image::solid(size * ATLAS_TILES, size * ATLAS_TILES, [128, 128, 128, 255]);
    let names = [
        "low hours", "amber tape", "glass harbour", "soft signal", "late rooms", "iron weather", "quiet orbit", "paper season",
        "print one", "print two", "print three", "print four",
    ];
    for (i, name) in names.iter().enumerate() {
        let design = Design::new(name);
        paint(&mut img, (i as u32 % ATLAS_TILES) * size, (i as u32 / ATLAS_TILES) * size, size, |u, v| design.at(u, v));
    }
    // Four book jackets: a field of cloth colour with a title block.
    let cloth: [Rgb; 4] = [[0.62, 0.30, 0.20], [0.22, 0.30, 0.36], [0.80, 0.74, 0.60], [0.30, 0.38, 0.28]];
    for (j, c) in cloth.iter().enumerate() {
        let i = 12 + j as u32;
        paint(&mut img, (i % ATLAS_TILES) * size, (i / ATLAS_TILES) * size, size, |u, v| {
            let weave = 0.94 + 0.06 * hash((u * 300.0).floor(), (v * 300.0).floor());
            let block = (0.18..0.82).contains(&u) && (0.16..0.30).contains(&v);
            let rule = (0.18..0.82).contains(&u) && (v - 0.36).abs() < 0.004;
            if block || rule {
                [0.90 * weave, 0.86 * weave, 0.76 * weave]
            } else {
                [c[0] * weave, c[1] * weave, c[2] * weave]
            }
        });
    }
    img
}

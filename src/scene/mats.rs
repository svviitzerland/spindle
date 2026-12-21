//! The material library.
//!
//! Every surface is described by what it is, not by a list of numbers: the
//! shader knows how timber, plaster, vinyl and brushed metal behave, and
//! these constructors only say which one and what colour.

use crate::render::gpu::MatRaw;
use glam::Vec3;

pub type Rgb = [f32; 3];

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}
pub fn scaled(a: Rgb, f: f32) -> Rgb {
    [a[0] * f, a[1] * f, a[2] * f]
}

/// Presets are written in the colours you see on screen; light is added up
/// in linear terms. This converts one to the other.
pub fn lin(c: Rgb) -> Rgb {
    let f = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    [f(c[0]), f(c[1]), f(c[2])]
}

#[derive(Default)]
pub struct Mats(pub Vec<MatRaw>);

impl Mats {
    pub fn add(&mut self, m: MatRaw) -> u32 {
        self.0.push(m);
        (self.0.len() - 1) as u32
    }
}

fn base(kind: u32, c: Rgb, rough: f32) -> MatRaw {
    MatRaw { base: c, kind, tint: c, rough, spec: 1.0, ..Default::default() }
}

pub fn plain(c: Rgb, rough: f32) -> MatRaw {
    base(0, c, rough)
}

pub fn metal(c: Rgb, rough: f32) -> MatRaw {
    MatRaw { metal: 1.0, ..base(0, c, rough) }
}

/// Timber, with the grain running along the first texture axis.
pub fn wood(dark: Rgb, light: Rgb, rough: f32, scale: f32, seed: f32) -> MatRaw {
    MatRaw { tint: light, p: [scale, 0.0, seed, 0.0], ..base(1, dark, rough) }
}

pub fn plaster(c: Rgb, bump: f32) -> MatRaw {
    MatRaw { p: [bump, 0.0, 0.0, 0.0], spec: 0.6, ..base(2, c, 0.82) }
}

/// A record. `bands` sets how many tracks the side is cut into.
pub fn vinyl(c: Rgb, centre: Vec3, bands: f32, trans: f32) -> MatRaw {
    MatRaw { p: [0.0, bands / 0.089, 0.37, 0.0], q: [centre.x, centre.y, centre.z, 0.0], trans, ..base(3, c, 0.1) }
}

/// A surface that shows album art. `disc` gives the centre and radius when
/// the art is mapped across a label rather than a square.
pub fn art(slot: u32, rough: f32, disc: Option<(Vec3, f32)>) -> MatRaw {
    let mut m = base(4, [0.45; 3], rough);
    m.p = [slot as f32, 0.0, 0.0, 0.0];
    if let Some((c, r)) = disc {
        m.p[1] = 1.0;
        m.q = [c.x, c.y, c.z, r];
    }
    m
}

pub fn brushed(c: Rgb, rough: f32, along: Vec3) -> MatRaw {
    MatRaw { metal: 1.0, q: [along.x, along.y, along.z, 0.0], ..base(5, c, rough) }
}

/// Metal turned on a lathe: the tool marks run in circles round `centre`.
pub fn turned(c: Rgb, rough: f32, centre: Vec3) -> MatRaw {
    MatRaw { metal: 1.0, p: [1.0, 0.0, 0.0, 0.0], q: [centre.x, centre.y, centre.z, 0.0], ..base(5, c, rough) }
}

pub fn leaf(dark: Rgb, light: Rgb, rough: f32, veins: f32, seed: f32) -> MatRaw {
    MatRaw { tint: light, trans: 0.34, p: [veins, veins * 0.55, seed, 0.0], ..base(6, dark, rough) }
}

pub fn glow(c: Rgb, strength: f32) -> MatRaw {
    MatRaw { emit: strength, ..base(7, c, 1.0) }
}

pub fn felt(c: Rgb, weave: f32) -> MatRaw {
    MatRaw { p: [weave, 0.0, 0.0, 0.0], spec: 0.25, ..base(8, c, 0.95) }
}

/// A printed surface taken from a rectangle of the atlas.
pub fn print(rect: [f32; 4], rough: f32) -> MatRaw {
    MatRaw { p: rect, ..base(9, [1.0; 3], rough) }
}

pub fn ceramic(a: Rgb, b: Rgb, rough: f32, freq: f32, bump: f32) -> MatRaw {
    MatRaw { tint: b, p: [freq, bump, 0.0, 0.0], ..base(10, a, rough) }
}

pub fn pages(c: Rgb, lines: f32) -> MatRaw {
    MatRaw { p: [lines, 0.0, 0.0, 0.0], spec: 0.3, ..base(11, c, 0.9) }
}

pub fn lacquer(c: Rgb, rough: f32) -> MatRaw {
    base(12, c, rough)
}

/// Thin stuff that light passes through: shades, paper. Shadow rays carry
/// on straight through it, tinted, which is what lets a lamp light the room
/// directly through its own shade instead of by a lucky bounce.
pub fn sheer(c: Rgb, through: Rgb, trans: f32) -> MatRaw {
    let k = trans * 0.5;
    MatRaw { tint: through, trans: k, spec: 0.3, p: [through[0] * trans, through[1] * trans, through[2] * trans, 1.0], ..base(0, c, 0.9) }
}

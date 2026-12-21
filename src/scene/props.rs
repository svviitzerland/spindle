//! What else is on the desk.
//!
//! Each prop is built standing on the ground plane at its own origin and
//! placed by the scene. Leaves are real curved blades that let light
//! through, because a plant is mostly the light it filters.

use super::cover::{tile, Rng};
use super::mats::{self, lin, Mats, Rgb};
use super::Palette;
use crate::render::mesh::*;
use glam::{vec3, Mat4, Vec3};
use std::f32::consts::{PI, TAU};

pub struct Props<'a> {
    pub mesh: &'a mut Mesh,
    pub m: &'a mut Mats,
    pub pal: &'a Palette,
    pub vinyl: Rgb,
}

const SLEEVE: f32 = 0.315;

/// An upright rectangle facing +Z with its texture the right way up.
fn panel(w: f32, h: f32, mat: u32) -> Mesh {
    sheet(1, 1, |u, v| vec3((u - 0.5) * w, (1.0 - v) * h, 0.0), mat)
}

impl Props<'_> {
    fn card(&mut self) -> u32 {
        self.m.add(mats::pages(lin([0.80, 0.77, 0.70]), 900.0))
    }

    /// A sleeve standing on its edge with the record a third of the way out.
    fn sleeve(&mut self, art_mat: u32) -> Mesh {
        let card = self.card();
        let disc = self.m.add(mats::lacquer(self.vinyl, 0.16));
        let label = self.m.add(mats::plain(lin([0.78, 0.74, 0.66]), 0.7));
        let mut s = Mesh::new();
        s.put(cbox(SLEEVE, SLEEVE, 0.0036, 0.0006, card), mv(0.0, SLEEVE * 0.5, 0.0));
        s.put(panel(SLEEVE - 0.0012, SLEEVE - 0.0012, art_mat), mv(0.0, 0.0006, 0.00186));
        // The record, showing past the open edge.
        let out = mv(0.078, SLEEVE * 0.5, -0.0004) * rot_x(PI * 0.5);
        s.put(turned(&[(0.004, -0.0009), (0.1495, -0.0009), (0.1495, 0.0009), (0.004, 0.0009)], 0.0004, 96, disc), out);
        s.put(lathe(&[(0.050, 0.00095), (0.004, 0.00095)], 48, label), out);
        s
    }

    pub fn sleeve_leaning(&mut self, at: Mat4) {
        let art = self.m.add(mats::art(1, 0.58, None));
        let s = self.sleeve(art);
        let lean = 0.17;
        self.mesh.put(s, at * rot_x(-lean));
    }

    /// The sleeve shown in a small timber cradle.
    pub fn sleeve_stand(&mut self, at: Mat4) {
        let art = self.m.add(mats::art(1, 0.58, None));
        let wood = self.m.add(mats::wood(lin(self.pal.desk.1), lin(mats::scaled(self.pal.desk.1, 1.5)), 0.42, 2.2, 5.0));
        let lean = 0.19;
        let s = self.sleeve(art);
        self.mesh.put(s, at * mv(0.0, 0.012, 0.0) * rot_x(-lean));
        self.mesh.put(rbox(0.24, 0.014, 0.095, 0.006, 0.002, wood), at * mv(0.0, 0.0, -0.022));
        self.mesh.put(rbox(0.24, 0.011, 0.012, 0.004, 0.002, wood), at * mv(0.0, 0.014, 0.012));
        self.mesh.put(rbox(0.20, 0.118, 0.009, 0.003, 0.002, wood), at * mv(0.0, 0.012, -0.0135) * rot_x(-lean));
    }

    /// A short pile of records. Neither Music nor Spotify will say what is
    /// coming next, so the top of the pile shows what just finished.
    pub fn stack(&mut self, at: Mat4) {
        let card = self.card();
        let mut rng = Rng::new("stack");
        let n = 5;
        let t = 0.0046;
        for i in 0..n {
            let turn = rot_y(rng.range(-0.09, 0.09));
            let slide = mv(rng.range(-0.008, 0.008), i as f32 * t, rng.range(-0.008, 0.008));
            let xf = at * slide * turn;
            self.mesh.put(rbox(SLEEVE, t - 0.0004, SLEEVE, 0.0012, 0.0006, card), xf);
            let top = if i == n - 1 { self.m.add(mats::art(2, 0.58, None)) } else { self.m.add(mats::print(tile(i as u32), 0.6)) };
            self.mesh.put(panel(SLEEVE - 0.002, SLEEVE - 0.002, top), xf * mv(0.0, t - 0.00025, SLEEVE * 0.5 - 0.001) * rot_x(-PI * 0.5));
        }
    }

    pub fn books(&mut self, at: Mat4) {
        let paper = self.m.add(mats::pages(lin([0.86, 0.83, 0.75]), 1400.0));
        let mut rng = Rng::new("books");
        let cloth: [Rgb; 4] = [[0.62, 0.30, 0.20], [0.22, 0.30, 0.36], [0.80, 0.74, 0.60], [0.30, 0.38, 0.28]];
        let mut y = 0.0;
        for (i, (w, d, t)) in [(0.235, 0.165, 0.034), (0.215, 0.150, 0.026), (0.190, 0.130, 0.021)].iter().enumerate() {
            let jacket = 12 + ((i + 1) % 4) as u32;
            let board = self.m.add(mats::felt(lin(cloth[(i + 1) % 4]), 2600.0));
            let top = self.m.add(mats::print(tile(jacket), 0.7));
            let xf = at * mv(rng.range(-0.01, 0.01), y, rng.range(-0.006, 0.006)) * rot_y(rng.range(-0.12, 0.12));
            // Boards top and bottom, a rounded spine, and the page block set
            // back from all three open edges.
            self.mesh.put(rbox(*w, 0.0024, *d, 0.002, 0.0008, board), xf);
            self.mesh.put(rbox(*w, 0.0024, *d, 0.002, 0.0008, board), xf * mv(0.0, t - 0.0024, 0.0));
            self.mesh.put(rbox(0.006, *t, *d, 0.0028, 0.0012, board), xf * mv(-w * 0.5 + 0.003, 0.0, 0.0));
            self.mesh.put(rbox(w - 0.008, t - 0.0046, d - 0.009, 0.0012, 0.0005, paper), xf * mv(0.0015, 0.0023, 0.0));
            self.mesh.put(panel(w - 0.004, d - 0.004, top), xf * mv(0.0, *t + 0.00012, d * 0.5 - 0.002) * rot_x(-PI * 0.5));
            y += t;
        }
    }

    pub fn framed_art(&mut self, at: Mat4, w: f32, h: f32) {
        let wood = self.m.add(mats::wood(lin([0.10, 0.07, 0.05]), lin([0.19, 0.13, 0.09]), 0.38, 3.0, 12.0));
        let board = self.m.add(mats::plain(lin([0.90, 0.88, 0.83]), 0.85));
        let picture = self.m.add(mats::print(tile(8), 0.75));
        let (bar, depth) = (0.016, 0.020);
        for sy in [-1.0, 1.0] {
            self.mesh.put(cbox(w, bar, depth, 0.0015, wood), at * mv(0.0, sy * (h - bar) * 0.5, depth * 0.5));
        }
        for sx in [-1.0, 1.0] {
            self.mesh.put(cbox(bar, h - 2.0 * bar, depth, 0.0015, wood), at * mv(sx * (w - bar) * 0.5, 0.0, depth * 0.5));
        }
        self.mesh.put(panel(w - bar, h - bar, board), at * mv(0.0, -(h - bar) * 0.5, 0.007));
        let pw = w - bar * 2.0 - 0.07;
        self.mesh.put(panel(pw, pw, picture), at * mv(0.0, -pw * 0.5 + 0.012, 0.0074));
    }

    /// A table lamp. Returns where its bulb hangs so the scene can light it.
    pub fn lamp(&mut self, at: Mat4) -> Vec3 {
        let brass = self.m.add(mats::metal(lin(self.pal.metal), 0.26));
        let linen = self.m.add(mats::sheer(lin([0.86, 0.80, 0.68]), lin([0.95, 0.72, 0.42]), 0.42));
        let socket = self.m.add(mats::plain(lin([0.12, 0.11, 0.10]), 0.6));
        self.mesh.put(
            turned(&[(0.0, 0.0), (0.072, 0.0), (0.072, 0.007), (0.060, 0.012), (0.012, 0.016), (0.0, 0.016)], 0.0015, 56, brass),
            at,
        );
        self.mesh.put(tube(&[vec3(0.0, 0.014, 0.0), vec3(0.0, 0.268, 0.0)], |_| 0.0058, 16, false, brass), at);
        self.mesh.put(turned(&[(0.0, 0.262), (0.014, 0.262), (0.014, 0.292), (0.0, 0.292)], 0.002, 20, socket), at);
        // The shade: a drum of cloth, open top and bottom, with a wire rim.
        let (y0, y1, r0, r1) = (0.248, 0.392, 0.112, 0.082);
        self.mesh.put(lathe(&[(r0, y0), (r1, y1)], 72, linen), at);
        for (r, y) in [(r0, y0), (r1, y1)] {
            let ring: Vec<Vec3> = (0..=48).map(|i| {
                let a = i as f32 / 48.0 * TAU;
                vec3(r * a.cos(), y, r * a.sin())
            }).collect();
            self.mesh.put(tube(&ring, |_| 0.0016, 6, false, brass), at);
        }
        at.transform_point3(vec3(0.0, 0.318, 0.0))
    }

    fn pot(&mut self, r: f32, h: f32, clay: u32, soil: u32) -> Mesh {
        let mut p = Mesh::new();
        let rb = r * 0.74;
        p.put(
            turned(
                &[
                    (0.0, 0.0),
                    (rb, 0.0),
                    (r * 0.985, h - 0.022),
                    (r * 1.06, h - 0.020),
                    (r * 1.06, h),
                    (r * 0.95, h),
                    (r * 0.94, h - 0.016),
                    (0.0, h - 0.016),
                ],
                0.0022,
                64,
                clay,
            ),
            Mat4::IDENTITY,
        );
        p.put(lathe(&[(r * 0.94, h - 0.0155), (0.0, h - 0.0135)], 32, soil), Mat4::IDENTITY);
        // Saucer.
        p.put(
            turned(&[(0.0, -0.0), (rb * 1.12, 0.0), (rb * 1.3, 0.011), (rb * 1.22, 0.011), (rb * 1.08, 0.004), (0.0, 0.004)], 0.0012, 48, clay),
            Mat4::IDENTITY,
        );
        p
    }

    /// A rubber plant: broad glossy leaves spiralling up a single stem.
    pub fn plant(&mut self, at: Mat4) {
        let terracotta = lin(self.pal.pot);
        let clay = self.m.add(mats::ceramic(mats::mix(terracotta, [0.55, 0.40, 0.32], 0.45), mats::scaled(terracotta, 0.80), 0.82, 30.0, 0.22));
        let soil = self.m.add(mats::ceramic([0.030, 0.022, 0.016], [0.012, 0.009, 0.007], 0.95, 160.0, 1.2));
        let bark = self.m.add(mats::plain(lin([0.30, 0.26, 0.16]), 0.7));
        let pot = self.pot(0.072, 0.128, clay, soil);
        self.mesh.put(pot, at);

        let green = lin(self.pal.foliage);
        let mut rng = Rng::new("ficus");
        let stem_h = 0.44;
        let stem = |t: f32| vec3(0.016 * (t * 2.6).sin(), 0.112 + stem_h * t, 0.012 * (t * 1.9).cos() - 0.012);
        let path: Vec<Vec3> = (0..=14).map(|i| stem(i as f32 / 14.0)).collect();
        self.mesh.put(tube(&path, |t| 0.0052 - 0.0026 * t, 8, true, bark), at);

        let n = 15;
        for i in 0..n {
            let t = 0.06 + 0.90 * i as f32 / (n - 1) as f32;
            let yaw = i as f32 * 2.399 + rng.range(-0.25, 0.25);
            // Old leaves at the bottom hang out level; new ones reach up.
            let pitch = 0.20 + 0.70 * t + rng.range(-0.12, 0.12);
            let len = (0.235 - 0.095 * t) * rng.range(0.88, 1.1);
            let width = len * rng.range(0.52, 0.62);
            let droop = rng.range(0.5, 0.95) * (1.0 - 0.5 * t);
            let shade = rng.range(0.78, 1.12) * (1.0 + 0.5 * (t - 0.6).max(0.0));
            let tone = mats::scaled(green, shade);
            let mat = self.m.add(mats::leaf(mats::scaled(tone, 0.55), mats::mix(tone, lin([0.50, 0.62, 0.22]), 0.35 + 0.3 * t), 0.24, 9.0, i as f32));
            let blade = sheet(
                12,
                6,
                |u, v| {
                    let s = (v - 0.5) * 2.0;
                    let outline = (PI * u.powf(0.72)).sin().max(0.0).powf(0.78);
                    let half = width * 0.5 * outline;
                    let cup = 0.26 * s.abs() * half;
                    let ripple = 0.0025 * (u * 17.0 + s * 2.0).sin() * outline;
                    vec3(0.028 + len * u, cup + ripple - droop * len * u * u * 0.55, s * half)
                },
                mat,
            );
            let base = stem(t);
            let xf = at * mv(base.x, base.y, base.z) * rot_y(yaw) * rot_z(pitch);
            self.mesh.put(blade, xf);
            self.mesh.put(tube(&[vec3(0.0, 0.0, 0.0), vec3(0.016, 0.003, 0.0), vec3(0.030, 0.0, 0.0)], |_| 0.0016, 6, false, bark), xf);
        }
        // The furled new leaf at the tip.
        let sheath = self.m.add(mats::lacquer(lin([0.52, 0.20, 0.14]), 0.3));
        let tip = stem(1.0);
        self.mesh.put(tube(&[tip, tip + vec3(0.004, 0.030, 0.002), tip + vec3(0.006, 0.058, 0.006)], |t| 0.0038 * (1.0 - t * 0.9), 8, true, sheath), at);
    }

    /// A snake plant: tall stiff blades, banded across.
    pub fn big_plant(&mut self, at: Mat4) {
        let glaze = lin([0.80, 0.78, 0.72]);
        let pot_mat = self.m.add(mats::ceramic(glaze, mats::scaled(glaze, 0.86), 0.42, 9.0, 0.06));
        let soil = self.m.add(mats::ceramic([0.030, 0.022, 0.016], [0.012, 0.009, 0.007], 0.95, 160.0, 1.2));
        let mut p = Mesh::new();
        let (r, h) = (0.098, 0.172);
        p.put(
            turned(&[(0.0, 0.0), (r * 0.86, 0.0), (r, 0.03), (r, h), (r - 0.007, h), (r - 0.007, h - 0.02), (0.0, h - 0.02)], 0.004, 72, pot_mat),
            Mat4::IDENTITY,
        );
        p.put(lathe(&[(r - 0.007, h - 0.0195), (0.0, h - 0.017)], 32, soil), Mat4::IDENTITY);
        self.mesh.put(p, at);

        let green = lin(self.pal.foliage);
        let mut rng = Rng::new("sansevieria");
        for i in 0..13 {
            let yaw = i as f32 * 2.399 + rng.range(-0.3, 0.3);
            let ring = (i as f32 / 13.0).sqrt() * 0.052;
            let height = rng.range(0.30, 0.62) * (1.0 - ring * 3.0);
            let width = rng.range(0.050, 0.070);
            let lean = rng.range(0.03, 0.16) + ring * 2.0;
            let twist = rng.range(-0.9, 0.9);
            let tone = mats::scaled(green, rng.range(0.75, 1.05));
            let mat = self.m.add(mats::leaf(mats::scaled(tone, 0.5), mats::mix(tone, lin([0.62, 0.70, 0.40]), 0.55), 0.30, 26.0, i as f32 * 3.1));
            let blade = sheet(
                16,
                4,
                |u, v| {
                    let s = (v - 0.5) * 2.0;
                    let outline = (1.0 - u.powf(3.2)).max(0.0).powf(0.62) * (0.62 + 0.38 * (PI * u.powf(0.55)).sin());
                    let half = width * 0.5 * outline;
                    let a = twist * u;
                    let channel = 0.30 * s * s * half;
                    let (x, z) = (s * half, channel);
                    vec3(x * a.cos() - z * a.sin(), height * u, x * a.sin() + z * a.cos() + lean * height * u * u)
                },
                mat,
            );
            self.mesh.put(blade, at * mv(ring * yaw.cos(), h - 0.022, ring * yaw.sin()) * rot_y(-yaw + PI * 0.5));
        }
    }

    /// Closed-back headphones, set down on their side.
    pub fn headphones(&mut self, at: Mat4) {
        let shell = self.m.add(mats::lacquer(lin([0.09, 0.085, 0.08]), 0.34));
        let pad = self.m.add(mats::plain(lin([0.07, 0.065, 0.06]), 0.62));
        let steel = self.m.add(mats::metal(lin(self.pal.metal), 0.24));
        let cloth = self.m.add(mats::felt(lin([0.10, 0.095, 0.09]), 4200.0));
        let spread = 0.078;
        let cup = |shell: u32, pad: u32| {
            let mut c = Mesh::new();
            c.put(
                turned(&[(0.0, 0.0), (0.036, 0.0), (0.043, 0.008), (0.043, 0.024), (0.0, 0.024)], 0.004, 48, shell),
                Mat4::IDENTITY,
            );
            // The cushion: a fat ring with a hollow middle.
            let mut prof = vec![];
            arc(&mut prof, (0.031, 0.034), 0.0115, -PI * 0.5, PI * 1.5, 14);
            c.put(lathe(&prof, 48, pad), Mat4::IDENTITY);
            c
        };
        for sx in [-1.0f32, 1.0] {
            let xf = at * mv(sx * spread, 0.0, 0.0) * rot_y(sx * 0.12);
            self.mesh.put(cup(shell, pad), xf);
            self.mesh.put(lathe(&[(0.024, 0.0345), (0.0, 0.0345)], 24, cloth), xf);
            // Yoke from cup to band.
            self.mesh.put(
                tube(&[vec3(0.0, 0.012, -0.045), vec3(0.0, 0.012, -0.062), vec3(-sx * 0.004, 0.014, -0.078)], |_| 0.0032, 8, true, steel),
                xf,
            );
        }
        // The band lies flat behind the cups in a broad arc.
        let band: Vec<Vec3> = (0..=28)
            .map(|i| {
                let a = PI + i as f32 / 28.0 * PI;
                vec3(-(spread + 0.004) * a.cos() * -1.0, 0.014 + 0.004 * (a * 2.0).sin().abs(), -0.078 + 0.088 * a.sin())
            })
            .collect();
        self.mesh.put(tube(&band, |_| 0.0052, 10, true, shell), at);
    }
}

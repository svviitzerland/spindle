//! A small modelling kit.
//!
//! Everything in the room is built here from three ideas: an outline swept
//! through a profile (boxes, platters, pots, knobs), a tube along a path
//! (arms, stems, cables) and a parametric sheet (leaves, shades, paper).
//!
//! Nothing has a perfectly sharp edge, because nothing real does. A bevel a
//! fraction of a millimetre wide is what catches the light along an edge, and
//! its absence is most of what makes a render read as a drawing.

use glam::{vec2, vec3, Mat3, Mat4, Vec2, Vec3};
use std::f32::consts::{PI, TAU};

#[derive(Default, Clone)]
pub struct Mesh {
    pub pos: Vec<Vec3>,
    pub nrm: Vec<Vec3>,
    pub uv: Vec<Vec2>,
    pub tri: Vec<[u32; 3]>,
    pub mat: Vec<u32>,
}

impl Mesh {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn vert(&mut self, p: Vec3, n: Vec3, uv: Vec2) -> u32 {
        self.pos.push(p);
        self.nrm.push(n);
        self.uv.push(uv);
        (self.pos.len() - 1) as u32
    }

    pub fn tri(&mut self, a: u32, b: u32, c: u32, mat: u32) {
        self.tri.push([a, b, c]);
        self.mat.push(mat);
    }

    pub fn quad(&mut self, a: u32, b: u32, c: u32, d: u32, mat: u32) {
        self.tri(a, b, c, mat);
        self.tri(a, c, d, mat);
    }

    /// Append `other`, moved by `xf`.
    pub fn add(&mut self, other: &Mesh, xf: Mat4) -> &mut Self {
        let base = self.pos.len() as u32;
        let normal = Mat3::from_mat4(xf).inverse().transpose();
        for i in 0..other.pos.len() {
            self.pos.push(xf.transform_point3(other.pos[i]));
            self.nrm.push((normal * other.nrm[i]).normalize_or_zero());
            self.uv.push(other.uv[i]);
        }
        for (t, m) in other.tri.iter().zip(&other.mat) {
            self.tri.push([t[0] + base, t[1] + base, t[2] + base]);
            self.mat.push(*m);
        }
        self
    }

    pub fn put(&mut self, other: Mesh, xf: Mat4) -> &mut Self {
        self.add(&other, xf)
    }

    pub fn at(self, xf: Mat4) -> Mesh {
        let mut m = Mesh::new();
        m.add(&self, xf);
        m
    }

    pub fn with_mat(mut self, mat: u32) -> Mesh {
        self.mat.iter_mut().for_each(|m| *m = mat);
        self
    }

    /// Replace the material on faces whose normal points along `dir`.
    pub fn mat_facing(mut self, dir: Vec3, min_dot: f32, mat: u32) -> Mesh {
        for (i, t) in self.tri.iter().enumerate() {
            let n = (self.nrm[t[0] as usize] + self.nrm[t[1] as usize] + self.nrm[t[2] as usize])
                .normalize_or_zero();
            if n.dot(dir) >= min_dot {
                self.mat[i] = mat;
            }
        }
        self
    }

    /// Texture coordinates straight from local x and z, in metres.
    pub fn uv_planar_xz(mut self) -> Mesh {
        for i in 0..self.pos.len() {
            self.uv[i] = vec2(self.pos[i].x, self.pos[i].z);
        }
        self
    }

    /// Drop slivers and make every triangle wind the way its normals face.
    pub fn finish(mut self) -> Mesh {
        let mut tri = Vec::with_capacity(self.tri.len());
        let mut mat = Vec::with_capacity(self.mat.len());
        for (t, m) in self.tri.iter().zip(&self.mat) {
            let (a, b, c) = (self.pos[t[0] as usize], self.pos[t[1] as usize], self.pos[t[2] as usize]);
            let g = (b - a).cross(c - a);
            if g.length_squared() < 1e-18 {
                continue;
            }
            let n = self.nrm[t[0] as usize] + self.nrm[t[1] as usize] + self.nrm[t[2] as usize];
            if g.dot(n) < 0.0 {
                tri.push([t[0], t[2], t[1]]);
            } else {
                tri.push(*t);
            }
            mat.push(*m);
        }
        self.tri = tri;
        self.mat = mat;
        self
    }
}

// MARK: Outlines

/// A closed curve in the ground plane, with the direction each point faces.
#[derive(Clone)]
pub struct Outline {
    pub p: Vec<Vec2>,
    pub n: Vec<Vec2>,
    /// Distance travelled round the curve, for texture coordinates.
    pub s: Vec<f32>,
}

impl Outline {
    /// A point with a ring of directions round it: sweep this and the
    /// profile's offsets become radii, which is a lathe.
    pub fn axis(segments: usize) -> Outline {
        let mut o = Outline { p: vec![], n: vec![], s: vec![] };
        for i in 0..=segments {
            let a = i as f32 / segments as f32 * TAU;
            o.p.push(Vec2::ZERO);
            o.n.push(vec2(a.cos(), a.sin()));
            o.s.push(a);
        }
        o
    }

    pub fn rounded_rect(w: f32, d: f32, r: f32, corner_segments: usize) -> Outline {
        let r = r.min(w * 0.5).min(d * 0.5).max(1e-5);
        let (hx, hz) = (w * 0.5 - r, d * 0.5 - r);
        let centres = [vec2(hx, hz), vec2(-hx, hz), vec2(-hx, -hz), vec2(hx, -hz)];
        let mut o = Outline { p: vec![], n: vec![], s: vec![] };
        for (c, centre) in centres.iter().enumerate() {
            for i in 0..=corner_segments {
                let a = (c as f32 + i as f32 / corner_segments as f32) * PI * 0.5;
                let n = vec2(a.cos(), a.sin());
                o.p.push(*centre + n * r);
                o.n.push(n);
            }
        }
        o.p.push(o.p[0]);
        o.n.push(o.n[0]);
        let mut s = 0.0;
        for i in 0..o.p.len() {
            if i > 0 {
                s += (o.p[i] - o.p[i - 1]).length();
            }
            o.s.push(s);
        }
        o
    }
}

/// One point of a profile: how far out from the outline, and how high.
pub type Prof = (f32, f32);

/// A quarter-round between two profile points, for bevels and fillets.
/// `from` and `to` are the ends; the arc bulges away from `corner`.
pub fn arc(profile: &mut Vec<Prof>, centre: Prof, r: f32, a0: f32, a1: f32, n: usize) {
    for i in 0..=n {
        let a = a0 + (a1 - a0) * i as f32 / n as f32;
        profile.push((centre.0 + r * a.cos(), centre.1 + r * a.sin()));
    }
}

/// Sweep `outline` through `profile`.
///
/// The profile runs from the bottom, up the outside and over the top, as
/// (offset from the outline, height) pairs. Neighbouring segments that meet
/// at less than `crease` degrees are shaded as one smooth surface.
pub fn sweep(outline: &Outline, profile: &[Prof], crease: f32, cap_bottom: bool, cap_top: bool, mat: u32) -> Mesh {
    let mut m = Mesh::new();
    let seg_n: Vec<Vec2> = profile
        .windows(2)
        .map(|w| vec2(w[1].1 - w[0].1, -(w[1].0 - w[0].0)).normalize_or_zero())
        .collect();
    let cos_crease = crease.to_radians().cos();

    // For each profile segment, the ring index at its start and at its end.
    let mut rings: Vec<(u32, u32)> = vec![];
    let mut ring_start: Vec<u32> = vec![];
    let ol = outline.p.len();
    let mut dist = 0.0f32;
    let emit = |m: &mut Mesh, k: usize, n2: Vec2, dist: f32| -> u32 {
        let start = m.pos.len() as u32;
        let (off, y) = profile[k];
        for i in 0..ol {
            let p = outline.p[i] + outline.n[i] * off;
            let n = vec3(outline.n[i].x * n2.x, n2.y, outline.n[i].y * n2.x).normalize_or_zero();
            let u = if outline.p[i] == Vec2::ZERO { outline.s[i] * off.max(1e-4) } else { outline.s[i] };
            m.vert(vec3(p.x, y, p.y), n, vec2(u, dist));
        }
        start
    };
    let mut prev_end = 0u32;
    for k in 0..profile.len() - 1 {
        if k > 0 {
            dist += vec2(profile[k].0 - profile[k - 1].0, profile[k].1 - profile[k - 1].1).length();
        }
        let n_here = seg_n[k];
        // Start ring: shared with the previous segment if the join is smooth.
        let start = if k > 0 && seg_n[k - 1].dot(n_here) >= cos_crease && n_here != Vec2::ZERO && seg_n[k - 1] != Vec2::ZERO {
            prev_end
        } else {
            emit(&mut m, k, n_here, dist)
        };
        let d_end = dist + vec2(profile[k + 1].0 - profile[k].0, profile[k + 1].1 - profile[k].1).length();
        let n_end = if k + 1 < seg_n.len() && seg_n[k + 1].dot(n_here) >= cos_crease && seg_n[k + 1] != Vec2::ZERO {
            (n_here + seg_n[k + 1]).normalize_or_zero()
        } else {
            n_here
        };
        // If the start ring was shared its normal was already averaged.
        let end = emit(&mut m, k + 1, n_end, d_end);
        rings.push((start, end));
        ring_start.push(start);
        prev_end = end;
    }
    for (a, b) in rings {
        for i in 0..ol as u32 - 1 {
            m.quad(a + i, a + i + 1, b + i + 1, b + i, mat);
        }
    }

    let cap = |m: &mut Mesh, k: usize, up: f32| {
        let (off, y) = profile[k];
        let n = vec3(0.0, up, 0.0);
        let mut centre = Vec2::ZERO;
        for i in 0..ol - 1 {
            centre += outline.p[i] + outline.n[i] * off;
        }
        centre /= (ol - 1) as f32;
        let c = m.vert(vec3(centre.x, y, centre.y), n, centre);
        let first = m.pos.len() as u32;
        for i in 0..ol {
            let p = outline.p[i] + outline.n[i] * off;
            m.vert(vec3(p.x, y, p.y), n, p);
        }
        for i in 0..ol as u32 - 1 {
            m.tri(c, first + i, first + i + 1, mat);
        }
    };
    if cap_bottom {
        cap(&mut m, 0, -1.0);
    }
    if cap_top {
        cap(&mut m, profile.len() - 1, 1.0);
    }
    m.finish()
}

/// Turn a profile of (radius, height) pairs about the vertical axis.
pub fn lathe(profile: &[Prof], segments: usize, mat: u32) -> Mesh {
    sweep(&Outline::axis(segments), profile, 38.0, false, false, mat)
}

/// A solid of revolution closed on the axis at both ends, with every corner
/// of `shape` rounded by `bevel`.
pub fn turned(shape: &[Prof], bevel: f32, segments: usize, mat: u32) -> Mesh {
    lathe(&bevelled(shape, bevel), segments, mat)
}

/// Round the corners of an open polyline of (radius, height) points.
pub fn bevelled(shape: &[Prof], bevel: f32) -> Vec<Prof> {
    let mut out = vec![shape[0]];
    for i in 1..shape.len() - 1 {
        let (a, b, c) = (
            vec2(shape[i - 1].0, shape[i - 1].1),
            vec2(shape[i].0, shape[i].1),
            vec2(shape[i + 1].0, shape[i + 1].1),
        );
        let (la, lc) = ((a - b).length(), (c - b).length());
        let r = bevel.min(la * 0.45).min(lc * 0.45);
        if r < 1e-6 {
            out.push(shape[i]);
            continue;
        }
        let p0 = b + (a - b) / la * r;
        let p1 = b + (c - b) / lc * r;
        // A quadratic through the corner is close enough to an arc at this size.
        for k in 0..=4 {
            let t = k as f32 / 4.0;
            let q = p0.lerp(b, t).lerp(b.lerp(p1, t), t);
            out.push((q.x, q.y));
        }
    }
    out.push(*shape.last().unwrap());
    out
}

/// A box standing on the ground plane: `corner` rounds its vertical edges,
/// `edge` rounds the rims of its top and bottom.
pub fn rbox(w: f32, h: f32, d: f32, corner: f32, edge: f32, mat: u32) -> Mesh {
    let edge = edge.min(h * 0.49).max(1e-5);
    let corner = corner.max(edge * 1.02);
    let outline = Outline::rounded_rect(w, d, corner, 6);
    let mut p: Vec<Prof> = vec![];
    arc(&mut p, (-edge, edge), edge, -PI * 0.5, 0.0, 4);
    arc(&mut p, (-edge, h - edge), edge, 0.0, PI * 0.5, 4);
    sweep(&outline, &p, 38.0, true, true, mat)
}

/// A box centred on the origin, for parts that are placed by their middle.
pub fn cbox(w: f32, h: f32, d: f32, edge: f32, mat: u32) -> Mesh {
    rbox(w, h, d, edge, edge, mat).at(Mat4::from_translation(vec3(0.0, -h * 0.5, 0.0)))
}

/// A round tube following `path`, with radius chosen per point.
pub fn tube(path: &[Vec3], radius: impl Fn(f32) -> f32, sides: usize, capped: bool, mat: u32) -> Mesh {
    let mut m = Mesh::new();
    let n = path.len();
    let tangent = |i: usize| -> Vec3 {
        let a = path[i.saturating_sub(1)];
        let b = path[(i + 1).min(n - 1)];
        (b - a).normalize_or_zero()
    };
    let t0 = tangent(0);
    let mut side = if t0.y.abs() < 0.9 { t0.cross(Vec3::Y).normalize() } else { t0.cross(Vec3::X).normalize() };
    let mut length = 0.0;
    for i in 0..n {
        let t = tangent(i);
        // Carry the frame along without letting it twist.
        side = (side - t * side.dot(t)).normalize_or_zero();
        let up = t.cross(side);
        if i > 0 {
            length += (path[i] - path[i - 1]).length();
        }
        let r = radius(i as f32 / (n - 1) as f32);
        for k in 0..=sides {
            let a = k as f32 / sides as f32 * TAU;
            let dir = side * a.cos() + up * a.sin();
            m.vert(path[i] + dir * r, dir, vec2(a * r, length));
        }
    }
    let ring = sides as u32 + 1;
    for i in 0..n as u32 - 1 {
        for k in 0..sides as u32 {
            let a = i * ring + k;
            m.quad(a, a + 1, a + ring + 1, a + ring, mat);
        }
    }
    if capped {
        for (i, sign) in [(0usize, -1.0f32), (n - 1, 1.0)] {
            let t = tangent(i) * sign;
            let c = m.vert(path[i], t, Vec2::ZERO);
            let first = m.pos.len() as u32;
            for k in 0..=sides as u32 {
                let p = m.pos[(i as u32 * ring + k) as usize];
                m.vert(p, t, Vec2::ZERO);
            }
            for k in 0..sides as u32 {
                m.tri(c, first + k, first + k + 1, mat);
            }
        }
    }
    m.finish()
}

/// A sheet defined by a function of two parameters in 0...1. Normals come
/// from the surface itself, so anything smooth shades smoothly.
pub fn sheet(nu: usize, nv: usize, f: impl Fn(f32, f32) -> Vec3, mat: u32) -> Mesh {
    let mut m = Mesh::new();
    let e = 1e-3;
    for j in 0..=nv {
        for i in 0..=nu {
            let (u, v) = (i as f32 / nu as f32, j as f32 / nv as f32);
            let p = f(u, v);
            let du = f((u + e).min(1.0), v) - f((u - e).max(0.0), v);
            let dv = f(u, (v + e).min(1.0)) - f(u, (v - e).max(0.0));
            let nrm = du.cross(dv).normalize_or_zero();
            m.vert(p, if nrm == Vec3::ZERO { Vec3::Y } else { nrm }, vec2(u, v));
        }
    }
    let row = nu as u32 + 1;
    for j in 0..nv as u32 {
        for i in 0..nu as u32 {
            let a = j * row + i;
            m.quad(a, a + 1, a + row + 1, a + row, mat);
        }
    }
    m.finish()
}

/// A flat rectangle in the ground plane, facing up, centred on the origin.
pub fn plane(w: f32, d: f32, mat: u32) -> Mesh {
    let mut m = Mesh::new();
    let (x, z) = (w * 0.5, d * 0.5);
    let a = m.vert(vec3(-x, 0.0, z), Vec3::Y, vec2(-x, z));
    let b = m.vert(vec3(x, 0.0, z), Vec3::Y, vec2(x, z));
    let c = m.vert(vec3(x, 0.0, -z), Vec3::Y, vec2(x, -z));
    let d = m.vert(vec3(-x, 0.0, -z), Vec3::Y, vec2(-x, -z));
    m.quad(a, b, c, d, mat);
    m.finish()
}

// MARK: Placement helpers

pub fn mv(x: f32, y: f32, z: f32) -> Mat4 {
    Mat4::from_translation(vec3(x, y, z))
}
pub fn rot_x(a: f32) -> Mat4 {
    Mat4::from_rotation_x(a)
}
pub fn rot_y(a: f32) -> Mat4 {
    Mat4::from_rotation_y(a)
}
pub fn rot_z(a: f32) -> Mat4 {
    Mat4::from_rotation_z(a)
}
pub fn scale(x: f32, y: f32, z: f32) -> Mat4 {
    Mat4::from_scale(vec3(x, y, z))
}

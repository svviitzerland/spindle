//! Bounding volume hierarchy, built once per scene on the CPU and walked by
//! the path tracer on the GPU.

use super::mesh::Mesh;
use bytemuck::{Pod, Zeroable};
use glam::Vec3;

/// Two children are stored side by side, so a node needs only the index of
/// the first. A node with a triangle count is a leaf.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct Node {
    pub min: [f32; 3],
    pub first: u32,
    pub max: [f32; 3],
    pub count: u32,
}

/// What the intersection test reads: one corner and two edges.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct Tri {
    pub p0: [f32; 3],
    pub mat: u32,
    pub e1: [f32; 3],
    pub _a: f32,
    pub e2: [f32; 3],
    pub _b: f32,
}

/// What shading reads once a hit is known: normals and texture coordinates.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct Attr {
    pub n0: [f32; 3],
    pub u0: f32,
    pub n1: [f32; 3],
    pub v0: f32,
    pub n2: [f32; 3],
    pub u1: f32,
    pub v1: f32,
    pub u2: f32,
    pub v2: f32,
    pub _p: f32,
}

#[derive(Default)]
pub struct Packed {
    pub nodes: Vec<Node>,
    pub tris: Vec<Tri>,
    pub attrs: Vec<Attr>,
}

impl Packed {
    /// Add a mesh as its own tree and return the index of its root.
    pub fn push(&mut self, mesh: &Mesh, filters: &[bool]) -> u32 {
        let n = mesh.tri.len();
        let mut lo = Vec::with_capacity(n);
        let mut hi = Vec::with_capacity(n);
        let mut centre = Vec::with_capacity(n);
        for t in &mesh.tri {
            let (a, b, c) = (mesh.pos[t[0] as usize], mesh.pos[t[1] as usize], mesh.pos[t[2] as usize]);
            let (l, h) = (a.min(b).min(c), a.max(b).max(c));
            lo.push(l);
            hi.push(h);
            centre.push((l + h) * 0.5);
        }
        let mut order: Vec<u32> = (0..n as u32).collect();

        let root = self.nodes.len() as u32;
        let tri_base = self.tris.len() as u32;
        self.nodes.push(Node::default());
        // (node, start, end) ranges into `order` still to be split.
        let mut stack = vec![(root as usize, 0usize, n)];
        while let Some((node, start, end)) = stack.pop() {
            let (mut bl, mut bh) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            let (mut cl, mut ch) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for &i in &order[start..end] {
                bl = bl.min(lo[i as usize]);
                bh = bh.max(hi[i as usize]);
                cl = cl.min(centre[i as usize]);
                ch = ch.max(centre[i as usize]);
            }
            let count = end - start;
            let mut split = None;
            if count > 4 {
                split = best_split(&order[start..end], &lo, &hi, &centre, cl, ch, bl, bh);
            }
            let mid = split.and_then(|(axis, pos)| {
                let slice = &mut order[start..end];
                let mut i = 0;
                let mut j = slice.len();
                while i < j {
                    if centre[slice[i] as usize][axis] < pos {
                        i += 1;
                    } else {
                        j -= 1;
                        slice.swap(i, j);
                    }
                }
                (i > 0 && i < slice.len()).then_some(start + i)
            });
            match mid {
                Some(mid) => {
                    let left = self.nodes.len();
                    self.nodes.push(Node::default());
                    self.nodes.push(Node::default());
                    self.nodes[node] = Node { min: bl.into(), first: left as u32, max: bh.into(), count: 0 };
                    stack.push((left, start, mid));
                    stack.push((left + 1, mid, end));
                }
                None => {
                    self.nodes[node] =
                        Node { min: bl.into(), first: tri_base + start as u32, max: bh.into(), count: count as u32 };
                }
            }
        }

        for &i in &order {
            self.triangle(mesh, i as usize, filters);
        }
        root
    }

    /// Add those triangles of a mesh whose material `wanted` picks, with no
    /// tree over them, and return where they start and how many there are.
    /// It is all the GPU needs when it builds a tree of its own.
    pub fn list(&mut self, mesh: &Mesh, filters: &[bool], wanted: impl Fn(u32) -> bool) -> (u32, u32) {
        let start = self.tris.len();
        for i in (0..mesh.tri.len()).filter(|&i| wanted(mesh.mat[i])) {
            self.triangle(mesh, i, filters);
        }
        (start as u32, (self.tris.len() - start) as u32)
    }

    fn triangle(&mut self, mesh: &Mesh, i: usize, filters: &[bool]) {
        let t = mesh.tri[i];
        let (a, b, c) = (mesh.pos[t[0] as usize], mesh.pos[t[1] as usize], mesh.pos[t[2] as usize]);
        self.tris.push(Tri {
            p0: a.into(),
            mat: mesh.mat[i],
            e1: (b - a).into(),
            _a: if filters[mesh.mat[i] as usize] { 1.0 } else { 0.0 },
            e2: (c - a).into(),
            _b: 0.0,
        });
        let (n0, n1, n2) = (mesh.nrm[t[0] as usize], mesh.nrm[t[1] as usize], mesh.nrm[t[2] as usize]);
        let (t0, t1, t2) = (mesh.uv[t[0] as usize], mesh.uv[t[1] as usize], mesh.uv[t[2] as usize]);
        self.attrs.push(Attr {
            n0: n0.into(),
            u0: t0.x,
            n1: n1.into(),
            v0: t0.y,
            n2: n2.into(),
            u1: t1.x,
            v1: t1.y,
            u2: t2.x,
            v2: t2.y,
            _p: 0.0,
        });
    }
}

/// Binned surface-area heuristic: try a handful of planes on each axis and
/// keep the one that leaves the least box to walk through.
#[allow(clippy::too_many_arguments)]
fn best_split(
    items: &[u32],
    lo: &[Vec3],
    hi: &[Vec3],
    centre: &[Vec3],
    cl: Vec3,
    ch: Vec3,
    bl: Vec3,
    bh: Vec3,
) -> Option<(usize, f32)> {
    const BINS: usize = 16;
    let area = |l: Vec3, h: Vec3| {
        let d = (h - l).max(Vec3::ZERO);
        d.x * d.y + d.y * d.z + d.z * d.x
    };
    let parent = area(bl, bh).max(1e-12);
    let mut best: Option<(usize, f32)> = None;
    let mut best_cost = items.len() as f32;
    for axis in 0..3 {
        let extent = ch[axis] - cl[axis];
        if extent < 1e-7 {
            continue;
        }
        let mut bin_lo = [Vec3::splat(f32::MAX); BINS];
        let mut bin_hi = [Vec3::splat(f32::MIN); BINS];
        let mut bin_n = [0u32; BINS];
        for &i in items {
            let b = (((centre[i as usize][axis] - cl[axis]) / extent) * BINS as f32) as usize;
            let b = b.min(BINS - 1);
            bin_lo[b] = bin_lo[b].min(lo[i as usize]);
            bin_hi[b] = bin_hi[b].max(hi[i as usize]);
            bin_n[b] += 1;
        }
        let mut right_area = [0.0f32; BINS];
        let mut right_n = [0u32; BINS];
        let (mut l, mut h, mut n) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0);
        for b in (1..BINS).rev() {
            l = l.min(bin_lo[b]);
            h = h.max(bin_hi[b]);
            n += bin_n[b];
            right_area[b] = area(l, h);
            right_n[b] = n;
        }
        let (mut l, mut h, mut n) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN), 0);
        for b in 0..BINS - 1 {
            l = l.min(bin_lo[b]);
            h = h.max(bin_hi[b]);
            n += bin_n[b];
            if n == 0 || right_n[b + 1] == 0 {
                continue;
            }
            let cost = 1.0 + (area(l, h) * n as f32 + right_area[b + 1] * right_n[b + 1] as f32) / parent;
            if cost < best_cost {
                best_cost = cost;
                best = Some((axis, cl[axis] + extent * (b + 1) as f32 / BINS as f32));
            }
        }
    }
    best
}

//! The tonearm, which moves.
//!
//! Everything else in the room stands still and is traced once. To trace
//! the arm again wherever it goes would take seconds each time, so it is
//! traced in a few places, called keys, and drawn everywhere between them
//! from those. Each point of the arm takes its light from where that same
//! point was in the nearest keys, and the shadow and the reflection the arm
//! leaves on the deck are carried round its pivot with it. In a key the
//! result is the traced picture itself; elsewhere it is very close to what
//! tracing would have given, for next to no work. `arm.wgsl` does the
//! drawing and `pt.wgsl` the tracing.

use std::cell::Cell;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{vec3, Mat4, Vec3};
use wgpu::util::DeviceExt;

use super::bake::{self, Pace, Stage};
use super::gpu::{buf_entry, smp_entry, tex_entry, CompRaw, Gpu, Slot, Tex, HDR};
use crate::render::mesh::mv;
use crate::scene::deck::{self, ArmPose};

/// The arm's shadow is traced at half size: it is soft, and what it falls
/// on keeps all its own detail.
pub const SHADE_SCALE: u32 = 2;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Drawn at twice the size, and with four samples in each of those pixels.
const FINER: u32 = 2;
const SAMPLES: u32 = 4;
/// One number a pixel is all it takes to say how far off things are.
pub(super) const FAR: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ArmRaw {
    cam: [[f32; 4]; 4],
    size: [f32; 4],
    now: [f32; 16],
    back: [f32; 16],
    key: [[f32; 16]; 2],
    frame: [f32; 4],
    own: [[f32; 4]; 2],
    reach: [f32; 4],
    weight: [f32; 4],
    light: [f32; 4],
}

/// How one room's arm is mounted and how it is looked at.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct Plan {
    /// Where the camera is and the way it faces: from, right, up, ahead.
    pub lens: [[f32; 4]; 4],
    mount: [f32; 16],
    /// What throws the clearest shadow, as in `arm.wgsl`.
    light: [f32; 4],
    /// The middle of the record's playing face, and its radius.
    pub record: [f32; 4],
    /// The part of the picture that anything moves in: all the arm can have
    /// any effect on, and the record.
    pub reach: [u32; 4],
    size: [u32; 2],
    /// Big enough for the arm's own picture wherever it is.
    frame: [u32; 2],
}

/// The arm of one room, and as much of the room as it takes to draw the arm
/// anywhere in it.
pub struct Rig {
    pub(super) plan: Plan,
    /// The corners of the arm's triangles, three by three.
    pub(super) corners: Vec<[f32; 3]>,
    vertices: wgpu::Buffer,
    /// Boxes round a few lengths of the arm, by their corners.
    hull: Vec<Vec3>,
    /// How far off the room is over `Plan::reach`, with the arm gone.
    pub(super) ground: Tex,
}

/// The arm as it was traced in one place.
pub struct Key {
    pub pose: ArmPose,
    pub(super) at: [u32; 2],
    pub(super) own: Tex,
    pub(super) shade: Tex,
}

/// The arm as it is being drawn: its picture and where that goes, and how
/// much of the light round it is left.
pub struct Live {
    ubo: wgpu::Buffer,
    rough: Tex,
    edges: [wgpu::TextureView; 2],
    pub(super) picture: Tex,
    pub(super) at: Cell<[u32; 2]>,
    pub(super) shade: Tex,
    pub(super) rig: Arc<Rig>,
}

/// Boxes round so many lengths of the arm, by their corners.
fn hull(corners: &[[f32; 3]]) -> Vec<Vec3> {
    const LENGTHS: usize = 8;
    let z = corners.iter().map(|p| p[2]);
    let (near, far) = (z.clone().fold(f32::MAX, f32::min), z.fold(f32::MIN, f32::max));
    let part = |z: f32| (((z - near) / (far - near) * LENGTHS as f32) as usize).min(LENGTHS - 1);
    let mut boxes = [(Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)); LENGTHS];
    for t in corners.as_chunks::<3>().0 {
        let t = t.map(Vec3::from);
        let (lo, hi) = (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]));
        // A triangle may run through several lengths; it counts in all.
        for (l, h) in &mut boxes[part(lo.z)..=part(hi.z)] {
            *l = l.min(lo);
            *h = h.max(hi);
        }
    }
    let corner = |lo: Vec3, hi: Vec3, i: u8| vec3(if i & 1 == 0 { lo.x } else { hi.x }, if i & 2 == 0 { lo.y } else { hi.y }, if i & 4 == 0 { lo.z } else { hi.z });
    boxes.iter().filter(|(lo, hi)| lo.x <= hi.x).flat_map(|&(lo, hi)| (0..8).map(move |i| corner(lo, hi, i))).collect()
}

impl Rig {
    pub fn new(gpu: &Gpu, stage: &Stage, pace: Pace) -> Rig {
        let built = &stage.built;
        let arm = &built.arm;
        // The sun if there is one, else the nearest lamp, else the sky
        // through the window: whatever throws the clearest shadow.
        let kind = |k: f32| built.lights.iter().find(|l| l.pos[3] == k).map(|l| l.pos);
        let light = match (kind(0.0), kind(2.0), kind(1.0)) {
            (Some(sun), _, _) => [sun[0], sun[1], sun[2], 0.0],
            (_, Some(p), _) | (_, _, Some(p)) => [p[0], p[1], p[2], 1.0],
            _ => [0.0, 1.0, 0.0, 0.0],
        };
        let middle = built.deck_place.transform_point3(vec3(deck::SPINDLE.x, deck::RECORD_TOP, deck::SPINDLE.y));
        let g = &stage.globals;
        let plan = Plan {
            lens: [g.cam_pos, g.cam_right, g.cam_up, g.cam_fwd],
            mount: (built.deck_place * mv(deck::PIVOT.x, deck::ARM_Y, deck::PIVOT.y)).to_cols_array(),
            light,
            record: [middle.x, middle.y, middle.z, deck::RECORD_R],
            reach: [0; 4],
            size: [stage.w, stage.h],
            frame: [1; 2],
        };
        let corners = arm.tri.iter().flat_map(|t| t.map(|i| arm.pos[i as usize].into())).collect();
        let mut rig = Rig::again(gpu, plan, corners, gpu.tex(1, 1, FAR, "ground"));
        // Even corners, so that half size lines up with full size.
        let (lo, hi) = rig.bounds(built.arm_reach.iter().copied(), stage.w as f32 * 0.035);
        let disc = rig.disc();
        let lo = [lo[0].min(disc[0]), lo[1].min(disc[1])];
        let hi = [hi[0].max(disc[0] + disc[2]), hi[1].max(disc[1] + disc[3])];
        let even = |v: u32| v / 2 * 2;
        let (x, y) = (even(lo[0]), even(lo[1]));
        rig.plan.reach = [x, y, even(hi[0] - x).max(2), even(hi[1] - y).max(2)];
        let steps = 12;
        for i in 0..=steps {
            let (from, to) = (deck::arm_yaw(deck::PARK_R), deck::arm_yaw(deck::RUN_OUT_R));
            for lift in [0.0, deck::RAISED] {
                let (lo, hi) = rig.outline(ArmPose { yaw: from + (to - from) * i as f32 / steps as f32, lift });
                let frame = &mut rig.plan.frame;
                *frame = [frame[0].max(hi[0] - lo[0]), frame[1].max(hi[1] - lo[1])];
            }
        }
        let frame = &mut rig.plan.frame;
        *frame = [frame[0].min(stage.w), frame[1].min(stage.h)];
        // Of all the survey finds out, only the distance is kept.
        let land = bake::survey(gpu, stage, rig.plan.reach, 1, pace);
        let far: Vec<u8> = gpu.read_raw(&land, 8).chunks_exact(8).flat_map(|px| [px[4], px[5]]).collect();
        rig.ground = gpu.flat(land.w, land.h, FAR, &far);
        rig
    }

    /// A rig put together again from its parts.
    pub(super) fn again(gpu: &Gpu, plan: Plan, corners: Vec<[f32; 3]>, ground: Tex) -> Rig {
        let vertices = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("arm"),
            contents: bytemuck::cast_slice(&corners),
            usage: wgpu::BufferUsages::VERTEX,
        });
        Rig { plan, vertices, hull: hull(&corners), corners, ground }
    }

    /// Where a point in the room lands in the picture, in pixels.
    fn project(&self, p: Vec3) -> Option<[f32; 2]> {
        let [from, right, up, ahead] = &self.plan.lens;
        let d = p - Vec3::from_slice(&from[..3]);
        let z = d.dot(Vec3::from_slice(&ahead[..3]));
        let x = d.dot(Vec3::from_slice(&right[..3])) / (z * right[3]);
        let y = d.dot(Vec3::from_slice(&up[..3])) / (z * up[3]);
        (z > 1e-4).then(|| [(x * 0.5 + 0.5) * self.plan.size[0] as f32, (0.5 - y * 0.5) * self.plan.size[1] as f32])
    }

    /// A box in the picture round some points in the room.
    fn bounds(&self, points: impl Iterator<Item = Vec3>, pad: f32) -> ([u32; 2], [u32; 2]) {
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in points.filter_map(|p| self.project(p)) {
            for i in 0..2 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        let within = |v: f32, i: usize| v.clamp(0.0, self.plan.size[i] as f32) as u32;
        let lo = [within(lo[0] - pad, 0), within(lo[1] - pad, 1)];
        (lo, [within((hi[0] + pad).ceil(), 0).max(lo[0] + 1), within((hi[1] + pad).ceil(), 1).max(lo[1] + 1)])
    }

    /// The part of the picture that has the record in it.
    pub fn disc(&self) -> [u32; 4] {
        let [x, y, z, r] = self.plan.record;
        let rim = (0..48).map(|i| i as f32 / 48.0 * std::f32::consts::TAU).map(|a| vec3(x + r * a.cos(), y, z + r * a.sin()));
        let (lo, hi) = self.bounds(rim, 4.0);
        [lo[0], lo[1], hi[0] - lo[0], hi[1] - lo[1]]
    }

    fn matrix(&self, pose: ArmPose) -> Mat4 {
        Mat4::from_cols_array(&self.plan.mount) * pose.local()
    }

    fn outline(&self, pose: ArmPose) -> ([u32; 2], [u32; 2]) {
        let m = self.matrix(pose);
        self.bounds(self.hull.iter().map(|p| m.transform_point3(*p)), 8.0)
    }

    /// The part of the picture that has the arm in it, always the same size.
    pub fn frame(&self, pose: ArmPose) -> [u32; 4] {
        let ([x, y], _) = self.outline(pose);
        let ([w, h], size) = (self.plan.frame, self.plan.size);
        [x.min(size[0] - w), y.min(size[1] - h), w, h]
    }

    /// How many pixels the stylus moves from one pose to another. No other
    /// part of the arm moves as far.
    pub fn apart(&self, a: ArmPose, b: ArmPose) -> f32 {
        let tip = |pose| self.project(self.matrix(pose).transform_point3(vec3(0.0, 0.0, -deck::ARM_LEN)));
        match (tip(a), tip(b)) {
            (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]),
            _ => 0.0,
        }
    }

    pub fn half_reach(&self) -> [u32; 4] {
        self.plan.reach.map(|v| v / SHADE_SCALE)
    }

    /// Somewhere to draw the arm.
    pub fn live(self: &Arc<Rig>, gpu: &Gpu) -> Live {
        let ([w, h], reach) = (self.plan.frame, self.plan.reach);
        // Four samples a pixel and their depths are needed only until the
        // pass that makes them is over, so they never leave the GPU's tiles.
        let edges = [HDR, DEPTH].map(|format| {
            let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("arm edges"),
                size: wgpu::Extent3d { width: w * FINER, height: h * FINER, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            tex.create_view(&Default::default())
        });
        Live {
            ubo: gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("arm"),
                size: std::mem::size_of::<ArmRaw>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            rough: gpu.tex(w * FINER, h * FINER, HDR, "arm, rough"),
            edges,
            picture: gpu.tex(w, h, HDR, "arm"),
            at: Cell::new([0, 0]),
            shade: gpu.tex(reach[2], reach[3], HDR, "arm's shade"),
            rig: self.clone(),
        }
    }
}

/// Where the arm is traced: in its cradle, on its way over to the record,
/// and across a side, so many times that it never turns more than three
/// degrees from the nearest.
pub fn places() -> Vec<ArmPose> {
    let (rest, lead_in) = (ArmPose::parked(), ArmPose::playing(0.0));
    let over = (1..=2).map(|i| ArmPose { yaw: rest.yaw + (lead_in.yaw - rest.yaw) * i as f32 / 3.0, lift: deck::RAISED });
    let across = (0..=4).map(|i| ArmPose::playing(i as f32 / 4.0));
    std::iter::once(rest).chain(over).chain(across).collect()
}

/// The keys either side of `pose`, and how much each counts for.
pub fn nearest(keys: &[Arc<Key>], pose: ArmPose) -> Vec<(Arc<Key>, f32)> {
    let off = |k: &Arc<Key>| k.pose.yaw - pose.yaw;
    let below = keys.iter().filter(|k| off(k) <= 0.0).max_by(|a, b| off(a).total_cmp(&off(b)));
    let above = keys.iter().filter(|k| off(k) > 0.0).min_by(|a, b| off(a).total_cmp(&off(b)));
    match (below, above) {
        (Some(a), Some(b)) => {
            let t = -off(a) / (off(b) - off(a));
            vec![(a.clone(), 1.0 - t), (b.clone(), t)]
        }
        (Some(k), None) | (None, Some(k)) => vec![(k.clone(), 1.0)],
        (None, None) => vec![],
    }
}

/// Whether the arm would be drawn at `pose` from the very same keys.
pub fn alike(a: &[Arc<Key>], b: &[Arc<Key>], pose: ArmPose) -> bool {
    let used = |keys| nearest(keys, pose).into_iter().filter(|(_, share)| *share > 0.0).map(|(key, _)| Arc::as_ptr(&key)).collect::<Vec<_>>();
    used(a) == used(b)
}

/// The three steps of drawing the arm. See `arm.wgsl`.
pub(super) struct ArmPipes {
    layout: wgpu::BindGroupLayout,
    draw: wgpu::RenderPipeline,
    soften: wgpu::RenderPipeline,
    carry: wgpu::RenderPipeline,
}

impl ArmPipes {
    pub fn new(device: &wgpu::Device) -> ArmPipes {
        let mut uniform = buf_entry(0, wgpu::BufferBindingType::Uniform);
        uniform.visibility |= wgpu::ShaderStages::VERTEX;
        let mut entries = vec![uniform, smp_entry(1)];
        entries.extend((2..=7).map(tex_entry));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("arm"), entries: &entries });
        let shader = device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("arm"), source: wgpu::ShaderSource::Wgsl(include_str!("arm.wgsl").into()) });
        let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("arm"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let corner = [Some(wgpu::VertexBufferLayout {
            array_stride: 12,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 }],
        })];
        let pipe = |entry: &str, mesh: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&pipe_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some(if mesh { "vs_arm" } else { "vs" }),
                    compilation_options: Default::default(),
                    buffers: if mesh { &corner } else { &[] },
                },
                primitive: Default::default(),
                depth_stencil: mesh.then(|| wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState { count: if mesh { SAMPLES } else { 1 }, ..Default::default() },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(HDR.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        ArmPipes { draw: pipe("fs_arm", true), soften: pipe("fs_soften", false), carry: pipe("fs_carry", false), layout }
    }
}

impl Gpu {
    /// Draw the arm at `pose` into `live`, from the keys either side of it.
    pub fn place(&self, enc: &mut wgpu::CommandEncoder, live: &Live, keys: &[(Arc<Key>, f32)], pose: ArmPose) {
        let rig = &live.rig;
        let Some(first) = keys.first() else { return };
        let second = keys.get(1).unwrap_or(first);
        let pipes = self.arm_pipes();
        let frame = rig.frame(pose);
        live.at.set([frame[0], frame[1]]);
        let float = |r: [u32; 4]| r.map(|v| v as f32);
        let now = rig.matrix(pose);
        let plan = &rig.plan;
        let raw = ArmRaw {
            cam: plan.lens,
            size: [plan.size[0] as f32, plan.size[1] as f32, 0.0, 0.0],
            now: now.to_cols_array(),
            back: now.inverse().to_cols_array(),
            key: [&first.0, &second.0].map(|k| rig.matrix(k.pose).to_cols_array()),
            frame: float(frame),
            own: [&first.0, &second.0].map(|k| float([k.at[0], k.at[1], k.own.w, k.own.h])),
            reach: float(plan.reach),
            weight: [first.1, if keys.len() > 1 { second.1 } else { 0.0 }, 0.0, 0.0],
            light: plan.light,
        };
        self.queue.write_buffer(&live.ubo, 0, bytemuck::bytes_of(&raw));
        let bind = |rough: &Tex| {
            let view = |t: &Tex| t.view.clone();
            let views = [&rig.ground, &first.0.own, &second.0.own, &first.0.shade, &second.0.shade, rough].map(view);
            let mut entries = vec![
                wgpu::BindGroupEntry { binding: 0, resource: live.ubo.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ];
            entries.extend(views.iter().zip(2..).map(|(v, binding)| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) }));
            self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("arm"), layout: &pipes.layout, entries: &entries })
        };
        let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        {
            let bind = bind(&self.black);
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("arm"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &live.edges[0],
                    depth_slice: None,
                    resolve_target: Some(&live.rough.view),
                    ops: wgpu::Operations { load: clear, store: wgpu::StoreOp::Discard },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &live.edges[1],
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            rp.set_pipeline(&pipes.draw);
            rp.set_bind_group(0, &bind, &[]);
            rp.set_vertex_buffer(0, rig.vertices.slice(..));
            rp.draw(0..rig.corners.len() as u32, 0..1);
        }
        let bind = bind(&live.rough);
        self.fullscreen(enc, &live.picture.view, &pipes.soften, &bind);
        self.fullscreen(enc, &live.shade.view, &pipes.carry, &bind);
    }

    /// Turn what was gathered of the arm in one place into a key. `land` is
    /// the lie of the land over `Rig::half_reach`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn settle(&self, rig: &Rig, land: &Tex, pose: ArmPose, at: [u32; 2], own: &Tex, shade: &[Tex], samples: u32) -> Key {
        let mut enc = self.encoder();
        let pair = |t: &Tex| [self.tex(t.w, t.h, HDR, "key"), self.tex(t.w, t.h, HDR, "key")];
        let mut u = CompRaw::zeroed();

        // The arm's own light, with how much of each pixel it fills left
        // out, and then carried out past its edges: a pixel at the edge in
        // one place may be well inside in another.
        let [mut a, mut b] = pair(own);
        let bind = self.comp_bind(&u, &[(Slot::Base, own)]);
        self.fullscreen(&mut enc, &a.view, &self.comp_pipe(HDR, "fs_loose"), &bind);
        for round in 0..5 {
            let mut v = u;
            v.size = [0.0, 0.0, 0.0, (1 << round) as f32];
            let bind = self.comp_bind(&v, &[(Slot::Base, &a)]);
            self.fullscreen(&mut enc, &b.view, &self.comp_pipe(HDR, "fs_spread"), &bind);
            std::mem::swap(&mut a, &mut b);
        }
        let own = a;

        // Its shade: how much light there is with it, over how much without,
        // smoothed along each surface as the room's own light is.
        let [mut a, mut b] = pair(&shade[0]);
        let bind = self.comp_bind(&u, &[(Slot::Base, &shade[0]), (Slot::Art, &shade[1])]);
        self.fullscreen(&mut enc, &b.view, &self.comp_pipe(HDR, "fs_ratio"), &bind);
        let bind = self.comp_bind(&u, &[(Slot::Base, &b)]);
        self.fullscreen(&mut enc, &a.view, &self.comp_pipe(HDR, "fs_even"), &bind);
        let [_, right, up, ahead] = rig.plan.lens;
        let (half, size) = (rig.half_reach(), rig.plan.size.map(|v| v as f32 / SHADE_SCALE as f32));
        u.rect = [right[3], up[3], half[0] as f32, half[1] as f32];
        u.art = [size[0], size[1], ahead[3], 0.0];
        let tolerance = (2.0 / (samples.max(1) as f32).sqrt()).clamp(0.05, 1.0);
        for round in 0..4 {
            let mut v = u;
            v.size = [0.0, 0.0, tolerance * 0.6f32.powi(round), (1 << round) as f32];
            let bind = self.comp_bind(&v, &[(Slot::Bloom, &a), (Slot::Sleeve, land)]);
            self.fullscreen(&mut enc, &b.view, &self.comp_pipe(HDR, "fs_atrous"), &bind);
            std::mem::swap(&mut a, &mut b);
        }
        self.submit(enc);
        Key { pose, at, own, shade: a }
    }
}

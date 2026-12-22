//! Sending rays: a scene on the GPU, and the passes that gather its light.

use std::sync::Mutex;

use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice, MTLGPUFamily};
use wgpu::util::DeviceExt;

use super::bvh::{Packed, Tri};
use super::gpu::{buf_entry, smp_entry, tex_entry, Globals, Gpu, Tex, HDR, TONE};
use crate::scene::Built;

/// What a pass of the tracer is after. Each is an entry point of
/// `pt.wgsl`, which says what comes out of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pass {
    /// The room, without its tonearm: what stays sharp, the light on album
    /// art, where that art is, and the light that has bounced.
    Room,
    /// The first surface in each pixel: its colour, and where it is.
    First,
    /// The tonearm by itself.
    Own,
    /// The room round the tonearm, with it there and with it gone.
    Shade,
}

impl Pass {
    const ALL: [Pass; 4] = [Pass::Room, Pass::First, Pass::Own, Pass::Shade];

    fn entry(self) -> &'static str {
        match self {
            Pass::Room => "fs",
            Pass::First => "fs_first",
            Pass::Own => "fs_own",
            Pass::Shade => "fs_shade",
        }
    }

    /// What the pass writes, one target to each.
    pub fn formats(self) -> &'static [wgpu::TextureFormat] {
        match self {
            Pass::Room => &[HDR; 4],
            Pass::First => &[TONE, HDR],
            Pass::Own => &[HDR],
            Pass::Shade => &[HDR; 2],
        }
    }
}

/// Whether the GPU has a unit of its own for finding what a ray runs into,
/// as every Apple one has since the M3. It traces this room two and a half
/// times as fast as the walk in `walk.wgsl` does.
///
/// Metal will answer ray queries on older chips too, but there the answer
/// comes from a program much like ours, written for any scene and not for
/// this one, so those keep the walk that is known to suit it.
pub(super) fn has_hardware(adapter: &wgpu::Adapter) -> bool {
    adapter.features().contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
        && MTLCreateSystemDefaultDevice().is_some_and(|d| d.supportsFamily(MTLGPUFamily::Apple9))
}

/// How much memory the GPU is holding for this app, in megabytes.
pub fn megabytes_held() -> usize {
    MTLCreateSystemDefaultDevice().map_or(0, |d| d.currentAllocatedSize() >> 20)
}

pub(super) struct Tracer {
    hardware: bool,
    layout: wgpu::BindGroupLayout,
    pipes: [wgpu::RenderPipeline; 4],
}

impl Tracer {
    pub fn new(device: &wgpu::Device, hardware: bool) -> Tracer {
        let ro = wgpu::BufferBindingType::Storage { read_only: true };
        let mut tree = buf_entry(1, ro);
        if hardware {
            tree.ty = wgpu::BindingType::AccelerationStructure { vertex_return: false };
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace"),
            entries: &[
                buf_entry(0, wgpu::BufferBindingType::Uniform),
                tree,
                buf_entry(2, ro),
                buf_entry(3, ro),
                buf_entry(4, ro),
                tex_entry(5),
                smp_entry(6),
            ],
        });
        let source = if hardware {
            concat!("enable wgpu_ray_query;\n", include_str!("pt.wgsl"), include_str!("query.wgsl"))
        } else {
            concat!(include_str!("pt.wgsl"), include_str!("walk.wgsl"))
        };
        let shader = device
            .create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("trace"), source: wgpu::ShaderSource::Wgsl(source.into()) });
        let pipe_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        // Each pass is folded into the running mean by the blend constant,
        // so nothing has to be read back between passes.
        let mean = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusConstant,
            operation: wgpu::BlendOperation::Add,
        };
        let pipe = |pass: Pass| {
            let targets: Vec<_> = pass
                .formats()
                .iter()
                .map(|&format| {
                    let blend = (pass != Pass::First).then_some(wgpu::BlendState { color: mean, alpha: mean });
                    Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })
                })
                .collect();
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(pass.entry()),
                layout: Some(&pipe_layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(pass.entry()),
                    compilation_options: Default::default(),
                    targets: &targets,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        // Compiling one takes a second or so the first time it is ever done
        // on a Mac, so they are all done at once.
        let pipes = std::thread::scope(|s| {
            let pipe = &pipe;
            Pass::ALL.map(|pass| s.spawn(move || pipe(pass))).map(|job| job.join().expect("a pipeline"))
        });
        Tracer { hardware, layout, pipes }
    }
}

pub struct SceneGpu {
    bind: wgpu::BindGroup,
    globals: wgpu::Buffer,
    /// What goes in `Globals::counts[3]`: where the arm's tree starts, or
    /// with hardware, how many triangles let light through.
    pub tag: u32,
    /// The hardware's own tree, and where the arm was when it was last built.
    world: Option<Mutex<(wgpu::Tlas, [f32; 16])>>,
}

/// A run of triangles the hardware is to build a tree over: where it starts
/// in the one long list, how long it is, and the bit it answers to.
struct Piece {
    from: u32,
    count: u32,
    bit: u8,
}

impl Gpu {
    /// Put a scene on the GPU: its triangles, a tree to find them by, its
    /// materials and the pictures on its walls.
    pub fn upload(&self, built: &Built) -> SceneGpu {
        // Materials that let a shadow ray through, tinted.
        let sheer: Vec<bool> = built.mats.iter().map(|m| m.kind == 0 && m.p[3] > 0.5).collect();
        let mut packed = Packed::default();
        let buf = |label: &str, bytes: &[u8]| {
            self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let (mut world, mut nodes) = (None, None);
        let tracer = self.tracer();
        let tag = if tracer.hardware {
            // The bits, and the arm being second, are what `query.wgsl` goes by.
            let mut add = |mesh, bit, wanted: &dyn Fn(u32) -> bool| {
                let (from, count) = packed.list(mesh, &sheer, wanted);
                Piece { from, count, bit }
            };
            let pieces = [
                add(&built.fixed, 1, &|m| !sheer[m as usize]),
                add(&built.arm, 4, &|_| true),
                add(&built.fixed, 2, &|m| sheer[m as usize]),
            ];
            world = Some(self.tree(&packed.tris, &pieces));
            pieces[2].count
        } else {
            packed.push(&built.fixed, &sheer);
            let arm = packed.push(&built.arm, &sheer);
            nodes = Some(buf("nodes", bytemuck::cast_slice(&packed.nodes)));
            arm
        };
        let tris = buf("tris", bytemuck::cast_slice(&packed.tris));
        let attrs = buf("attrs", bytemuck::cast_slice(&packed.attrs));
        let mats = buf("mats", bytemuck::cast_slice(&built.mats));
        let globals = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let atlas = self.art(&built.atlas);
        let tree = match (&world, &nodes) {
            (Some(world), _) => world.as_binding(),
            (None, Some(nodes)) => nodes.as_entire_binding(),
            (None, None) => unreachable!("a scene has one tree or the other"),
        };
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &tracer.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: tree },
                wgpu::BindGroupEntry { binding: 2, resource: tris.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: attrs.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: mats.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        SceneGpu { bind, globals, tag, world: world.map(|w| Mutex::new((w, [0.0; 16]))) }
    }

    /// Have the hardware build its own tree over `tris`, a piece at a time.
    fn tree(&self, tris: &[Tri], pieces: &[Piece; 3]) -> wgpu::Tlas {
        let corners: Vec<[f32; 3]> = tris
            .iter()
            .flat_map(|t| {
                let add = |e: [f32; 3]| [t.p0[0] + e[0], t.p0[1] + e[1], t.p0[2] + e[2]];
                [t.p0, add(t.e1), add(t.e2)]
            })
            .collect();
        let corners = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("corners"),
            contents: bytemuck::cast_slice(&corners),
            usage: wgpu::BufferUsages::BLAS_INPUT,
        });
        let mut world = self.device.create_tlas(&wgpu::CreateTlasDescriptor {
            label: Some("world"),
            max_instances: pieces.len() as u32,
            flags: wgpu::AccelerationStructureFlags::PREFER_FAST_BUILD,
            update_mode: wgpu::AccelerationStructureUpdateMode::Build,
        });
        let sizes = pieces.each_ref().map(|piece| wgpu::BlasTriangleGeometrySizeDescriptor {
            vertex_format: wgpu::VertexFormat::Float32x3,
            vertex_count: piece.count * 3,
            index_format: None,
            index_count: None,
            flags: wgpu::AccelerationStructureGeometryFlags::empty(),
        });
        let mut made = vec![];
        for (i, (piece, size)) in pieces.iter().zip(&sizes).enumerate() {
            if piece.count == 0 {
                continue;
            }
            let blas = self.device.create_blas(
                &wgpu::CreateBlasDescriptor {
                    label: Some("piece"),
                    flags: wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE,
                    update_mode: wgpu::AccelerationStructureUpdateMode::Build,
                },
                wgpu::BlasGeometrySizeDescriptors::Triangles { descriptors: vec![size.clone()] },
            );
            let mut placed = wgpu::TlasInstance::from_blas_untransformed(&blas);
            placed.custom_data = piece.from;
            placed.mask = piece.bit;
            world[i] = Some(placed);
            made.push((blas, piece.from, size));
        }
        let entries: Vec<_> = made
            .iter()
            .map(|(blas, from, size)| wgpu::BlasBuildEntry {
                blas,
                geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
                    size,
                    vertex_buffer: &corners,
                    first_vertex: from * 3,
                    vertex_stride: 12,
                    index_buffer: None,
                    first_index: None,
                    transform_buffer: None,
                    transform_buffer_offset: None,
                }]),
            })
            .collect();
        let mut enc = self.encoder();
        enc.build_acceleration_structures(entries.iter(), std::iter::once(&world));
        self.submit(enc);
        world
    }

    /// Move the arm in the hardware's tree, if it is not there already.
    fn place_arm(&self, scene: &SceneGpu, enc: &mut wgpu::CommandEncoder, fwd: &[f32; 16]) {
        let Some(world) = &scene.world else { return };
        let mut world = world.lock().unwrap();
        if world.1 == *fwd {
            return;
        }
        world.1 = *fwd;
        if let Some(arm) = world.0[1].as_mut() {
            // Rows of a 3 by 4 matrix, from the columns of a 4 by 4 one.
            arm.transform = std::array::from_fn(|i| fwd[(i % 4) * 4 + i / 4]);
        }
        enc.build_acceleration_structures(std::iter::empty(), std::iter::once(&world.0));
    }

    /// Set the GPU tracing one rectangle of one pass. `nth` counts passes of
    /// the same kind from zero, and sets how much weight the new samples
    /// carry in the mean. Returns something to `wait` for.
    pub fn trace(&self, scene: &SceneGpu, globals: &Globals, pass: Pass, targets: &[Tex], nth: u32, rect: [u32; 4]) -> Option<wgpu::SubmissionIndex> {
        self.queue.write_buffer(&scene.globals, 0, bytemuck::bytes_of(globals));
        let mut enc = self.encoder();
        self.place_arm(scene, &mut enc, &globals.arm_fwd);
        {
            // What is already in a target is kept: a bake is drawn a tile at a time.
            let attachments: Vec<_> = targets
                .iter()
                .map(|t| {
                    Some(wgpu::RenderPassColorAttachment {
                        view: &t.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })
                })
                .collect();
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(pass.entry()),
                color_attachments: &attachments,
                ..Default::default()
            });
            rp.set_pipeline(&self.tracer().pipes[pass as usize]);
            rp.set_bind_group(0, &scene.bind, &[]);
            let k = 1.0 / (nth as f64 + 1.0);
            rp.set_blend_constant(wgpu::Color { r: k, g: k, b: k, a: k });
            rp.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
            rp.draw(0..3, 0..1);
        }
        self.queue.submit([enc.finish()])
    }
}

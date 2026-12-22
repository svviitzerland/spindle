//! The GPU side: one pipeline that traces light and one that develops the
//! result into a picture.

use super::bvh::Packed;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

pub const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// A surface's own colour never leaves 0 to 1, so eight bits hold it.
const TONE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
pub const MAX_LIGHTS: usize = 6;

/// Eight bits a channel, sRGB, top row first.
#[derive(Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

impl Image {
    pub fn solid(w: u32, h: u32, c: [u8; 4]) -> Image {
        Image { w, h, rgba: c.iter().copied().cycle().take((w * h * 4) as usize).collect() }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct MatRaw {
    pub base: [f32; 3],
    pub kind: u32,
    pub tint: [f32; 3],
    pub rough: f32,
    pub p: [f32; 4],
    pub q: [f32; 4],
    pub metal: f32,
    pub trans: f32,
    pub spec: f32,
    pub emit: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
pub struct LightRaw {
    pub pos: [f32; 4],
    pub u: [f32; 4],
    pub v: [f32; 4],
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Globals {
    pub cam_pos: [f32; 4],
    pub cam_right: [f32; 4],
    pub cam_up: [f32; 4],
    pub cam_fwd: [f32; 4],
    pub res: [f32; 4],
    pub counts: [u32; 4],
    pub opts: [f32; 4],
    pub arm_inv: [f32; 16],
    pub arm_fwd: [f32; 16],
    pub lights: [LightRaw; MAX_LIGHTS],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub pos: Vec3,
    pub target: Vec3,
    /// Horizontal field of view, degrees.
    pub fov: f32,
    pub roll: f32,
    /// Radius of the lens opening in metres. A real one: 50 mm at f/2.8 is
    /// about nine millimetres.
    pub lens: f32,
}

impl Globals {
    pub fn new(cam: &Camera, w: u32, h: u32, lights: &[LightRaw], arm_root: u32, arm: Mat4) -> Globals {
        let fwd = (cam.target - cam.pos).normalize();
        let right0 = fwd.cross(Vec3::Y).normalize();
        let up0 = right0.cross(fwd);
        let (s, c) = cam.roll.sin_cos();
        let right = right0 * c + up0 * s;
        let up = up0 * c - right0 * s;
        let tx = (cam.fov.to_radians() * 0.5).tan();
        let ty = tx * h as f32 / w as f32;
        let focus = (cam.target - cam.pos).length();
        let mut l = [LightRaw::default(); MAX_LIGHTS];
        for (i, light) in lights.iter().take(MAX_LIGHTS).enumerate() {
            l[i] = *light;
        }
        Globals {
            cam_pos: [cam.pos.x, cam.pos.y, cam.pos.z, cam.lens],
            cam_right: [right.x, right.y, right.z, tx],
            cam_up: [up.x, up.y, up.z, ty],
            cam_fwd: [fwd.x, fwd.y, fwd.z, focus],
            res: [w as f32, h as f32, 0.0, 0.0],
            counts: [0, 16, lights.len().min(MAX_LIGHTS) as u32, arm_root],
            opts: [4.0, 4.0, 7.0, 0.0],
            arm_inv: arm.inverse().to_cols_array(),
            arm_fwd: arm.to_cols_array(),
            lights: l,
        }
    }

    /// Where a point in the world lands on screen, in pixels.
    pub fn project(&self, p: Vec3) -> Option<(f32, f32)> {
        let d = p - Vec3::from_slice(&self.cam_pos[..3]);
        let z = d.dot(Vec3::from_slice(&self.cam_fwd[..3]));
        if z <= 1e-4 {
            return None;
        }
        let x = d.dot(Vec3::from_slice(&self.cam_right[..3])) / (z * self.cam_right[3]);
        let y = d.dot(Vec3::from_slice(&self.cam_up[..3])) / (z * self.cam_up[3]);
        Some(((x * 0.5 + 0.5) * self.res[0], (0.5 - y * 0.5) * self.res[1]))
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct CompRaw {
    pub size: [f32; 4],
    pub spin: [f32; 4],
    pub look: [f32; 4],
    pub art: [f32; 4],
    pub rect: [f32; 4],
    pub tint: [f32; 4],
}

/// How the developed picture should look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Stops.
    pub exposure: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub bloom: f32,
    pub vignette: f32,
    pub grain: f32,
    pub white: [f32; 3],
}

impl Default for Look {
    fn default() -> Self {
        Look { exposure: 0.0, contrast: 1.12, saturation: 1.12, bloom: 0.05, vignette: 0.16, grain: 0.009, white: [1.0; 3] }
    }
}

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pt_pipe: wgpu::RenderPipeline,
    first_pipe: wgpu::RenderPipeline,
    pt_bgl: wgpu::BindGroupLayout,
    comp_bgl: wgpu::BindGroupLayout,
    comp_shader: wgpu::ShaderModule,
    comp_layout: wgpu::PipelineLayout,
    comp_pipes: std::sync::Mutex<Vec<(wgpu::TextureFormat, &'static str, std::sync::Arc<wgpu::RenderPipeline>)>>,
    /// Uniform buffers for the passes that run every frame, reused so that
    /// a turning record allocates nothing.
    frame_ubos: [wgpu::Buffer; 2],
    sampler: wgpu::Sampler,
    pub black: Tex,
}

pub struct Tex {
    pub tex: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub w: u32,
    pub h: u32,
}

/// What the tracer gathers, a pass at a time. See `pt.wgsl` for what is
/// in each; `Gpu::resolve` turns them into `Layers`.
pub struct Raw {
    pub w: u32,
    pub h: u32,
    pub base: Tex,
    pub art: Tex,
    pub uv: Tex,
    pub glow: Tex,
    /// Written once, by the first-surface pass.
    pub tone: Tex,
    pub guide: Tex,
}

/// A finished picture, less the album art: the room, the light falling on
/// the art, and where the art goes. This is what is kept and what is shown.
pub struct Layers {
    pub w: u32,
    pub h: u32,
    pub base: Tex,
    pub art: Tex,
    pub uv: Tex,
}

pub struct SceneGpu {
    bind: wgpu::BindGroup,
    globals: wgpu::Buffer,
}

fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn buf_entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

fn smp_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

impl Gpu {
    pub fn new() -> Result<Gpu, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| format!("no Metal device available: {e}"))?;
        let mut limits = wgpu::Limits::default();
        let have = adapter.limits();
        limits.max_storage_buffer_binding_size = have.max_storage_buffer_binding_size;
        limits.max_buffer_size = have.max_buffer_size;
        limits.max_texture_dimension_2d = have.max_texture_dimension_2d;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("spindle"),
            required_limits: limits,
            ..Default::default()
        }))
        .map_err(|e| format!("could not open the GPU: {e}"))?;

        let ro = wgpu::BufferBindingType::Storage { read_only: true };
        let pt_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("trace"),
            entries: &[
                buf_entry(0, wgpu::BufferBindingType::Uniform),
                buf_entry(1, ro),
                buf_entry(2, ro),
                buf_entry(3, ro),
                buf_entry(4, ro),
                tex_entry(5),
                smp_entry(6),
            ],
        });
        let pt_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("trace"),
            source: wgpu::ShaderSource::Wgsl(include_str!("pt.wgsl").into()),
        });
        let pt_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("trace"),
            bind_group_layouts: &[Some(&pt_bgl)],
            immediate_size: 0,
        });
        // Each pass is folded into the running mean by the blend constant,
        // so nothing has to be read back between passes.
        let mean = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Constant,
            dst_factor: wgpu::BlendFactor::OneMinusConstant,
            operation: wgpu::BlendOperation::Add,
        };
        let target = Some(wgpu::ColorTargetState {
            format: HDR,
            blend: Some(wgpu::BlendState { color: mean, alpha: mean }),
            write_mask: wgpu::ColorWrites::ALL,
        });
        let pt_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("trace"),
            layout: Some(&pt_layout),
            vertex: wgpu::VertexState {
                module: &pt_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &pt_shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[target.clone(), target.clone(), target.clone(), target],
            }),
            multiview_mask: None,
            cache: None,
        });
        let first_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("first surface"),
            layout: Some(&pt_layout),
            vertex: wgpu::VertexState {
                module: &pt_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &pt_shader,
                entry_point: Some("fs_first"),
                compilation_options: Default::default(),
                targets: &[Some(TONE.into()), Some(HDR.into())],
            }),
            multiview_mask: None,
            cache: None,
        });

        let mut entries = vec![buf_entry(0, wgpu::BufferBindingType::Uniform)];
        for b in 1..=7 {
            entries.push(tex_entry(b));
        }
        entries.push(smp_entry(8));
        entries.push(tex_entry(9));
        entries.push(tex_entry(10));
        entries.push(tex_entry(11));
        let comp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("develop"), entries: &entries });
        let comp_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("develop"),
            source: wgpu::ShaderSource::Wgsl(include_str!("comp.wgsl").into()),
        });
        let comp_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("develop"),
            bind_group_layouts: &[Some(&comp_bgl)],
            immediate_size: 0,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let black = make_tex(&device, 1, 1, HDR, 1, "black");
        let frame_ubos = ["develop", "blit"].map(|label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: std::mem::size_of::<CompRaw>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        Ok(Gpu {
            device,
            queue,
            instance,
            adapter,
            pt_pipe,
            first_pipe,
            pt_bgl,
            comp_bgl,
            comp_shader,
            comp_layout,
            comp_pipes: Default::default(),
            frame_ubos,
            sampler,
            black,
        })
    }

    fn comp_pipe(&self, format: wgpu::TextureFormat, entry: &'static str) -> std::sync::Arc<wgpu::RenderPipeline> {
        let mut pipes = self.comp_pipes.lock().unwrap();
        if let Some(p) = pipes.iter().find(|p| p.0 == format && p.1 == entry) {
            return p.2.clone();
        }
        let pipe = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry),
            layout: Some(&self.comp_layout),
            vertex: wgpu::VertexState {
                module: &self.comp_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &self.comp_shader,
                entry_point: Some(entry),
                compilation_options: Default::default(),
                targets: &[Some(format.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let pipe = std::sync::Arc::new(pipe);
        pipes.push((format, entry, pipe.clone()));
        pipe
    }

    pub fn tex(&self, w: u32, h: u32, format: wgpu::TextureFormat, label: &str) -> Tex {
        make_tex(&self.device, w, h, format, 1, label)
    }

    pub fn layers(&self, w: u32, h: u32) -> Layers {
        Layers { w, h, base: self.tex(w, h, HDR, "base"), art: self.tex(w, h, HDR, "art"), uv: self.tex(w, h, HDR, "uv") }
    }

    pub fn raw(&self, w: u32, h: u32) -> Raw {
        let tex = |label| self.tex(w, h, HDR, label);
        Raw {
            w,
            h,
            base: tex("raw base"),
            art: tex("raw art"),
            uv: tex("raw uv"),
            glow: tex("raw glow"),
            tone: self.tex(w, h, TONE, "tone"),
            guide: tex("guide"),
        }
    }

    /// An image with its full chain of smaller copies, so art that is small
    /// or out of focus on screen is read from a copy that is already soft.
    pub fn art(&self, img: &Image) -> Tex {
        let levels = 32 - img.w.max(img.h).leading_zeros();
        let t = make_tex(&self.device, img.w, img.h, wgpu::TextureFormat::Rgba8UnormSrgb, levels, "art");
        let mut cur = img.clone();
        for level in 0..levels {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &t.tex, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &cur.rgba,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(cur.w * 4), rows_per_image: Some(cur.h) },
                wgpu::Extent3d { width: cur.w, height: cur.h, depth_or_array_layers: 1 },
            );
            if cur.w == 1 && cur.h == 1 {
                break;
            }
            cur = halve(&cur);
        }
        t
    }

    pub fn upload(&self, packed: &Packed, mats: &[MatRaw], atlas: &Image) -> SceneGpu {
        let buf = |label: &str, bytes: &[u8]| {
            self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: bytes,
                usage: wgpu::BufferUsages::STORAGE,
            })
        };
        let nodes = buf("nodes", bytemuck::cast_slice(&packed.nodes));
        let tris = buf("tris", bytemuck::cast_slice(&packed.tris));
        let attrs = buf("attrs", bytemuck::cast_slice(&packed.attrs));
        let mats = buf("mats", bytemuck::cast_slice(mats));
        let globals = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let atlas = self.art(atlas);
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("scene"),
            layout: &self.pt_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: nodes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: tris.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: attrs.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: mats.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&atlas.view) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        SceneGpu { bind, globals }
    }

    /// Trace one rectangle of one pass and wait for it. `pass` counts from
    /// zero and sets how much weight the new samples carry in the mean.
    pub fn trace(&self, scene: &SceneGpu, globals: &Globals, target: &Raw, pass: u32, rect: [u32; 4]) {
        self.queue.write_buffer(&scene.globals, 0, bytemuck::bytes_of(globals));
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let attachments = [attach(&target.base), attach(&target.art), attach(&target.uv), attach(&target.glow)];
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("trace"),
                color_attachments: &attachments,
                ..Default::default()
            });
            rp.set_pipeline(&self.pt_pipe);
            rp.set_bind_group(0, &scene.bind, &[]);
            let k = 1.0 / (pass as f64 + 1.0);
            rp.set_blend_constant(wgpu::Color { r: k, g: k, b: k, a: k });
            rp.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
            rp.draw(0..3, 0..1);
        }
        let index = self.queue.submit([enc.finish()]);
        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: index, timeout: None });
    }

    /// Note what the first surface in each pixel of `rect` is. Once per
    /// bake: it is the same every pass.
    pub fn trace_first(&self, scene: &SceneGpu, globals: &Globals, target: &Raw, rect: [u32; 4]) {
        self.queue.write_buffer(&scene.globals, 0, bytemuck::bytes_of(globals));
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let attachments = [attach(&target.tone), attach(&target.guide)];
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("first surface"),
                color_attachments: &attachments,
                ..Default::default()
            });
            rp.set_pipeline(&self.first_pipe);
            rp.set_bind_group(0, &scene.bind, &[]);
            rp.set_scissor_rect(rect[0], rect[1], rect[2], rect[3]);
            rp.draw(0..3, 0..1);
        }
        let index = self.queue.submit([enc.finish()]);
        let _ = self.device.poll(wgpu::PollType::Wait { submission_index: index, timeout: None });
    }

    fn comp_bind(&self, raw: &CompRaw, t: [&Tex; 10]) -> wgpu::BindGroup {
        let ubo = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("develop"),
            contents: bytemuck::bytes_of(raw),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        self.comp_bind_with(&ubo, t)
    }

    fn comp_bind_with(&self, ubo: &wgpu::Buffer, t: [&Tex; 10]) -> wgpu::BindGroup {
        let view = |i: usize| wgpu::BindingResource::TextureView(&t[i].view);
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("develop"),
            layout: &self.comp_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ubo.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: view(0) },
                wgpu::BindGroupEntry { binding: 2, resource: view(1) },
                wgpu::BindGroupEntry { binding: 3, resource: view(2) },
                wgpu::BindGroupEntry { binding: 4, resource: view(3) },
                wgpu::BindGroupEntry { binding: 5, resource: view(4) },
                wgpu::BindGroupEntry { binding: 6, resource: view(5) },
                wgpu::BindGroupEntry { binding: 7, resource: view(6) },
                wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 9, resource: view(7) },
                wgpu::BindGroupEntry { binding: 10, resource: view(8) },
                wgpu::BindGroupEntry { binding: 11, resource: view(9) },
            ],
        })
    }

    fn fullscreen(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup) {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_pipeline(pipe);
        rp.set_bind_group(0, bind, &[]);
        rp.draw(0..3, 0..1);
    }

    /// The glow round anything brighter than the film can hold. Computed
    /// once per bake: the room does not change while a record turns.
    pub fn bloom(&self, layers: &Layers, exposure: f32) -> Tex {
        let (w, h) = ((layers.w / 4).max(1), (layers.h / 4).max(1));
        let a = self.tex(w, h, HDR, "bloom a");
        let b = self.tex(w, h, HDR, "bloom b");
        let mut raw = CompRaw::zeroed();
        raw.size = [layers.w as f32, layers.h as f32, 0.0, 0.0];
        raw.spin = [0.0, 2f32.powf(exposure), 0.0, 0.0];
        let k = &self.black;
        let mut enc = self.device.create_command_encoder(&Default::default());
        let bind = self.comp_bind(&raw, [&layers.base, &layers.art, &layers.uv, k, k, k, k, k, k, k]);
        self.fullscreen(&mut enc, &a.view, &self.comp_pipe(HDR, "fs_bright"), &bind);
        let blur = self.comp_pipe(HDR, "fs_blur");
        for round in 0..2 {
            let step = 1.6 + round as f32 * 2.2;
            raw.rect = [step / w as f32, 0.0, 0.0, 0.0];
            let bind = self.comp_bind(&raw, [k, k, k, &a, k, k, k, k, k, k]);
            self.fullscreen(&mut enc, &b.view, &blur, &bind);
            raw.rect = [0.0, step / h as f32, 0.0, 0.0];
            let bind = self.comp_bind(&raw, [k, k, k, &b, k, k, k, k, k, k]);
            self.fullscreen(&mut enc, &a.view, &blur, &bind);
        }
        self.queue.submit([enc.finish()]);
        a
    }

    /// Turn what the tracer has gathered so far into a picture.
    ///
    /// Light that has bounced is the noisy part of a bake, and also the
    /// part with nothing sharp in it once the surface's own colour is set
    /// aside. So it is blurred hard, by a filter that widens with each
    /// round and stops wherever the first surface turns or drops away
    /// (Dammertz et al., "Edge-Avoiding À-Trous Wavelet Transform", 2010);
    /// then the colour is put back and the sharp light added, lightly
    /// cleaned. The light on album art gets the same wide filter.
    ///
    /// `tan` is the tangent of half the field of view, across and up, and
    /// `full` and `origin` say where `raw` sits in the whole frame: the
    /// filter works out where each pixel is in the room from them.
    pub fn resolve(&self, raw: &Raw, samples: u32, tan: [f32; 2], full: [u32; 2], origin: [u32; 2], into: &Layers) {
        let (w, h) = (raw.w, raw.h);
        let guide = self.tex(w, h, HDR, "guide with art");
        let scratch = [self.tex(w, h, HDR, "scratch a"), self.tex(w, h, HDR, "scratch b")];
        let k = &self.black;
        let root = (samples.max(1) as f32).sqrt();
        let mut u = CompRaw::zeroed();
        u.size = [w as f32, h as f32, 0.0, 1.0];
        u.rect = [tan[0], tan[1], origin[0] as f32, origin[1] as f32];
        u.art = [full[0] as f32, full[1] as f32, 0.0, 0.0];
        let mut enc = self.device.create_command_encoder(&Default::default());

        let bind = self.comp_bind(&u, [k, k, &raw.uv, k, k, &raw.guide, k, k, k, k]);
        self.fullscreen(&mut enc, &guide.view, &self.comp_pipe(HDR, "fs_guide"), &bind);

        // Noise falls with the square root of the samples, and the filter
        // lets go at the same rate: fewer rounds, and less forgiving ones.
        let rounds = if samples < 96 { 5 } else { 4 };
        let tolerance = (9.0 / root).clamp(0.2, 2.5);
        let spark = self.comp_pipe(HDR, "fs_spark");
        let atrous = self.comp_pipe(HDR, "fs_atrous");
        let smooth = |enc: &mut wgpu::CommandEncoder, from: &Tex, last: Option<&Tex>| {
            let bind = self.comp_bind(&u, [k, k, k, from, k, k, k, k, k, k]);
            self.fullscreen(enc, &scratch[0].view, &spark, &bind);
            for round in 0..rounds {
                let mut v = u;
                v.size[2] = tolerance * 0.5f32.powi(round);
                v.size[3] = (1 << round) as f32;
                let (src, dst) = (&scratch[round as usize % 2], &scratch[(round as usize + 1) % 2]);
                let dst = if round + 1 == rounds { last.unwrap_or(dst) } else { dst };
                let bind = self.comp_bind(&v, [k, k, k, src, k, &guide, k, k, k, k]);
                self.fullscreen(enc, &dst.view, &atrous, &bind);
            }
        };

        smooth(&mut enc, &raw.art, Some(&into.art));
        smooth(&mut enc, &raw.glow, None);
        let glow = &scratch[rounds as usize % 2];
        let mut v = u;
        v.size[2] = (3.2 / root).clamp(0.14, 1.4);
        v.size[3] = if samples < 48 { 2.0 } else { 1.0 };
        let bind = self.comp_bind(&v, [&raw.base, k, &raw.uv, glow, &raw.tone, k, k, k, k, k]);
        self.fullscreen(&mut enc, &into.base.view, &self.comp_pipe(HDR, "fs_fold"), &bind);

        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        enc.copy_texture_to_texture(raw.uv.tex.as_image_copy(), into.uv.tex.as_image_copy(), size);
        self.queue.submit([enc.finish()]);
    }

    /// Develop the layers into `view`, as one step of `enc`.
    pub fn develop(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, format: wgpu::TextureFormat, frame: &Frame) {
        let l = frame.layers;
        let mut raw = CompRaw::zeroed();
        raw.size = [l.w as f32, l.h as f32, 0.0, 0.0];
        raw.spin = [frame.angle, 2f32.powf(frame.look.exposure), frame.look.grain, frame.look.vignette];
        raw.look = [frame.look.contrast, frame.look.saturation, frame.look.bloom, frame.fade];
        raw.art = [frame.label.w as f32, frame.sleeve.w as f32, frame.last.w as f32, 0.0];
        raw.tint = [frame.look.white[0], frame.look.white[1], frame.look.white[2], frame.grain_seed];
        let k = &self.black;
        let mut arm = [k, k, k];
        if let Some((patch, x, y, blend)) = frame.arm {
            raw.art[3] = blend;
            raw.rect = [x as f32, y as f32, patch.w as f32, patch.h as f32];
            arm = [&patch.base, &patch.art, &patch.uv];
        }
        self.queue.write_buffer(&self.frame_ubos[0], 0, bytemuck::bytes_of(&raw));
        let bind =
            self.comp_bind_with(&self.frame_ubos[0], [&l.base, &l.art, &l.uv, frame.bloom, frame.label, frame.sleeve, frame.last, arm[0], arm[1], arm[2]]);
        self.fullscreen(enc, view, &self.comp_pipe(format, "fs"), &bind);
    }

    pub fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&Default::default())
    }

    pub fn submit(&self, enc: wgpu::CommandEncoder) {
        self.queue.submit([enc.finish()]);
    }

    /// Make a finished patch part of the picture it was laid over, with
    /// the same soft edge it was shown with, so that no seam is left.
    pub fn commit(&self, patch: &Layers, into: &Layers, x: u32, y: u32) {
        let scratch = self.tex(patch.w, patch.h, HDR, "commit");
        let mut raw = CompRaw::zeroed();
        raw.size = [into.w as f32, into.h as f32, 0.0, 0.0];
        raw.rect = [x as f32, y as f32, patch.w as f32, patch.h as f32];
        let k = &self.black;
        let pipe = self.comp_pipe(HDR, "fs_commit");
        let size = wgpu::Extent3d { width: patch.w, height: patch.h, depth_or_array_layers: 1 };
        for (from, to) in [(&patch.base, &into.base), (&patch.art, &into.art), (&patch.uv, &into.uv)] {
            let mut enc = self.device.create_command_encoder(&Default::default());
            let bind = self.comp_bind(&raw, [to, k, k, from, k, k, k, k, k, k]);
            self.fullscreen(&mut enc, &scratch.view, &pipe, &bind);
            let mut dst = to.tex.as_image_copy();
            dst.origin = wgpu::Origin3d { x, y, z: 0 };
            enc.copy_texture_to_texture(scratch.tex.as_image_copy(), dst, size);
            // One at a time: the next layer reuses the scratch.
            self.queue.submit([enc.finish()]);
        }
    }

    /// Put a developed picture on screen, scaled to fit, cross-faded with
    /// the one before it by `t`, as one step of `enc`.
    pub fn blit(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, format: wgpu::TextureFormat, from: &Tex, to: &Tex, t: f32) {
        let mut raw = CompRaw::zeroed();
        raw.look[3] = t;
        let k = &self.black;
        self.queue.write_buffer(&self.frame_ubos[1], 0, bytemuck::bytes_of(&raw));
        let bind = self.comp_bind_with(&self.frame_ubos[1], [k, k, k, from, to, k, k, k, k, k]);
        self.fullscreen(enc, view, &self.comp_pipe(format, "fs_blit"), &bind);
    }

    /// Read a texture back as eight-bit pixels, top row first.
    pub fn read(&self, t: &Tex) -> Image {
        Image { w: t.w, h: t.h, rgba: self.read_raw(t, 4) }
    }

    /// A texture's bytes as they are stored, top row first.
    pub fn read_raw(&self, t: &Tex, bytes_per_pixel: u32) -> Vec<u8> {
        let row = (t.w * bytes_per_pixel).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: row as u64 * t.h as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            t.tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(t.h) },
            },
            wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let data = buf.slice(..).get_mapped_range().expect("readback");
        let width = (t.w * bytes_per_pixel) as usize;
        let mut out = Vec::with_capacity(width * t.h as usize);
        for y in 0..t.h as usize {
            let start = y * row as usize;
            out.extend_from_slice(&data[start..start + width]);
        }
        out
    }

    /// Fill a texture from bytes laid out as `read_raw` returns them.
    pub fn write_raw(&self, t: &Tex, data: &[u8], bytes_per_pixel: u32) {
        self.queue.write_texture(
            t.tex.as_image_copy(),
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(t.w * bytes_per_pixel), rows_per_image: Some(t.h) },
            wgpu::Extent3d { width: t.w, height: t.h, depth_or_array_layers: 1 },
        );
    }
}

/// Everything one developed frame is made from.
pub struct Frame<'a> {
    pub layers: &'a Layers,
    pub bloom: &'a Tex,
    pub label: &'a Tex,
    pub sleeve: &'a Tex,
    pub last: &'a Tex,
    /// A small bake of the tonearm region, where it goes, and how far it
    /// has faded in.
    pub arm: Option<(&'a Layers, u32, u32, f32)>,
    pub angle: f32,
    pub look: Look,
    pub fade: f32,
    pub grain_seed: f32,
}

/// A target that keeps what is already in it: a bake is drawn a tile at a time.
fn attach(t: &Tex) -> Option<wgpu::RenderPassColorAttachment<'_>> {
    Some(wgpu::RenderPassColorAttachment {
        view: &t.view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
    })
}

fn make_tex(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat, levels: u32, label: &str) -> Tex {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: levels,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = tex.create_view(&Default::default());
    Tex { tex, view, w, h }
}

/// Half-size copy, averaged in linear light so dark edges do not creep in.
fn halve(img: &Image) -> Image {
    let (w, h) = ((img.w / 2).max(1), (img.h / 2).max(1));
    let lin = |v: u8| (v as f32 / 255.0).powf(2.2);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            for c in 0..4 {
                let mut sum = 0.0;
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(img.w - 1);
                    let sy = (y * 2 + dy).min(img.h - 1);
                    let v = img.rgba[((sy * img.w + sx) * 4 + c) as usize];
                    sum += if c == 3 { v as f32 / 255.0 } else { lin(v) };
                }
                let v = sum * 0.25;
                rgba.push(((if c == 3 { v } else { v.powf(1.0 / 2.2) }) * 255.0 + 0.5) as u8);
            }
        }
    }
    Image { w, h, rgba }
}

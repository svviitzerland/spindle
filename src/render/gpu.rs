//! The GPU side: one pipeline that traces light and one that develops the
//! result into a picture.

use super::arm::{ArmPipes, Live};
use super::trace::{self, Tracer};
use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use wgpu::util::DeviceExt;

pub const HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// A surface's own colour never leaves 0 to 1, so eight bits hold it.
pub(super) const TONE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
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
    pub fn new(cam: &Camera, w: u32, h: u32, lights: &[LightRaw], tag: u32) -> Globals {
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
            counts: [0, 16, lights.len().min(MAX_LIGHTS) as u32, tag],
            opts: [4.0, 4.0, 7.0, 0.0],
            arm_inv: [0.0; 16],
            arm_fwd: [0.0; 16],
            lights: l,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct CompRaw {
    pub size: [f32; 4],
    pub out: [f32; 4],
    pub spin: [f32; 4],
    pub look: [f32; 4],
    pub art: [f32; 4],
    pub covers: [f32; 4],
    pub rect: [f32; 4],
    pub arm: [f32; 4],
    pub tint: [f32; 4],
    pub record: [f32; 4],
    pub lens: [[f32; 4]; 4],
}

/// The textures `comp.wgsl` reads, by the numbers it knows them by. The
/// names are what they hold when a frame is drawn; the passes that clean a
/// bake put other things in the same places.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Slot {
    Base = 1,
    Art,
    Uv,
    Bloom,
    Label,
    Sleeve,
    Last,
    Arm = 9,
    Shade,
    Ground,
    Before,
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
    /// Whether the GPU is to find what a ray runs into by itself.
    pub hardware: bool,
    tracer: OnceLock<Tracer>,
    comp_bgl: wgpu::BindGroupLayout,
    comp_shader: wgpu::ShaderModule,
    comp_layout: wgpu::PipelineLayout,
    comp_pipes: Mutex<Vec<(wgpu::TextureFormat, &'static str, Arc<wgpu::RenderPipeline>)>>,
    arm_pipes: OnceLock<ArmPipes>,
    pub(super) sampler: wgpu::Sampler,
    pub black: Tex,
}

pub struct Tex {
    pub tex: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub w: u32,
    pub h: u32,
}

/// A finished picture, less the album art: the room, the light falling on
/// the art, and where the art goes. This is what is kept and what is shown.
pub struct Layers {
    pub w: u32,
    pub h: u32,
    pub base: Tex,
    /// The part of the picture the other two are of: x, y, width, height.
    /// It has to have all the album art in it, and need have no more.
    pub covers: [u32; 4],
    pub art: Tex,
    pub uv: Tex,
}

pub(super) fn tex_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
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

pub(super) fn buf_entry(binding: u32, ty: wgpu::BufferBindingType) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

pub(super) fn smp_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

impl Gpu {
    /// `SPINDLE_SOFTWARE=1` does without ray tracing hardware even where
    /// there is some, to see what everybody else sees.
    pub fn new() -> Result<Gpu, String> {
        Gpu::open(std::env::var_os("SPINDLE_SOFTWARE").is_none())
    }

    pub fn open(use_hardware: bool) -> Result<Gpu, String> {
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
        let hardware = use_hardware && trace::has_hardware(&adapter);
        let mut wanted = wgpu::DeviceDescriptor { label: Some("spindle"), ..Default::default() };
        if hardware {
            wanted.required_features |= wgpu::Features::EXPERIMENTAL_RAY_QUERY;
            // SAFETY: this accepts that the feature is young, nothing more.
            wanted.experimental_features = unsafe { wgpu::ExperimentalFeatures::enabled() };
            limits = limits.using_acceleration_structure_values(have);
        }
        wanted.required_limits = limits;
        let (device, queue) = pollster::block_on(adapter.request_device(&wanted)).map_err(|e| format!("could not open the GPU: {e}"))?;

        let mut entries = vec![buf_entry(0, wgpu::BufferBindingType::Uniform)];
        for b in 1..=7 {
            entries.push(tex_entry(b));
        }
        entries.push(smp_entry(8));
        entries.extend((9..=12).map(tex_entry));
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
        Ok(Gpu {
            device,
            queue,
            instance,
            adapter,
            hardware,
            tracer: OnceLock::new(),
            comp_bgl,
            comp_shader,
            comp_layout,
            comp_pipes: Default::default(),
            arm_pipes: OnceLock::new(),
            sampler,
            black,
        })
    }

    /// The means to trace. It is made when it is first needed: a room that
    /// has been baked before can be shown without it.
    pub(super) fn tracer(&self) -> &Tracer {
        self.tracer.get_or_init(|| Tracer::new(&self.device, self.hardware))
    }

    /// Make it now, so that nobody has to wait for it later.
    pub fn get_ready(&self) {
        self.tracer();
    }

    pub(super) fn arm_pipes(&self) -> &ArmPipes {
        self.arm_pipes.get_or_init(|| ArmPipes::new(&self.device))
    }

    pub(super) fn comp_pipe(&self, format: wgpu::TextureFormat, entry: &'static str) -> Arc<wgpu::RenderPipeline> {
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
        let pipe = Arc::new(pipe);
        pipes.push((format, entry, pipe.clone()));
        pipe
    }

    pub fn tex(&self, w: u32, h: u32, format: wgpu::TextureFormat, label: &str) -> Tex {
        make_tex(&self.device, w, h, format, 1, label)
    }

    /// A texture only to be read from, with this in it, top row first.
    pub fn flat(&self, w: u32, h: u32, format: wgpu::TextureFormat, px: &[u8]) -> Tex {
        let tex = self.device.create_texture_with_data(
            &self.queue,
            &wgpu::TextureDescriptor {
                label: Some("kept"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            px,
        );
        let view = tex.create_view(&Default::default());
        Tex { tex, view, w, h }
    }

    pub fn layers(&self, w: u32, h: u32) -> Layers {
        Layers { w, h, base: self.tex(w, h, HDR, "base"), covers: [0, 0, w, h], art: self.tex(w, h, HDR, "art"), uv: self.tex(w, h, HDR, "uv") }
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

    /// What one of the passes in `comp.wgsl` works from. A texture that is
    /// not given is black.
    pub(super) fn comp_bind(&self, raw: &CompRaw, given: &[(Slot, &Tex)]) -> wgpu::BindGroup {
        let ubo = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("develop"),
            contents: bytemuck::bytes_of(raw),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let tex = |binding: u32| {
            let tex = given.iter().find(|(slot, _)| *slot as u32 == binding).map_or(&self.black, |(_, tex)| tex);
            wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(&tex.view) }
        };
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: ubo.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 8, resource: wgpu::BindingResource::Sampler(&self.sampler) },
        ];
        entries.extend((1..=7).chain(9..=12).map(tex));
        self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("develop"), layout: &self.comp_bgl, entries: &entries })
    }

    pub(super) fn fullscreen(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup) {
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
        raw.covers = layers.covers.map(|v| v as f32);
        let mut enc = self.device.create_command_encoder(&Default::default());
        let bind = self.comp_bind(&raw, &[(Slot::Base, &layers.base), (Slot::Art, &layers.art)]);
        self.fullscreen(&mut enc, &a.view, &self.comp_pipe(HDR, "fs_bright"), &bind);
        let blur = self.comp_pipe(HDR, "fs_blur");
        for round in 0..2 {
            let step = 1.6 + round as f32 * 2.2;
            raw.rect = [step / w as f32, 0.0, 0.0, 0.0];
            let bind = self.comp_bind(&raw, &[(Slot::Bloom, &a)]);
            self.fullscreen(&mut enc, &b.view, &blur, &bind);
            raw.rect = [0.0, step / h as f32, 0.0, 0.0];
            let bind = self.comp_bind(&raw, &[(Slot::Bloom, &b)]);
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
    /// `light` is what `Pass::Room` gathered and `first` what `Pass::First`
    /// found; `g` has the lens they were gathered through, from which the
    /// filter works out where in the room each pixel is.
    pub(super) fn resolve(&self, light: &[Tex], first: &[Tex], samples: u32, g: &Globals, into: &Layers) {
        let [base, art, uv, bounced] = light else { return };
        let [tone, land] = first else { return };
        let (w, h) = (into.w, into.h);
        let guide = self.tex(w, h, HDR, "guide with art");
        let scratch = [self.tex(w, h, HDR, "scratch a"), self.tex(w, h, HDR, "scratch b")];
        let root = (samples.max(1) as f32).sqrt();
        let mut u = CompRaw::zeroed();
        u.size = [w as f32, h as f32, 0.0, 1.0];
        u.rect = [g.cam_right[3], g.cam_up[3], 0.0, 0.0];
        u.art = [w as f32, h as f32, g.cam_fwd[3], 0.0];
        let mut enc = self.device.create_command_encoder(&Default::default());

        let bind = self.comp_bind(&u, &[(Slot::Art, art), (Slot::Uv, uv), (Slot::Sleeve, land)]);
        self.fullscreen(&mut enc, &guide.view, &self.comp_pipe(HDR, "fs_guide"), &bind);

        // Noise falls with the square root of the samples, and the filter
        // lets go at the same rate: fewer rounds, and less forgiving ones.
        let rounds = if samples < 96 { 5 } else { 4 };
        let tolerance = (9.0 / root).clamp(0.2, 2.5);
        let spark = self.comp_pipe(HDR, "fs_spark");
        let atrous = self.comp_pipe(HDR, "fs_atrous");
        let smooth = |enc: &mut wgpu::CommandEncoder, from: &Tex, last: Option<&Tex>| {
            let bind = self.comp_bind(&u, &[(Slot::Bloom, from)]);
            self.fullscreen(enc, &scratch[0].view, &spark, &bind);
            for round in 0..rounds {
                let mut v = u;
                v.size[2] = tolerance * 0.5f32.powi(round);
                v.size[3] = (1 << round) as f32;
                let (src, dst) = (&scratch[round as usize % 2], &scratch[(round as usize + 1) % 2]);
                let dst = if round + 1 == rounds { last.unwrap_or(dst) } else { dst };
                let bind = self.comp_bind(&v, &[(Slot::Bloom, src), (Slot::Sleeve, &guide)]);
                self.fullscreen(enc, &dst.view, &atrous, &bind);
            }
        };

        smooth(&mut enc, art, Some(&into.art));
        smooth(&mut enc, bounced, None);
        let glow = &scratch[rounds as usize % 2];
        let mut v = u;
        v.size[2] = (3.2 / root).clamp(0.14, 1.4);
        v.size[3] = if samples < 48 { 2.0 } else { 1.0 };
        let bind = self.comp_bind(&v, &[(Slot::Base, base), (Slot::Uv, uv), (Slot::Bloom, glow), (Slot::Label, tone)]);
        self.fullscreen(&mut enc, &into.base.view, &self.comp_pipe(HDR, "fs_fold"), &bind);

        let bind = self.comp_bind(&u, &[(Slot::Art, art), (Slot::Uv, uv)]);
        self.fullscreen(&mut enc, &into.uv.view, &self.comp_pipe(HDR, "fs_where"), &bind);
        self.queue.submit([enc.finish()]);
    }

    /// Develop a frame into `view`, as one step of `enc`.
    pub fn develop(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, format: wgpu::TextureFormat, frame: &Frame) {
        let (l, look) = (frame.layers, frame.look);
        let [label, sleeve, last] = frame.art;
        let float = |r: [u32; 4]| r.map(|v| v as f32);
        let mut raw = CompRaw::zeroed();
        raw.size = [l.w as f32, l.h as f32, 0.0, 0.0];
        raw.out = float([frame.size[0], frame.size[1], frame.from[0], frame.from[1]]);
        raw.spin = [frame.angle, 2f32.powf(look.exposure), look.grain, look.vignette];
        raw.look = [look.contrast, look.saturation, look.bloom, frame.before.map_or(1.0, |(_, t)| t)];
        raw.art = [label.w as f32, sleeve.w as f32, last.w as f32, frame.shutter];
        raw.covers = float(l.covers);
        raw.tint = [look.white[0], look.white[1], look.white[2], 0.0];
        let mut given = vec![
            (Slot::Base, &l.base),
            (Slot::Art, &l.art),
            (Slot::Uv, &l.uv),
            (Slot::Bloom, frame.bloom),
            (Slot::Label, label),
            (Slot::Sleeve, sleeve),
            (Slot::Last, last),
        ];
        if let Some(live) = frame.arm {
            let at = live.at.get();
            let plan = &live.rig.plan;
            raw.rect = float(plan.reach);
            raw.arm = float([at[0], at[1], live.picture.w, live.picture.h]);
            raw.record = plan.record;
            raw.lens = plan.lens;
            given.extend([(Slot::Arm, &live.picture), (Slot::Shade, &live.shade), (Slot::Ground, &live.rig.ground)]);
        }
        given.extend(frame.before.map(|(tex, _)| (Slot::Before, tex)));
        let bind = self.comp_bind(&raw, &given);
        self.fullscreen(enc, view, &self.comp_pipe(format, "fs"), &bind);
    }

    pub fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&Default::default())
    }

    pub fn submit(&self, enc: wgpu::CommandEncoder) {
        self.queue.submit([enc.finish()]);
    }

    /// Wait until the GPU has got as far as `index`.
    ///
    /// While one thread waits, another cannot put a frame on screen: wgpu
    /// has one lock for both. So the wait lets go every millisecond.
    pub fn wait(&self, index: wgpu::SubmissionIndex) {
        let a_moment = wgpu::PollType::Wait { submission_index: Some(index), timeout: Some(Duration::from_millis(1)) };
        while matches!(self.device.poll(a_moment.clone()), Err(wgpu::PollError::Timeout)) {}
    }

    /// Let go of whatever the GPU has finished with. That happens by itself
    /// with every frame, but not after the last one before a rest.
    pub fn tidy(&self) {
        let _ = self.device.poll(wgpu::PollType::Poll);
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
        let sent = self.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        if let Some(index) = sent {
            self.wait(index);
        }
        let data = buf.slice(..).get_mapped_range().expect("readback");
        let width = (t.w * bytes_per_pixel) as usize;
        let mut out = Vec::with_capacity(width * t.h as usize);
        for y in 0..t.h as usize {
            let start = y * row as usize;
            out.extend_from_slice(&data[start..start + width]);
        }
        out
    }
}

/// Everything one developed frame is made from.
pub struct Frame<'a> {
    pub layers: &'a Layers,
    pub bloom: &'a Tex,
    /// The label, the sleeve, and the sleeve of the record before.
    pub art: [&'a Tex; 3],
    pub arm: Option<&'a Live>,
    pub angle: f32,
    /// How far the record turns while the shutter is open.
    pub shutter: f32,
    pub look: Look,
    /// How big the whole picture is to be, whatever it was baked at.
    pub size: [u32; 2],
    /// Where in that the target begins, if it is only a part.
    pub from: [u32; 2],
    /// A picture this one is taking the place of, and how far it has got.
    pub before: Option<(&'a Tex, f32)>,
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

//! Turning a scene into finished layers, a little at a time.
//!
//! A bake is many passes over the picture, each one a handful of light
//! paths per pixel folded into a running mean. It is cut into tiles so the
//! GPU is never held for long: the desktop stays smooth while the room
//! develops, and the work can be dropped between any two tiles.

use super::bvh::Packed;
use super::gpu::{Globals, Gpu, Image, Layers, Raw, SceneGpu, Tex};
use crate::scene::deck::ArmPose;
use crate::scene::Built;
use bytemuck::Zeroable;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How much light to gather: `passes` times `spp` paths a pixel. More
/// paths, less noise.
///
/// How they are divided matters a great deal. The GPU runs neighbouring
/// pixels in step, and the longer each is kept busy the further out of step
/// they fall, with the short paths waiting on the long ones. Measured on an
/// M5, a pass of 4 paths a pixel traces a third to a half as many again per
/// second as a pass of 16, and nearly four times as many as a pass of 32.
/// So: many small passes. Below 4 there is nothing more to gain, and the running
/// mean, kept in half floats, cannot tell a late pass from none at all
/// once there have been a few hundred.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quality {
    pub passes: u32,
    pub spp: u32,
}

impl Quality {
    pub const DRAFT: Quality = Quality { passes: 4, spp: 4 };
    pub const PREVIEW: Quality = Quality { passes: 12, spp: 4 };
    pub const FINAL: Quality = Quality { passes: 64, spp: 4 };
}

/// Rays a pixel sent to find out what its first surface is. They gather no
/// light, so there can be plenty: an out-of-focus edge needs them.
const SURVEY: u32 = 32;

/// A scene on the GPU, ready to be traced from its camera at one size.
/// The heavy parts are shared, so the same room can be traced small for a
/// preview and full size for the picture that replaces it.
#[derive(Clone)]
pub struct Stage {
    pub gpu_scene: Arc<SceneGpu>,
    pub globals: Globals,
    pub built: Arc<Built>,
    arm_root: u32,
    pub w: u32,
    pub h: u32,
}

impl Stage {
    pub fn new(gpu: &Gpu, built: Built, w: u32, h: u32) -> Stage {
        let mut packed = Packed::default();
        // Materials that let a shadow ray through, tinted.
        let filters: Vec<bool> = built.mats.iter().map(|m| m.kind == 0 && m.p[3] > 0.5).collect();
        packed.push(&built.fixed, &filters);
        let arm_root = packed.push(&built.arm, &filters);
        let gpu_scene = Arc::new(gpu.upload(&packed, &built.mats, &built.atlas));
        let stage = Stage { gpu_scene, globals: Globals::zeroed(), built: Arc::new(built), arm_root, w, h };
        stage.resized(w, h)
    }

    pub fn resized(&self, w: u32, h: u32) -> Stage {
        let built = &self.built;
        let arm = built.arm_matrix(ArmPose::Parked);
        let mut globals = Globals::new(&built.camera, w, h, &built.lights, self.arm_root, arm);
        // Bounced light brighter than this is a stray spark, not a surface.
        // Measured against the exposure, so a dim room is held to a dimmer limit.
        globals.opts[1] = 4.5 / 2f32.powf(built.look.exposure);
        Stage { gpu_scene: self.gpu_scene.clone(), globals, built: built.clone(), arm_root: self.arm_root, w, h }
    }

    /// The part of the frame the tonearm and its shadow can touch, as
    /// x, y, width, height. Everything outside it is the same whatever
    /// the arm is doing.
    pub fn arm_rect(&self) -> [u32; 4] {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &self.built.arm_reach {
            if let Some((x, y)) = self.globals.project(*p) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        let pad = self.w as f32 * 0.035;
        let clamp = |v: f32, hi: u32| v.clamp(0.0, hi as f32) as u32;
        let (x0, y0) = (clamp(x0 - pad, self.w), clamp(y0 - pad, self.h));
        let (x1, y1) = (clamp(x1 + pad, self.w), clamp(y1 + pad, self.h));
        [x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)]
    }
}

/// One bake in progress.
pub struct Job {
    /// The light gathered so far, as the tracer leaves it.
    raw: Raw,
    pub quality: Quality,
    /// How long one tile should take. Short while a record is turning, so
    /// the bake never holds a frame up; longer when nothing else is moving.
    pub tile_secs: f32,
    /// Offset of `layers` within the full frame, for a bake of one region.
    origin: [u32; 2],
    pose: ArmPose,
    /// Whether the first surfaces have been noted yet. That comes before
    /// any light is gathered, and is done once.
    surveyed: bool,
    pass: u32,
    tile: usize,
    tiles: Vec<[u32; 4]>,
    tile_px: u32,
    seed: u32,
    pass_time: f32,
}

impl Job {
    /// Bake the whole frame.
    pub fn full(gpu: &Gpu, stage: &Stage, pose: ArmPose, quality: Quality) -> Job {
        Job::region(gpu, stage, pose, quality, [0, 0, stage.w, stage.h])
    }

    /// Bake only `rect` of the frame, into layers of that size.
    pub fn region(gpu: &Gpu, _stage: &Stage, pose: ArmPose, quality: Quality, rect: [u32; 4]) -> Job {
        let mut job = Job {
            raw: gpu.raw(rect[2], rect[3]),
            quality,
            tile_secs: 0.030,
            origin: [rect[0], rect[1]],
            pose,
            surveyed: false,
            pass: 0,
            tile: 0,
            tiles: vec![],
            tile_px: 128,
            seed: rect[0] * 7919 + rect[1] * 104729,
            pass_time: 0.0,
        };
        job.retile();
        job
    }

    fn retile(&mut self) {
        self.tiles.clear();
        let (w, h, t) = (self.raw.w, self.raw.h, self.tile_px);
        let mut y = 0;
        while y < h {
            let mut x = 0;
            while x < w {
                self.tiles.push([x, y, t.min(w - x), t.min(h - y)]);
                x += t;
            }
            y += t;
        }
        // Middle first: that is where the deck is, and where the eye is.
        let (cx, cy) = (w as f32 * 0.5, h as f32 * 0.5);
        self.tiles.sort_by(|a, b| {
            let d = |r: &[u32; 4]| (r[0] as f32 + r[2] as f32 * 0.5 - cx).powi(2) + (r[1] as f32 + r[3] as f32 * 0.5 - cy).powi(2);
            d(a).total_cmp(&d(b))
        });
    }

    pub fn done(&self) -> bool {
        self.pass >= self.quality.passes
    }

    /// Passes completed so far. The layers hold a whole picture once this
    /// is at least one.
    pub fn passes_done(&self) -> u32 {
        self.pass
    }

    pub fn pose(&self) -> ArmPose {
        self.pose
    }

    /// Samples every pixel has had so far.
    pub fn samples(&self) -> u32 {
        self.pass * self.quality.spp
    }

    /// The size of the picture being baked.
    pub fn size(&self) -> (u32, u32) {
        (self.raw.w, self.raw.h)
    }

    /// Turn the light gathered so far into a picture, in `into`. Worth
    /// doing after any pass: it is the cleaning that makes an early pass
    /// fit to be seen.
    pub fn resolve(&self, gpu: &Gpu, stage: &Stage, into: &Layers) {
        let tan = [stage.globals.cam_right[3], stage.globals.cam_up[3]];
        gpu.resolve(&self.raw, self.samples(), tan, [stage.w, stage.h], self.origin, into);
    }

    /// The same, into layers of its own.
    pub fn resolved(&self, gpu: &Gpu, stage: &Stage) -> Layers {
        let layers = gpu.layers(self.raw.w, self.raw.h);
        self.resolve(gpu, stage, &layers);
        layers
    }

    pub fn progress(&self) -> f32 {
        (self.pass as f32 + self.tile as f32 / self.tiles.len().max(1) as f32) / self.quality.passes as f32
    }

    /// Trace tiles until `budget` has gone by or the bake is finished.
    /// Returns true when a pass was completed during this call.
    pub fn step(&mut self, gpu: &Gpu, stage: &Stage, budget: Duration) -> bool {
        let start = Instant::now();
        let mut finished_pass = false;
        while !self.done() {
            let mut g = stage.globals;
            let arm = stage.built.arm_matrix(self.pose);
            g.arm_inv = arm.inverse().to_cols_array();
            g.arm_fwd = arm.to_cols_array();
            g.res[2] = self.origin[0] as f32;
            g.res[3] = self.origin[1] as f32;
            // The seed stays put from pass to pass: each pixel carries on
            // down its own sequence from where the last pass left it.
            g.counts[0] = self.seed;
            g.counts[1] = self.quality.spp;
            g.opts[3] = (self.pass * self.quality.spp) as f32;
            if !self.surveyed {
                g.counts[1] = SURVEY;
                gpu.trace_first(&stage.gpu_scene, &g, &self.raw, self.tiles[self.tile]);
                self.tile += 1;
                if self.tile == self.tiles.len() {
                    self.tile = 0;
                    self.surveyed = true;
                }
                if start.elapsed() >= budget {
                    break;
                }
                continue;
            }
            let before = Instant::now();
            gpu.trace(&stage.gpu_scene, &g, &self.raw, self.pass, self.tiles[self.tile]);
            self.pass_time += before.elapsed().as_secs_f32();
            self.tile += 1;
            if self.tile == self.tiles.len() {
                self.tile = 0;
                self.pass += 1;
                finished_pass = true;
                // Aim each tile at a few tens of milliseconds: long enough
                // to be efficient, short enough that nothing else stutters.
                let per_px = self.pass_time / (self.raw.w * self.raw.h) as f32;
                self.pass_time = 0.0;
                let want = ((self.tile_secs / per_px.max(1e-9)).sqrt() as u32).clamp(64, 512) / 32 * 32;
                if want != self.tile_px && !self.done() {
                    self.tile_px = want;
                    self.retile();
                }
            }
            if start.elapsed() >= budget {
                break;
            }
        }
        finished_pass
    }
}

/// Bake a whole frame and return the finished layers with their glow.
pub fn bake_now(gpu: &Gpu, stage: &Stage, pose: ArmPose, quality: Quality) -> (Arc<Layers>, Tex) {
    let mut job = Job::full(gpu, stage, pose, quality);
    while !job.done() {
        job.step(gpu, stage, Duration::from_secs(3600));
    }
    let layers = job.resolved(gpu, stage);
    let bloom = gpu.bloom(&layers, stage.built.look.exposure);
    (Arc::new(layers), bloom)
}

/// Develop finished layers into an image.
#[allow(clippy::too_many_arguments)]
pub fn develop_image(gpu: &Gpu, stage: &Stage, layers: &Layers, bloom: &Tex, label: &Tex, sleeve: &Tex, last: &Tex, angle: f32) -> Image {
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let out = gpu.tex(layers.w, layers.h, format, "still");
    let mut enc = gpu.encoder();
    gpu.develop(
        &mut enc,
        &out.view,
        format,
        &super::gpu::Frame { layers, bloom, label, sleeve, last, arm: None, angle, look: stage.built.look, fade: 1.0, grain_seed: 0.0 },
    );
    gpu.submit(enc);
    gpu.read(&out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{self, cover, presets, pressing};

    /// How far apart two pictures are, inside `rect` or outside it: the
    /// mean difference in levels of 255, and how many pixels differ by
    /// more than noise accounts for.
    fn differ(a: &Image, b: &Image, rect: [u32; 4], inside: bool) -> (f64, usize) {
        let (mut sum, mut far, mut n) = (0.0, 0, 0usize);
        for y in 0..a.h {
            for x in 0..a.w {
                let within = x >= rect[0] && y >= rect[1] && x < rect[0] + rect[2] && y < rect[1] + rect[3];
                if within != inside {
                    continue;
                }
                let i = ((y * a.w + x) * 4) as usize;
                let d = (0..3).map(|c| a.rgba[i + c].abs_diff(b.rgba[i + c])).max().unwrap_or(0);
                sum += d as f64;
                far += (d > 24) as usize;
                n += 1;
            }
        }
        (sum / n.max(1) as f64, far)
    }

    /// Moving the arm re-bakes only the part of the frame it can reach.
    /// That is sound only if the patch comes out as a whole bake would,
    /// and if nothing outside it depended on where the arm was.
    #[test]
    fn a_patch_matches_a_whole_bake() {
        // Tracing needs a GPU. Without one there is nothing to check.
        let Ok(gpu) = Gpu::new() else { return };
        // The scene whose low sun throws the arm's shadow furthest, and
        // whose patch runs to two edges of the frame.
        let preset = presets::find("overhead").expect("the overhead scene");
        let stage = Stage::new(&gpu, scene::build(&preset, &pressing::black()), 640, 360);
        let quality = Quality { passes: 16, spp: 4 };
        let playing = ArmPose::Playing(1.0);
        let art = gpu.art(&cover::cover("spindle", 64));

        let (room, bloom) = bake_now(&gpu, &stage, ArmPose::Parked, quality);
        let develop = |layers: &Layers| develop_image(&gpu, &stage, layers, &bloom, &art, &art, &art, 0.0);
        let parked = develop(&room);
        let whole = develop(&bake_now(&gpu, &stage, playing, quality).0);

        let rect = stage.arm_rect();
        let mut job = Job::region(&gpu, &stage, playing, quality, rect);
        while !job.done() {
            job.step(&gpu, &stage, Duration::from_secs(3600));
        }
        gpu.commit(&job.resolved(&gpu, &stage), &room, rect[0], rect[1]);
        let patched = develop(&room);

        // Outside the patch nothing was touched,
        assert_eq!(differ(&patched, &parked, rect, false), (0.0, 0));
        // and nothing needed to be: the arm's shadow does not reach there.
        let (_, stale) = differ(&parked, &whole, rect, false);
        assert!(stale * 2000 < (parked.w * parked.h) as usize, "{stale} pixels outside the patch depend on the arm");
        // Inside, the patch is the whole bake over again, give or take the noise.
        let (after, _) = differ(&patched, &whole, rect, true);
        let (before, _) = differ(&parked, &whole, rect, true);
        assert!(after < before * 0.5, "the patch is {after:.2} levels from a whole bake; leaving the arm where it was is {before:.2}");
    }
}

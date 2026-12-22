//! Turning a scene into a picture, a little at a time.
//!
//! A bake is many passes over the picture, each one a handful of light
//! paths per pixel folded into a running mean. It is cut into tiles so the
//! GPU is never held for long: the desktop stays smooth while the room
//! develops, and the work can be dropped between any two tiles.
//!
//! The room is baked without its tonearm, which moves; that is baked apart,
//! in the few places `arm.rs` needs it.

use super::arm::{self, Key, Rig};
use super::gpu::{Frame, Globals, Gpu, Image, Layers, Look, Tex};
use super::trace::{Pass, SceneGpu};
use crate::scene::deck::ArmPose;
use crate::scene::pressing::Pressing;
use crate::scene::{self, Built, Preset};
use crate::support::textfit::{self, Survey};
use bytemuck::Zeroable;
use std::sync::Arc;
use std::time::Instant;

/// How much light to gather: `passes` times `spp` paths a pixel. More
/// paths, less noise.
///
/// How they are divided matters a great deal. The GPU runs neighbouring
/// pixels in step, and the longer each is kept busy the further out of step
/// they fall, with the short paths waiting on the long ones. Measured on an
/// M5, a pass of 4 paths a pixel is the quickest there is, with ray tracing
/// hardware and without it, though without it far more is lost by straying:
/// a pass of 32 then takes four times as long for the same light.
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
const SURVEY: Quality = Quality { passes: 1, spp: 32 };

/// How hard to work the GPU.
#[derive(Clone, Copy, Debug)]
pub struct Pace {
    /// How long one tile should take. Short while a record is turning, so
    /// the bake never holds a frame up; longer when nothing else is moving.
    pub tile_secs: f32,
    /// Hand each tile over before the last is done, so that the GPU is
    /// never without one. Otherwise each is waited for.
    pub nonstop: bool,
}

impl Pace {
    pub const FLAT_OUT: Pace = Pace { tile_secs: 0.030, nonstop: true };
}

/// A scene on the GPU, ready to be traced from its camera at one size.
/// The heavy parts are shared, so the same room can be traced small for a
/// preview and full size for the picture that replaces it.
#[derive(Clone)]
pub struct Stage {
    pub scene: Arc<SceneGpu>,
    pub globals: Globals,
    pub built: Arc<Built>,
    pub w: u32,
    pub h: u32,
}

impl Stage {
    pub fn new(gpu: &Gpu, preset: &Preset, press: &Pressing, (w, h): (u32, u32)) -> Stage {
        std::thread::scope(|s| {
            // Both take a moment, and neither needs the other.
            s.spawn(|| gpu.get_ready());
            let built = scene::build(preset, press);
            let scene = Arc::new(gpu.upload(&built));
            Stage { scene, globals: Globals::zeroed(), built: Arc::new(built), w, h }.resized(w, h)
        })
    }

    pub fn resized(&self, w: u32, h: u32) -> Stage {
        let built = &self.built;
        let mut globals = Globals::new(&built.camera, w, h, &built.lights, self.scene.tag);
        // Bounced light brighter than this is a stray spark, not a surface.
        // Measured against the exposure, so a dim room is held to a dimmer limit.
        globals.opts[1] = 4.5 / 2f32.powf(built.look.exposure);
        Stage { scene: self.scene.clone(), globals, built: built.clone(), w, h }
    }
}

/// One kind of pass over one rectangle of the picture, run as many times
/// as it takes, a tile at a time.
pub struct Sweep {
    pass: Pass,
    pub targets: Vec<Tex>,
    globals: Globals,
    quality: Quality,
    w: u32,
    h: u32,
    nth: u32,
    tile: usize,
    tiles: Vec<[u32; 4]>,
    tile_px: u32,
    secs: f32,
    before: Option<wgpu::SubmissionIndex>,
}

impl Sweep {
    /// `rect` is in pixels of the picture shrunk `scale` times, as the
    /// targets will be. `pose` is where the arm is, for a pass that has it.
    pub fn new(gpu: &Gpu, stage: &Stage, pass: Pass, quality: Quality, rect: [u32; 4], scale: u32, pose: Option<ArmPose>) -> Sweep {
        let mut globals = stage.globals;
        globals.res = [stage.w as f32 / scale as f32, stage.h as f32 / scale as f32, rect[0] as f32, rect[1] as f32];
        globals.counts[1] = quality.spp;
        if let Some(pose) = pose {
            let arm = stage.built.arm_matrix(pose);
            globals.arm_fwd = arm.to_cols_array();
            globals.arm_inv = arm.inverse().to_cols_array();
        }
        let targets = pass.formats().iter().map(|&format| gpu.tex(rect[2], rect[3], format, "gathered")).collect();
        let mut sweep = Sweep {
            pass,
            targets,
            globals,
            quality,
            w: rect[2],
            h: rect[3],
            nth: 0,
            tile: 0,
            tiles: vec![],
            tile_px: 128,
            secs: 0.0,
            before: None,
        };
        sweep.retile();
        sweep
    }

    fn retile(&mut self) {
        self.tiles.clear();
        let (w, h, t) = (self.w, self.h, self.tile_px);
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
        self.nth >= self.quality.passes
    }

    /// Whole passes so far. The targets hold a picture once there is one.
    pub fn passes_done(&self) -> u32 {
        self.nth
    }

    /// Paths every pixel has had so far.
    pub fn samples(&self) -> u32 {
        self.nth * self.quality.spp
    }

    pub fn progress(&self) -> f32 {
        (self.nth as f32 + self.tile as f32 / self.tiles.len() as f32) / self.quality.passes as f32
    }

    /// Trace one tile. Returns true when that finished a pass.
    pub fn step(&mut self, gpu: &Gpu, scene: &SceneGpu, pace: Pace) -> bool {
        if self.done() {
            return false;
        }
        let start = Instant::now();
        // The seed stays put from pass to pass: each pixel carries on down
        // its own sequence from where the last pass left it.
        self.globals.opts[3] = self.samples() as f32;
        let now = gpu.trace(scene, &self.globals, self.pass, &self.targets, self.nth, self.tiles[self.tile]);
        // Waiting for the tile before this one, while this one runs, leaves
        // no gap between them; and as each such wait is as long as one tile
        // takes, it times them too.
        let wait = if pace.nonstop { std::mem::replace(&mut self.before, now) } else { now };
        if let Some(index) = wait {
            gpu.wait(index);
        }
        self.secs += start.elapsed().as_secs_f32();
        self.tile += 1;
        if self.tile < self.tiles.len() {
            return false;
        }
        self.tile = 0;
        self.nth += 1;
        // Aim each tile at the time asked for: long enough to be efficient,
        // short enough that nothing else stutters.
        let per_px = self.secs / (self.w * self.h) as f32;
        self.secs = 0.0;
        let want = ((pace.tile_secs / per_px.max(1e-9)).sqrt() as u32).clamp(64, 640) / 32 * 32;
        if want != self.tile_px {
            self.tile_px = want;
            self.retile();
        }
        true
    }
}

/// The room being baked, without its tonearm.
pub struct RoomJob {
    survey: Sweep,
    light: Sweep,
}

impl RoomJob {
    pub fn new(gpu: &Gpu, stage: &Stage, quality: Quality) -> RoomJob {
        let all = [0, 0, stage.w, stage.h];
        RoomJob {
            survey: Sweep::new(gpu, stage, Pass::First, SURVEY, all, 1, None),
            light: Sweep::new(gpu, stage, Pass::Room, quality, all, 1, None),
        }
    }

    pub fn done(&self) -> bool {
        self.light.done()
    }

    pub fn passes_done(&self) -> u32 {
        self.light.passes_done()
    }

    pub fn progress(&self) -> f32 {
        self.light.progress()
    }

    /// Trace one tile. Returns true when a pass over the picture is done.
    pub fn step(&mut self, gpu: &Gpu, stage: &Stage, pace: Pace) -> bool {
        if !self.survey.done() {
            self.survey.step(gpu, &stage.scene, pace);
            return false;
        }
        self.light.step(gpu, &stage.scene, pace)
    }

    /// Turn the light gathered so far into a picture. Worth doing after any
    /// pass: it is the cleaning that makes an early pass fit to be seen.
    /// Whatever is drawn from `into` meanwhile sees it as it was or as it
    /// will be, and nothing between.
    pub fn resolve(&self, gpu: &Gpu, stage: &Stage, into: &Layers) {
        gpu.resolve(&self.light.targets, &self.survey.targets, self.light.samples(), &stage.globals, into);
    }
}

/// The arm being baked in one of its places: what it looks like there, and
/// what it does to the light on everything round it.
pub struct KeyJob {
    pub pose: ArmPose,
    at: [u32; 2],
    own: Sweep,
    shade: Sweep,
}

impl KeyJob {
    pub fn new(gpu: &Gpu, stage: &Stage, rig: &Rig, pose: ArmPose, quality: Quality) -> KeyJob {
        let own = rig.frame(pose);
        // The arm is a few pixels in a hundred and all of it glitters, so
        // it can have, and needs, more light than the rest.
        let rich = Quality { passes: quality.passes * 2, spp: quality.spp };
        KeyJob {
            pose,
            at: [own[0], own[1]],
            own: Sweep::new(gpu, stage, Pass::Own, rich, own, 1, Some(pose)),
            shade: Sweep::new(gpu, stage, Pass::Shade, quality, rig.half_reach(), arm::SHADE_SCALE, Some(pose)),
        }
    }

    pub fn done(&self) -> bool {
        self.own.done() && self.shade.done()
    }

    pub fn step(&mut self, gpu: &Gpu, stage: &Stage, pace: Pace) {
        let sweep = if self.shade.done() { &mut self.own } else { &mut self.shade };
        sweep.step(gpu, &stage.scene, pace);
    }

    /// `land` is what `survey` finds over `Rig::half_reach`.
    pub fn resolved(&self, gpu: &Gpu, rig: &Rig, land: &Tex) -> Key {
        gpu.settle(rig, land, self.pose, self.at, &self.own.targets[0], &self.shade.targets, self.shade.samples())
    }
}

/// Find out the lie of the land, with the arm gone: which way each surface
/// faces, and how far off it is. `rect` is in pixels of the picture shrunk
/// `scale` times.
pub fn survey(gpu: &Gpu, stage: &Stage, rect: [u32; 4], scale: u32, pace: Pace) -> Tex {
    let mut sweep = Sweep::new(gpu, stage, Pass::First, SURVEY, rect, scale, None);
    while !sweep.done() {
        sweep.step(gpu, &stage.scene, pace);
    }
    sweep.targets.swap_remove(1)
}

/// The same for the part of the picture the arm's shade is traced over, at
/// the size it is traced.
pub fn survey_shade(gpu: &Gpu, stage: &Stage, rig: &Rig, pace: Pace) -> Tex {
    survey(gpu, stage, rig.half_reach(), arm::SHADE_SCALE, pace)
}

/// A room with its tonearm, ready to be drawn with the arm in any of the
/// places in `keys` exactly, and anywhere between them very nearly.
#[derive(Clone)]
pub struct Room {
    pub layers: Arc<Layers>,
    pub bloom: Arc<Tex>,
    pub look: Look,
    pub rig: Arc<Rig>,
    pub keys: Vec<Arc<Key>>,
}

/// Bake a room at one go, with the arm in each of `poses`.
pub fn bake_now(gpu: &Gpu, stage: &Stage, poses: &[ArmPose], quality: Quality) -> Room {
    let pace = Pace::FLAT_OUT;
    let look = stage.built.look;
    let layers = gpu.layers(stage.w, stage.h);
    let mut job = RoomJob::new(gpu, stage, quality);
    while !job.done() {
        job.step(gpu, stage, pace);
    }
    job.resolve(gpu, stage, &layers);
    drop(job);
    let bloom = gpu.bloom(&layers, look.exposure);
    let rig = Arc::new(Rig::new(gpu, stage, pace));
    let keys = trace_arm(gpu, stage, &rig, poses, quality);
    Room { layers: Arc::new(layers), bloom: Arc::new(bloom), look, rig, keys }
}

/// Trace the arm in each of `poses`.
fn trace_arm(gpu: &Gpu, stage: &Stage, rig: &Rig, poses: &[ArmPose], quality: Quality) -> Vec<Arc<Key>> {
    let pace = Pace::FLAT_OUT;
    let land = survey_shade(gpu, stage, rig, pace);
    let key = |&pose| {
        let mut job = KeyJob::new(gpu, stage, rig, pose, quality);
        while !job.done() {
            job.step(gpu, stage, pace);
        }
        Arc::new(job.resolved(gpu, rig, &land))
    };
    poses.iter().map(key).collect()
}

/// Develop a room into an image of any size, with the arm at `pose`. `art`
/// is the label, the sleeve and the sleeve before it.
pub fn develop_image(gpu: &Gpu, room: &Room, pose: ArmPose, art: [&Tex; 3], angle: f32, (w, h): (u32, u32)) -> Image {
    let format = wgpu::TextureFormat::Rgba8UnormSrgb;
    let out = gpu.tex(w, h, format, "still");
    let live = room.rig.live(gpu);
    let mut enc = gpu.encoder();
    gpu.place(&mut enc, &live, &arm::nearest(&room.keys, pose), pose);
    let frame = Frame {
        layers: &room.layers,
        bloom: &room.bloom,
        art,
        arm: Some(&live),
        angle,
        shutter: 0.0,
        look: room.look,
        size: [w, h],
        from: [0, 0],
        before: None,
    };
    gpu.develop(&mut enc, &out.view, format, &frame);
    gpu.submit(enc);
    gpu.read(&out)
}

/// Look at a room to see where words could be read on it. A small picture
/// will do for that, and the covers in it are out of bounds whatever is on
/// them, so they are left black.
pub fn look_over(gpu: &Gpu, room: &Room, pose: ArmPose) -> Survey {
    let pixels = develop_image(gpu, room, pose, [&gpu.black; 3], 0.0, textfit::LOOK);
    let (layers, uv) = (&room.layers, gpu.read_raw(&room.layers.uv, 8));
    let [x0, y0, w, h] = layers.covers;
    Survey::new(&pixels, |x, y| {
        let (x, y) = ((x * layers.w / pixels.w).wrapping_sub(x0), (y * layers.h / pixels.h).wrapping_sub(y0));
        let at = (y.wrapping_mul(w).wrapping_add(x) * 8) as usize;
        // How much of the pixel is art, as a half float.
        x < w && y < h && uv[at + 6..at + 8] != [0, 0]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::cache::half;
    use crate::scene::{cover, deck, presets, pressing};

    const SIZE: (u32, u32) = (480, 270);
    const ENOUGH: Quality = Quality { passes: 12, spp: 4 };

    fn stage(gpu: &Gpu, id: &str) -> Stage {
        Stage::new(gpu, &presets::get(id), &pressing::black(), SIZE)
    }

    fn develop(gpu: &Gpu, room: &Room, pose: ArmPose) -> Image {
        let art = gpu.art(&cover::cover("spindle", 64));
        develop_image(gpu, room, pose, [&art; 3], 0.0, SIZE)
    }

    /// How far apart two pictures are, in levels of 255: the root of the
    /// mean square.
    fn apart(a: &Image, b: &Image) -> f64 {
        let sum: f64 = a.rgba.iter().zip(&b.rgba).map(|(a, b)| (a.abs_diff(*b) as f64).powi(2)).sum();
        (sum / a.rgba.len() as f64).sqrt()
    }

    /// The arm is traced in a few places and drawn everywhere else from
    /// those. That has to look as if it had been traced there.
    #[test]
    fn an_arm_between_keys_is_as_good_as_traced() {
        // Tracing needs a GPU. Without one there is nothing to check.
        let Ok(gpu) = Gpu::new() else { return };
        // As far from any key as it gets: half way between the two on the
        // way over to the record, and half way between two across a side.
        let places = arm::places();
        let over = ArmPose { yaw: (places[1].yaw + places[2].yaw) / 2.0, lift: deck::RAISED };
        for id in ["overhead", "lamplight"] {
            let stage = stage(&gpu, id);
            let room = bake_now(&gpu, &stage, &places, ENOUGH);
            for pose in [over, ArmPose::playing(0.375)] {
                let truth = Room { keys: trace_arm(&gpu, &stage, &room.rig, &[pose], ENOUGH), ..room.clone() };
                let truth = develop(&gpu, &truth, pose);
                let (drawn, unmoved) = (apart(&develop(&gpu, &room, pose), &truth), apart(&develop(&gpu, &room, places[0]), &truth));
                assert!(drawn < 1.2 && drawn < unmoved * 0.2, "{id}: {drawn:.2} levels off at {pose:?}; not moving it is {unmoved:.2} off");
            }
        }
    }

    /// Beyond `Rig::reach` a room is drawn as if there were no arm. That is
    /// sound only if the arm leaves it alone. The scene is the one whose
    /// low sun throws the arm's shadow furthest.
    #[test]
    fn nothing_beyond_its_reach_depends_on_the_arm() {
        let Ok(gpu) = Gpu::new() else { return };
        let stage = stage(&gpu, "overhead");
        let [x0, y0, w, h] = Rig::new(&gpu, &stage, Pace::FLAT_OUT).plan.reach;
        for pose in [ArmPose::parked(), ArmPose::playing(0.0), ArmPose::playing(1.0)] {
            let mut sweep = Sweep::new(&gpu, &stage, Pass::Shade, ENOUGH, [0, 0, SIZE.0, SIZE.1], 1, Some(pose));
            while !sweep.done() {
                sweep.step(&gpu, &stage.scene, Pace::FLAT_OUT);
            }
            // With the arm and without it, summed over squares big enough to
            // even out the odd path that strays into it.
            const SQUARE: u32 = 10;
            let light = |tex: &Tex| {
                let bytes = gpu.read_raw(tex, 8);
                let mut squares = vec![0.0; (SIZE.0 / SQUARE * SIZE.1 / SQUARE) as usize];
                for (i, px) in bytes.chunks_exact(8).enumerate() {
                    let (x, y) = (i as u32 % SIZE.0 / SQUARE, i as u32 / SIZE.0 / SQUARE);
                    squares[(y * (SIZE.0 / SQUARE) + x) as usize] += half(u16::from_le_bytes([px[2], px[3]]));
                }
                squares
            };
            let (there, gone) = (light(&sweep.targets[0]), light(&sweep.targets[1]));
            for (i, (there, gone)) in there.iter().zip(&gone).enumerate() {
                let (x, y) = (i as u32 % (SIZE.0 / SQUARE) * SQUARE, i as u32 / (SIZE.0 / SQUARE) * SQUARE);
                let within = x + SQUARE > x0 && y + SQUARE > y0 && x < x0 + w && y < y0 + h;
                assert!(within || (there - gone).abs() < gone * 0.06 + 0.02, "at {x}, {y} the arm turns {gone} into {there}");
            }
        }
    }

    /// The two ways of finding what a ray runs into have to agree, or a Mac
    /// without the hardware for it would show a different room.
    #[test]
    fn hardware_and_software_agree() {
        let (Ok(hard), Ok(soft)) = (Gpu::open(true), Gpu::open(false)) else { return };
        if !hard.hardware {
            return;
        }
        let pose = ArmPose::playing(0.5);
        let [a, b] = [&hard, &soft].map(|gpu| develop(gpu, &bake_now(gpu, &stage(gpu, "lamplight"), &[pose], Quality::DRAFT), pose));
        let off = apart(&a, &b);
        assert!(off < 0.3, "{off:.2} levels apart");
    }
}

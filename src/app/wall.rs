//! One display's wallpaper: a window under the desktop icons, the room baked
//! for it, and the captions printed over the picture.

use std::ffi::c_void;
use std::sync::Arc;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontDescriptorSystemDesignRounded, NSFontWeightBold, NSFontWeightMedium, NSFontWeightSemibold, NSLineBreakMode,
    NSScreen, NSShadow, NSTextAlignment, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::CAMetalLayer;

use crate::render::bake::{Job, Quality, Stage};
use crate::render::cache;
use crate::render::gpu::{Frame, Gpu, Layers, Look, Tex};
use crate::scene::deck::ArmPose;
use crate::scene::{Align, TextPlacement};
use crate::support::textfit;

/// A whole room: 128 paths a pixel. With the bounced light cleaned
/// separately that leaves less noise than 160 did before, in rather less
/// time; `scripts/noise.py` is how that was measured.
pub const FINISHED: Quality = Quality { passes: 32, spp: 4 };
/// A bake is speckled until it has had this many passes, and a speckled
/// room is worse than a short wait: the old picture stays up until then.
const PRESENTABLE: u32 = 8;
/// Once a room is on screen it is cleaned and shown again every so many
/// passes, not every one: cleaning costs about as much as a pass does.
const REFRESH: u32 = 4;
/// The arm in a new place.
const PATCH: Quality = Quality { passes: 32, spp: 4 };
/// A retina panel has more pixels than a soft-focus room has detail. Past
/// this the bake is scaled up to fit, which costs nothing anyone can see
/// and saves most of a minute.
const LONG_EDGE: f32 = 2560.0;
const DEVELOPED: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowLevelForKey(key: i32) -> i32;
}
const DESKTOP_ICON_LEVEL_KEY: i32 = 18;

/// The album art in play, shared by every display.
pub struct Art {
    pub label: Arc<Tex>,
    pub sleeve: Arc<Tex>,
    pub last: Arc<Tex>,
}

/// The tonearm somewhere new, baked over just the part of the frame it
/// can reach and dissolved in once it is ready.
struct Patch {
    /// The bake, until it is done.
    job: Option<Job>,
    layers: Arc<Layers>,
    rect: [u32; 4],
    pose: ArmPose,
    blend: f32,
    /// Baked ahead of need: kept for later, not shown now.
    spare: bool,
}

pub struct Wall {
    pub display: String,
    window: Retained<NSWindow>,
    _layer: Retained<CAMetalLayer>,
    surface: wgpu::Surface<'static>,
    format: wgpu::TextureFormat,
    pixels: (u32, u32),
    points: (f64, f64),
    /// What the Dock and menu bar leave free: left, bottom.
    inset: (f64, f64),

    stage: Option<Stage>,
    small: Option<Stage>,
    job: Option<Job>,
    job_is_final: bool,
    main: Option<Arc<Layers>>,
    main_is_final: bool,
    /// When the room on its way in was asked for, to time how long it takes.
    asked: std::time::Instant,
    /// The name the finished bake is kept under.
    key: String,
    bloom: Option<Tex>,
    pose: ArmPose,
    patch: Option<Patch>,
    /// Arm positions already baked for this room. Lifting the arm off a
    /// record should not have to wait for a bake, so the rest position is
    /// made ahead of time and every position visited is kept.
    poses: Vec<(ArmPose, Arc<Layers>)>,
    /// The grade of the picture on screen, which during a change of room
    /// is still the old room's.
    look: Look,

    developed: Option<Tex>,
    /// The picture being dissolved away from, and how far along that is.
    before: Option<Tex>,
    mix: f32,
    mix_secs: f32,
    shown_once: bool,
    dirty: bool,

    source: Retained<NSTextField>,
    title: Retained<NSTextField>,
    artist: Retained<NSTextField>,
    lines: [Retained<NSTextField>; 3],
    status: Retained<NSTextField>,
    name: String,
    percent: i32,
    placement: TextPlacement,
    /// Where the lyric actually goes: the clearest stretch of wall near
    /// where the scene asked for it, found by looking at the picture.
    spot: Option<TextPlacement>,
    lyric_dark: bool,
    caption_dark: bool,
    /// The picture has changed and the text has not been fitted to it yet.
    text_stale: bool,
    text_moved: bool,
}

fn label(mtm: MainThreadMarker, font: &NSFont, wraps: bool, parent: &NSView) -> Retained<NSTextField> {
    let field = if wraps {
        let field = NSTextField::wrappingLabelWithString(&NSString::new(), mtm);
        field.setSelectable(false);
        field.setMaximumNumberOfLines(2);
        field
    } else {
        let field = NSTextField::labelWithString(&NSString::new(), mtm);
        field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        field
    };
    field.setFont(Some(font));
    field.setHidden(true);
    parent.addSubview(&field);
    field
}

/// Colour a line for what is behind it: white on a dark wall, near-black
/// on a sunlit one, each with a soft halo of the other so an edge of
/// shadow passing under a word does not swallow it.
fn ink(field: &NSTextField, dark: bool, alpha: f64) {
    let (text, halo) = if dark { (0.07, 1.0) } else { (1.0, 0.0) };
    field.setTextColor(Some(&NSColor::colorWithWhite_alpha(text, if dark { (alpha + 0.08).min(1.0) } else { alpha })));
    let shadow = NSShadow::new();
    shadow.setShadowColor(Some(&NSColor::colorWithWhite_alpha(halo, if dark { 0.45 } else { 0.55 })));
    shadow.setShadowBlurRadius(8.0);
    shadow.setShadowOffset(NSSize::new(0.0, -1.0));
    field.setShadow(Some(&shadow));
}

impl Wall {
    pub fn new(mtm: MainThreadMarker, gpu: &Gpu, screen: &NSScreen, display: String) -> Option<Wall> {
        let frame = screen.frame();
        let visible = screen.visibleFrame();
        let scale = screen.backingScaleFactor();
        let style = NSWindowStyleMask::Borderless;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), frame, style, NSBackingStoreType::Buffered, false)
        };
        unsafe { window.setReleasedWhenClosed(false) };
        // Just under the icons, on every Space, and out of the way of
        // Mission Control and the window cycle.
        window.setLevel((unsafe { CGWindowLevelForKey(DESKTOP_ICON_LEVEL_KEY) } - 1) as isize);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::Stationary | NSWindowCollectionBehavior::IgnoresCycle,
        );
        window.setIgnoresMouseEvents(true);
        window.setCanHide(false);
        window.setHasShadow(false);
        window.setBackgroundColor(Some(&NSColor::blackColor()));

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let content = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        let picture = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        let layer = CAMetalLayer::new();
        layer.setContentsScale(scale);
        picture.setLayer(Some(&layer));
        picture.setWantsLayer(true);
        content.setWantsLayer(true);
        content.addSubview(&picture);

        // The rounded cut of the system face: the same letters, without
        // the stiffness. This is a record playing in someone's room, not a
        // dialog box.
        let rounded = |size: f64, weight: f64| {
            let plain = NSFont::systemFontOfSize_weight(size, weight);
            let design = unsafe { NSFontDescriptorSystemDesignRounded };
            plain.fontDescriptor().fontDescriptorWithDesign(design).and_then(|d| NSFont::fontWithDescriptor_size(&d, size)).unwrap_or(plain)
        };
        let (medium, semibold, bold) = unsafe { (NSFontWeightMedium, NSFontWeightSemibold, NSFontWeightBold) };
        let source = label(mtm, &rounded(10.5, bold), false, &content);
        let title = label(mtm, &rounded(21.0, bold), false, &content);
        let artist = label(mtm, &rounded(14.0, medium), false, &content);
        let status = label(mtm, &rounded(13.0, medium), false, &content);
        let lines = [
            label(mtm, &rounded(15.0, medium), false, &content),
            label(mtm, &rounded(25.0, semibold), true, &content),
            label(mtm, &rounded(15.0, medium), false, &content),
        ];

        window.setContentView(Some(&content));
        window.setFrame_display(frame, true);
        window.orderFrontRegardless();

        let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(Retained::as_ptr(&layer) as *mut c_void);
        let surface = match unsafe { gpu.instance.create_surface_unsafe(target) } {
            Ok(surface) => surface,
            Err(e) => {
                crate::log::warn(&format!("no surface for display {display}: {e}"));
                return None;
            }
        };
        let pixels = (((frame.size.width * scale).round() as u32).max(1), ((frame.size.height * scale).round() as u32).max(1));
        let caps = surface.get_capabilities(&gpu.adapter);
        let format = caps.formats.iter().copied().find(|f| f.remove_srgb_suffix() != *f).or(caps.formats.first().copied())?;

        let wall = Wall {
            display,
            window,
            _layer: layer,
            surface,
            format,
            pixels,
            points: (frame.size.width, frame.size.height),
            inset: (visible.origin.x - frame.origin.x, visible.origin.y - frame.origin.y),
            stage: None,
            small: None,
            job: None,
            job_is_final: false,
            main: None,
            main_is_final: false,
            asked: std::time::Instant::now(),
            key: String::new(),
            bloom: None,
            pose: ArmPose::Parked,
            patch: None,
            poses: vec![],
            look: Look::default(),
            developed: None,
            before: None,
            mix: 1.0,
            mix_secs: 1.0,
            shown_once: false,
            dirty: false,
            source,
            title,
            artist,
            lines,
            status,
            name: String::new(),
            percent: -1,
            placement: TextPlacement { x: 0.055, y: 0.115, align: Align::Leading },
            spot: None,
            lyric_dark: false,
            caption_dark: false,
            text_stale: false,
            text_moved: false,
        };
        wall.configure(gpu);
        Some(wall)
    }

    fn configure(&self, gpu: &Gpu) {
        let Some(mut config) = self.surface.get_default_config(&gpu.adapter, self.pixels.0, self.pixels.1) else { return };
        config.format = self.format;
        config.present_mode = wgpu::PresentMode::Fifo;
        self.surface.configure(&gpu.device, &config);
    }

    pub fn close(&self) {
        self.window.orderOut(None);
    }

    /// Whether any of this wallpaper can be seen. The desktop spends most
    /// of its life completely covered, and there is no point drawing then.
    pub fn visible(&self) -> bool {
        self.window.occlusionState().contains(NSWindowOcclusionState::Visible)
    }

    /// The size the room is baked at for this display.
    pub fn bake_size(&self) -> (u32, u32) {
        let (w, h) = (self.pixels.0 as f32, self.pixels.1 as f32);
        let k = (LONG_EDGE / w.max(h)).min(1.0);
        let even = |v: f32| (((v * k) as u32) / 2 * 2).max(2);
        (even(w), even(h))
    }

    /// A different room, or the same room after something about it has
    /// changed. The old picture stays up until the new one is fit to be seen.
    ///
    /// `resume` is a bake of this very room that was already under way,
    /// so that going back to a scene picks up where it left off.
    pub fn set_stage(&mut self, gpu: &Gpu, stage: Stage, pose: ArmPose, placement: TextPlacement, name: &str, resume: Option<Job>) {
        self.name = name.to_string();
        self.asked = std::time::Instant::now();
        self.patch = None;
        self.poses.clear();
        self.small = None;
        self.key = cache::key(&stage);
        self.placement = placement;
        // A room baked before comes straight back off the disk.
        if let Some((layers, held)) = cache::load(gpu, &self.key, stage.w, stage.h) {
            self.bloom = Some(gpu.bloom(&layers, stage.built.look.exposure));
            self.dissolve(if self.shown_once { 0.45 } else { 1.0 });
            self.main = Some(Arc::new(layers));
            self.main_is_final = true;
            self.look = stage.built.look;
            self.pose = held;
            self.job = None;
            self.stage = Some(stage);
            self.show_progress();
            self.note("from cache");
            return;
        }
        self.pose = resume.as_ref().map_or(pose, Job::pose);
        self.job = Some(resume.unwrap_or_else(|| Job::full(gpu, &stage, pose, FINISHED)));
        self.job_is_final = true;
        self.main_is_final = false;
        self.stage = Some(stage);
        self.show_progress();
    }

    /// The room being baked and how to carry on baking it, given up so the
    /// work is not lost when the user moves on before it is done.
    pub fn take_unfinished(&mut self) -> Option<(Stage, Job, String)> {
        let job = self.job.take()?;
        Some((self.stage.clone()?, job, self.key.clone()))
    }

    /// Say that a room is on its way, and how far along. Without this a
    /// change of scene looks, for some seconds, like nothing happened.
    fn show_progress(&mut self) {
        let pending = match &self.job {
            Some(job) if !self.main_is_final => Some((job.progress() * job.quality.passes as f32 / PRESENTABLE as f32).min(1.0)),
            _ => None,
        };
        let percent = pending.map(|p| (p * 100.0) as i32).unwrap_or(-1);
        if percent == self.percent {
            return;
        }
        self.percent = percent;
        if percent < 0 {
            self.status.setHidden(true);
            return;
        }
        ink(&self.status, self.caption_dark, 0.8);
        self.status.setStringValue(&NSString::from_str(&format!("Developing {} · {percent}%", self.name)));
        self.status.sizeToFit();
        let size = self.status.frame().size;
        // Bottom right: the caption's mirror image.
        let x = self.points.0 - 40.0 - size.width;
        self.status.setFrame(NSRect::new(NSPoint::new(x, self.inset.1 + 40.0), size));
        self.status.setHidden(false);
    }

    /// `SPINDLE_STATS=1` prints how long each stage of a new room took.
    fn note(&self, what: &str) {
        if std::env::var_os("SPINDLE_STATS").is_some() {
            eprintln!("{what} after {:.1}s ({}x{})", self.asked.elapsed().as_secs_f32(), self.pixels.0, self.pixels.1);
        }
    }

    fn dissolve(&mut self, secs: f32) {
        if let Some(shown) = self.developed.take() {
            self.before = Some(shown);
        }
        self.mix = 0.0;
        self.mix_secs = secs;
        self.dirty = true;
        self.text_stale = true;
    }

    /// The art on the record has changed: dissolve to it rather than cut.
    pub fn art_changed(&mut self) {
        if self.main.is_some() {
            self.dissolve(0.9);
        }
    }

    /// Whether there is anything still to bake or animate.
    pub fn busy(&self) -> bool {
        self.job.is_some() || self.patch.is_some() || self.mix < 1.0 || self.dirty
    }

    pub fn baking(&self) -> bool {
        self.job.is_some() || self.patch.as_ref().is_some_and(|p| p.job.is_some())
    }

    /// Whether the finished picture is on screen.
    pub fn finished(&self) -> bool {
        self.main_is_final && self.job.is_none()
    }

    /// Whether someone is waiting on the bake in hand: a new room, or the
    /// arm on its way somewhere.
    pub fn hurried(&self) -> bool {
        self.job.is_some() || self.patch.as_ref().is_some_and(|p| p.job.is_some() && !p.spare)
    }

    /// Spend up to `budget` on whatever bake is outstanding. Returns true
    /// when this call finished the room.
    pub fn step(&mut self, gpu: &Gpu, budget: Duration, tile_secs: f32, wanted: ArmPose) -> bool {
        let finished = self.bake(gpu, budget, tile_secs, wanted);
        self.show_progress();
        finished
    }

    fn bake(&mut self, gpu: &Gpu, budget: Duration, tile_secs: f32, wanted: ArmPose) -> bool {
        if let Some(mut job) = self.job.take() {
            // A stage is a handful of shared pointers; its own copy leaves
            // `self` free to be changed below.
            let Some(stage) = self.stage.clone() else { return false };
            let stage = &stage;
            job.tile_secs = tile_secs;
            let look = stage.built.look;
            let exposure = look.exposure;
            if !job.step(gpu, stage, budget) {
                self.job = Some(job);
                return false;
            }
            // With nothing on screen at all, anything beats black: the very
            // first picture is shown as soon as there is one.
            let enough = if self.shown_once || self.main.is_some() { PRESENTABLE } else { 2 };
            let fresh = !self.main_is_final && (job.passes_done() >= enough || job.done());
            if fresh {
                self.note("on screen");
                self.dissolve(if self.shown_once { 0.7 } else { 1.2 });
                let (w, h) = job.size();
                self.main = Some(Arc::new(gpu.layers(w, h)));
                self.main_is_final = true;
                self.look = look;
                self.bloom = None;
            }
            let due = fresh || job.done() || job.passes_done() % REFRESH == 0;
            if let Some(main) = self.main.as_ref().filter(|_| self.main_is_final && due) {
                // Cleaned afresh each time, from all the light so far.
                job.resolve(gpu, stage, main);
                if self.bloom.is_none() || job.done() {
                    self.bloom = Some(gpu.bloom(main, exposure));
                }
                self.dirty = true;
                if job.done() {
                    self.note("finished");
                    cache::save(gpu, &self.key, main, self.pose);
                    return true;
                }
            }
            self.job = Some(job);
            return false;
        }

        let Some(stage) = self.stage.as_ref() else { return false };
        if !self.main_is_final {
            return false;
        }
        if let Some(patch) = self.patch.as_mut() {
            if let Some(job) = patch.job.as_mut() {
                job.tile_secs = tile_secs;
                job.step(gpu, stage, budget);
                if job.done() {
                    job.resolve(gpu, stage, &patch.layers);
                    patch.job = None;
                    self.dirty = true;
                }
            }
            return false;
        }
        let rect = stage.arm_rect();
        let known = |poses: &[(ArmPose, Arc<Layers>)], pose: ArmPose| poses.iter().find(|(p, _)| *p == pose).map(|(_, l)| l.clone());
        if wanted != self.pose {
            // Somewhere the arm has been before needs no bake at all.
            self.patch = Some(match known(&self.poses, wanted) {
                Some(layers) => Patch { job: None, layers, rect, pose: wanted, blend: 0.0, spare: false },
                None => {
                    let job = Job::region(gpu, stage, wanted, PATCH, rect);
                    Patch { layers: Arc::new(gpu.layers(rect[2], rect[3])), job: Some(job), rect, pose: wanted, blend: 0.0, spare: false }
                }
            });
        } else if self.pose != ArmPose::Parked && known(&self.poses, ArmPose::Parked).is_none() {
            // While a record plays, get the rest position ready, so that
            // stopping the music lifts the arm at once.
            let job = Job::region(gpu, stage, ArmPose::Parked, PATCH, rect);
            self.patch = Some(Patch { layers: Arc::new(gpu.layers(rect[2], rect[3])), job: Some(job), rect, pose: ArmPose::Parked, blend: 0.0, spare: true });
        }
        false
    }

    /// Move the dissolves along by `dt` seconds.
    pub fn advance(&mut self, gpu: &Gpu, dt: f32) {
        if self.mix < 1.0 && self.developed.is_some() {
            self.mix = (self.mix + dt / self.mix_secs).min(1.0);
            self.dirty = true;
            if self.mix >= 1.0 {
                self.before = None;
            }
        }
        let Some(patch) = self.patch.as_mut() else { return };
        if patch.job.is_some() {
            return;
        }
        if !self.poses.iter().any(|(p, _)| *p == patch.pose) {
            if self.poses.len() >= 8 {
                self.poses.remove(0);
            }
            self.poses.push((patch.pose, patch.layers.clone()));
        }
        if patch.spare {
            self.patch = None;
            return;
        }
        patch.blend = (patch.blend + dt / 0.9).min(1.0);
        self.dirty = true;
        if patch.blend >= 1.0 {
            // The arm has arrived. Make it part of the room, so the next
            // move starts from here.
            if let Some(main) = self.main.as_ref() {
                gpu.commit(&patch.layers, main, patch.rect[0], patch.rect[1]);
            }
            self.pose = patch.pose;
            self.patch = None;
        }
    }

    /// Develop the room and put it on screen. Cheap: this is the only work
    /// done per frame while a record turns.
    pub fn draw(&mut self, gpu: &Gpu, art: &Art, angle: f32, grain_seed: f32) {
        let Some(main) = self.main.clone() else { return };
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.configure(gpu);
                return;
            }
            _ => return,
        };
        let view = frame.texture.create_view(&Default::default());
        if self.developed.as_ref().is_none_or(|d| d.w != main.w || d.h != main.h) {
            self.developed = Some(gpu.tex(main.w, main.h, DEVELOPED, "developed"));
        }
        let developed = self.developed.as_ref().expect("just made");
        let arm = self.patch.as_ref().filter(|p| p.blend > 0.0).map(|p| (&*p.layers, p.rect[0], p.rect[1], smooth(p.blend)));
        // Both steps of a frame go to the GPU together.
        let mut enc = gpu.encoder();
        gpu.develop(
            &mut enc,
            &developed.view,
            DEVELOPED,
            &Frame {
                layers: &main,
                bloom: self.bloom.as_ref().unwrap_or(&gpu.black),
                label: &art.label,
                sleeve: &art.sleeve,
                last: &art.last,
                arm,
                angle,
                look: self.look,
                fade: 1.0,
                grain_seed,
            },
        );
        if self.text_stale {
            self.text_stale = false;
            // The picture has to exist before it can be looked at.
            gpu.submit(std::mem::replace(&mut enc, gpu.encoder()));
            let pixels = gpu.read(developed);
            let coverage = gpu.read_raw(&main.uv, 8);
            self.fit_text(&pixels, &coverage);
        }
        let developed = self.developed.as_ref().expect("just made");
        // The very first picture comes up out of black.
        let from = match self.before.as_ref() {
            Some(before) => before,
            None if !self.shown_once => &gpu.black,
            None => developed,
        };
        gpu.blit(&mut enc, &view, self.format, from, developed, smooth(self.mix));
        gpu.submit(enc);
        gpu.queue.present(frame);
        if self.mix >= 1.0 {
            self.shown_once = true;
        }
        self.dirty = false;
    }

    /// The developed picture as pixels, for the lock screen.
    pub fn snapshot(&self, gpu: &Gpu) -> Option<crate::render::gpu::Image> {
        self.developed.as_ref().map(|t| gpu.read(t))
    }

    // MARK: Captions

    fn lyric_width(&self) -> f64 {
        (self.points.0 * 0.34).clamp(300.0, 640.0)
    }

    /// Look at the picture and decide where words can be read.
    fn fit_text(&mut self, pixels: &crate::render::gpu::Image, coverage: &[u8]) {
        let (w, h) = self.points;
        let gutter = ((self.inset.0 + 40.0) / w) as f32;
        let caption = [gutter, (1.0 - (self.inset.1 + 40.0 + 72.0) / h) as f32, 0.2, (72.0 / h) as f32];
        let block = ((self.lyric_width() / w) as f32, (128.0 / h) as f32);
        let fit = textfit::fit(pixels, coverage, block, gutter, self.placement, caption);
        let before = (self.spot, self.lyric_dark, self.caption_dark);
        self.spot = Some(fit.place);
        self.lyric_dark = fit.dark;
        self.caption_dark = fit.caption_dark;
        self.text_moved = before != (self.spot, self.lyric_dark, self.caption_dark);
    }

    /// Whether the last picture moved or recoloured the text. Asking clears it.
    pub fn take_text_moved(&mut self) -> bool {
        std::mem::take(&mut self.text_moved)
    }

    /// The small caption in the corner. Deliberately plain: it should read
    /// as part of the desktop, not as a window someone forgot to close.
    pub fn set_caption(&self, text: Option<(&str, &str, &str)>) {
        let fields = [(&self.artist, 0.66), (&self.title, 0.94), (&self.source, 0.50)];
        let Some((source, title, artist)) = text else {
            fields.iter().for_each(|(f, _)| f.setHidden(true));
            return;
        };
        // Kept clear of the Dock, wherever the Dock is.
        let gutter = 40.0;
        let x = self.inset.0 + gutter;
        let mut y = self.inset.1 + gutter;
        let width = (self.points.0 * 0.5).min(640.0);
        for ((field, alpha), value) in fields.iter().zip([artist, title, source]) {
            ink(field, self.caption_dark, *alpha);
            field.setStringValue(&NSString::from_str(value));
            field.sizeToFit();
            let size = field.frame().size;
            field.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(size.width.min(width), size.height)));
            field.setHidden(value.is_empty());
            if !value.is_empty() {
                y += size.height + 3.0;
            }
        }
    }

    /// Three lines of the lyric: the one being sung, and its neighbours.
    /// A long line wraps rather than run off across the room.
    pub fn set_lyrics(&self, text: Option<(Option<&str>, &str, Option<&str>)>) {
        let Some((before, now, after)) = text else {
            self.lines.iter().for_each(|f| f.setHidden(true));
            return;
        };
        let place = self.spot.unwrap_or(self.placement);
        let width = self.lyric_width();
        let anchor = self.points.0 * place.x as f64;
        let (x, align) = match place.align {
            Align::Leading => (anchor, NSTextAlignment::Left),
            Align::Center => (anchor - width * 0.5, NSTextAlignment::Center),
            Align::Trailing => (anchor - width, NSTextAlignment::Right),
        };
        let mut top = self.points.1 * (1.0 - place.y as f64);
        let rows = [(before.unwrap_or(""), 0.50), (now, 0.96), (after.unwrap_or(""), 0.50)];
        for (field, (value, alpha)) in self.lines.iter().zip(rows) {
            ink(field, self.lyric_dark, alpha);
            field.setStringValue(&NSString::from_str(if value.is_empty() { " " } else { value }));
            field.setAlignment(align);
            let height = field.sizeThatFits(NSSize::new(width, 400.0)).height;
            top -= height;
            field.setFrame(NSRect::new(NSPoint::new(x, top), NSSize::new(width, height)));
            field.setHidden(false);
            top -= 7.0;
        }
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

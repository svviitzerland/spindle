//! One display's wallpaper: a window under the desktop icons, the room that
//! hangs in it, and the captions printed over the picture.
//!
//! Most of a room never changes from one frame to the next, so there are two
//! panes. The whole picture is drawn only when something has happened to it:
//! the arm has moved, or one picture is giving way to another. While all
//! that moves is the record, all that is drawn is a small pane laid exactly
//! over it.

use std::ffi::c_void;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSFont, NSFontDescriptorSystemDesignRounded, NSFontWeightBold, NSFontWeightMedium, NSFontWeightSemibold, NSLineBreakMode,
    NSScreen, NSShadow, NSTextAlignment, NSTextField, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowOcclusionState, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CAMetalLayer, CATransaction};

use super::darkroom::{Print, What};
use crate::render::arm::{self, Live};
use crate::render::bake::Room;
use crate::render::gpu::{Frame, Gpu, Tex};
use crate::scene::deck::ArmPose;
use crate::scene::{Align, TextPlacement};
use crate::support::textfit::{self, Ask, Fit, Survey};

/// A retina panel has more pixels than a soft-focus room has detail. Past
/// this the bake is scaled up to fit, which costs nothing anyone can see
/// and saves a good deal of light. Covers and the arm's edges are drawn at
/// the size of the screen whatever this is.
const LONG_EDGE: f32 = 2560.0;
/// How far the stylus may be from where it was last drawn, in pixels of the
/// screen, before the arm is drawn again. In the groove it takes about a
/// third of a second to go this far.
const NUDGE: f32 = 0.5;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowLevelForKey(key: i32) -> i32;
}
const DESKTOP_ICON_LEVEL_KEY: i32 = 18;

/// The turntable at one moment, which every display shows alike.
pub struct Deck {
    pub label: Arc<Tex>,
    pub sleeve: Arc<Tex>,
    /// The cover of the record before this one, in the stack beside the deck.
    pub last: Arc<Tex>,
    /// How far round the record is.
    pub angle: f32,
    /// How far it turns while the shutter is open: nothing, if it is still.
    pub shutter: f32,
    pub pose: ArmPose,
    /// Whether the arm is on its way somewhere.
    pub swinging: bool,
}

/// Something to draw on: the whole screen, or a part of it.
struct Pane {
    layer: Retained<CAMetalLayer>,
    surface: wgpu::Surface<'static>,
    /// Where it is on the screen, in pixels from the top left.
    at: [u32; 4],
    /// Frames that may be waiting to be shown. Each costs a picture's worth
    /// of memory, and saves a stutter when the GPU is busy.
    spare: u32,
}

impl Pane {
    fn new(gpu: &Gpu, scale: f64, spare: u32) -> Result<Pane, String> {
        let layer = CAMetalLayer::new();
        layer.setContentsScale(scale);
        let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(Retained::as_ptr(&layer) as *mut c_void);
        // SAFETY: the layer is kept for as long as the surface is.
        let surface = unsafe { gpu.instance.create_surface_unsafe(target) }.map_err(|e| e.to_string())?;
        Ok(Pane { layer, surface, at: [0, 0, 1, 1], spare })
    }

    fn configure(&self, gpu: &Gpu, format: wgpu::TextureFormat) {
        let [_, _, w, h] = self.at;
        let Some(mut config) = self.surface.get_default_config(&gpu.adapter, w, h) else { return };
        config.format = format;
        config.present_mode = wgpu::PresentMode::Fifo;
        config.desired_maximum_frame_latency = self.spare;
        self.surface.configure(&gpu.device, &config);
    }

    /// The next frame to draw on, unless this is not a good time.
    fn next(&self, gpu: &Gpu, format: wgpu::TextureFormat) -> Option<wgpu::SurfaceTexture> {
        match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.configure(gpu, format);
                None
            }
            _ => None,
        }
    }
}

/// The room on the wall.
struct Hung {
    key: String,
    room: Room,
    live: Live,
    /// Where the arm was last drawn.
    placed: Option<ArmPose>,
}

pub struct Wall {
    pub display: String,
    window: Retained<NSWindow>,
    whole: Pane,
    /// The part with the record in it, in front of the whole when it is up.
    disc: Pane,
    disc_up: bool,
    format: wgpu::TextureFormat,
    pixels: (u32, u32),
    points: (f64, f64),
    /// What the Dock and menu bar leave free: left, bottom.
    inset: (f64, f64),

    hung: Option<Hung>,
    /// How far the first room has come up out of the desktop picture.
    risen: f32,
    /// The picture giving way to this one, and how far along that is.
    before: Option<Tex>,
    mix: f32,
    mix_secs: f32,
    /// The whole picture has changed since it was last drawn.
    dirty: bool,

    /// The room that has been asked for: its key and its name.
    awaited: (String, &'static str),
    /// How long the change to it should take.
    change_secs: f32,
    /// Whether that is up, and there is no more of it to come.
    finished: bool,

    source: Retained<NSTextField>,
    title: Retained<NSTextField>,
    artist: Retained<NSTextField>,
    lines: [Retained<NSTextField>; 3],
    status: Retained<NSTextField>,
    percent: Option<i32>,
    placement: TextPlacement,
    /// Where the words go and in what colour, found by looking at the
    /// picture: the clearest stretch of wall near where the scene asks for.
    fit: Fit,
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

/// What sets one display apart from another, and from itself after its
/// resolution or the Dock on it has changed.
pub fn describe(screen: &NSScreen) -> String {
    let (frame, visible) = (screen.frame(), screen.visibleFrame());
    let numbers = |r: NSRect| [r.origin.x, r.origin.y, r.size.width, r.size.height];
    format!("{} {:?} {:?} {}", super::lockscreen::display_id(screen), numbers(frame), numbers(visible), screen.backingScaleFactor())
}

impl Wall {
    pub fn new(mtm: MainThreadMarker, gpu: &Gpu, screen: &NSScreen) -> Option<Wall> {
        let display = super::lockscreen::display_id(screen);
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
        // Clear until there is a room to show, so that it is the desktop
        // picture the first one comes up out of.
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));

        let pixels = (((frame.size.width * scale).round() as u32).max(1), ((frame.size.height * scale).round() as u32).max(1));
        let panes = Pane::new(gpu, scale, 1).and_then(|whole| Ok((whole, Pane::new(gpu, scale, 2)?)));
        let (mut whole, disc) = panes.map_err(|e| crate::log::warn(&format!("no surface for display {display}: {e}"))).ok()?;
        let caps = whole.surface.get_capabilities(&gpu.adapter);
        let format = caps.formats.iter().copied().find(|f| f.remove_srgb_suffix() != *f).or(caps.formats.first().copied())?;
        whole.at = [0, 0, pixels.0, pixels.1];
        whole.configure(gpu, format);
        whole.layer.setOpacity(0.0);
        disc.layer.setHidden(true);
        whole.layer.addSublayer(&disc.layer);

        let bounds = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
        let content = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        let picture = NSView::initWithFrame(NSView::alloc(mtm), bounds);
        picture.setLayer(Some(&whole.layer));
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

        let placement = TextPlacement { x: 0.055, y: 0.115, align: Align::Leading };
        Some(Wall {
            display,
            window,
            whole,
            disc,
            disc_up: false,
            format,
            pixels,
            points: (frame.size.width, frame.size.height),
            inset: (visible.origin.x - frame.origin.x, visible.origin.y - frame.origin.y),
            hung: None,
            risen: 0.0,
            before: None,
            mix: 1.0,
            mix_secs: 1.0,
            dirty: false,
            awaited: (String::new(), ""),
            change_secs: 0.7,
            finished: false,
            source,
            title,
            artist,
            lines,
            status,
            percent: None,
            placement,
            fit: Fit { place: placement, dark: false, caption_dark: false },
            text_moved: false,
        })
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

    /// Look out for a different room. The old picture stays up until the new
    /// one is fit to be seen, and then takes `secs` to give way.
    pub fn expect(&mut self, key: &str, name: &'static str, placement: TextPlacement, secs: f32) {
        self.awaited = (key.to_string(), name);
        self.placement = placement;
        self.change_secs = secs;
        self.finished = false;
        self.show_progress(None);
    }

    /// Whether the room asked for is up, and as good as it is going to be.
    pub fn finished(&self) -> bool {
        self.finished && !self.busy()
    }

    /// Take what the darkroom has made, if it is for this wall.
    pub fn receive(&mut self, gpu: &Gpu, deck: &Deck, print: &Print) {
        if print.key != self.awaited.0 {
            return;
        }
        let up = self.hung.as_ref().is_some_and(|h| h.key == print.key);
        match &print.what {
            What::Soon(share) if !up => self.show_progress(Some(*share)),
            What::Room(room, survey) => {
                if let Some(hung) = self.hung.as_mut().filter(|_| up) {
                    // The same picture, only better.
                    (hung.room, hung.placed) = (room.clone(), None);
                } else {
                    self.text_moved = true;
                    self.dissolve(gpu, deck, self.change_secs);
                    self.hung = Some(Hung { key: print.key.clone(), live: room.rig.live(gpu), room: room.clone(), placed: None });
                    self.frame_disc(gpu);
                }
                self.show_progress(None);
                self.fit_text(survey);
            }
            What::Clearer if up => self.dirty = true,
            What::Arm(keys) if up => {
                // The arm may be about to look a little different where it
                // is. In mid swing nobody could tell.
                let alike = self.hung.as_ref().is_some_and(|h| arm::alike(&h.room.keys, keys, deck.pose));
                if !alike && !deck.swinging {
                    self.dissolve(gpu, deck, 0.6);
                }
                if let Some(hung) = self.hung.as_mut() {
                    hung.room.keys = keys.clone();
                    if !alike {
                        hung.placed = None;
                    }
                }
            }
            _ => {}
        }
        self.finished = print.done;
    }

    /// Say that a room is on its way, and how far along. Without this a
    /// change of scene looks, for some seconds, like nothing happened.
    fn show_progress(&mut self, share: Option<f32>) {
        let percent = share.map(|s| (s * 100.0) as i32);
        if percent == self.percent {
            return;
        }
        self.percent = percent;
        let Some(percent) = percent else {
            self.status.setHidden(true);
            return;
        };
        ink(&self.status, self.fit.caption_dark, 0.8);
        self.status.setStringValue(&NSString::from_str(&format!("Developing {} · {percent}%", self.awaited.1)));
        self.status.sizeToFit();
        let size = self.status.frame().size;
        // Bottom right: the caption's mirror image.
        let x = self.points.0 - 40.0 - size.width;
        self.status.setFrame(NSRect::new(NSPoint::new(x, self.inset.1 + 40.0), size));
        self.status.setHidden(false);
    }

    // MARK: Drawing

    /// Keep the picture as it is at this moment, and let what is drawn from
    /// now on take its place over so many seconds.
    pub fn dissolve(&mut self, gpu: &Gpu, deck: &Deck, secs: f32) {
        if let Some(still) = self.still(gpu, deck, self.format) {
            (self.before, self.mix, self.mix_secs) = (Some(still), 0.0, secs);
            self.dirty = true;
        }
    }

    /// Be done with any change that is under way. For when nobody is looking.
    pub fn settle(&mut self) {
        if self.mix < 1.0 {
            (self.before, self.mix, self.dirty) = (None, 1.0, true);
        }
    }

    /// The picture as it ought to be by now, for the lock screen.
    pub fn portrait(&mut self, gpu: &Gpu, deck: &Deck) -> Option<Tex> {
        let mut enc = gpu.encoder();
        self.place(gpu, &mut enc, deck);
        gpu.submit(enc);
        self.still(gpu, deck, wgpu::TextureFormat::Rgba8UnormSrgb)
    }

    /// The whole picture as it is at this moment, as a picture of its own.
    fn still(&self, gpu: &Gpu, deck: &Deck, format: wgpu::TextureFormat) -> Option<Tex> {
        let hung = self.hung.as_ref()?;
        let out = gpu.tex(self.pixels.0, self.pixels.1, format, "still");
        let mut enc = gpu.encoder();
        self.develop(gpu, &mut enc, &out.view, format, hung, deck, [0, 0]);
        gpu.submit(enc);
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn develop(&self, gpu: &Gpu, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, format: wgpu::TextureFormat, hung: &Hung, deck: &Deck, from: [u32; 2]) {
        let frame = Frame {
            layers: &hung.room.layers,
            bloom: &hung.room.bloom,
            art: [&deck.label, &deck.sleeve, &deck.last],
            arm: Some(&hung.live),
            angle: deck.angle,
            shutter: deck.shutter,
            look: hung.room.look,
            size: [self.pixels.0, self.pixels.1],
            from,
            before: self.before.as_ref().map(|tex| (tex, smooth(self.mix))),
        };
        gpu.develop(enc, view, format, &frame);
    }

    /// Lay the small pane over wherever this room has its record.
    fn frame_disc(&mut self, gpu: &Gpu) {
        let Some(hung) = self.hung.as_ref() else { return };
        let (bake, screen) = ([hung.room.layers.w, hung.room.layers.h], [self.pixels.0, self.pixels.1]);
        let [x, y, w, h] = hung.room.rig.disc();
        let near = |v: u32, i: usize| v * screen[i] / bake[i];
        let far = |v: u32, i: usize| (v * screen[i]).div_ceil(bake[i]).min(screen[i]);
        let (x0, y0) = (near(x, 0), near(y, 1));
        self.disc.at = [x0, y0, far(x + w, 0) - x0, far(y + h, 1) - y0];
        let scale = self.disc.layer.contentsScale();
        let [x, y, w, h] = self.disc.at.map(|v| v as f64 / scale);
        // Layers count up from the bottom.
        let rect = NSRect::new(NSPoint::new(x, self.points.1 - y - h), NSSize::new(w, h));
        CATransaction::begin();
        CATransaction::setDisableActions(true);
        self.disc.layer.setHidden(true);
        self.disc.layer.setFrame(rect);
        CATransaction::commit();
        self.disc_up = false;
        self.disc.configure(gpu, self.format);
    }

    /// Whether there is more to draw even if nothing on the deck moves.
    pub fn busy(&self) -> bool {
        self.hung.is_some() && (self.dirty || self.mix < 1.0 || self.risen < 1.0)
    }

    /// Put the arm where it is by now. It stays where it was drawn last
    /// until that is visibly wrong, but where it has been traced it is drawn
    /// exactly.
    fn place(&mut self, gpu: &Gpu, enc: &mut wgpu::CommandEncoder, deck: &Deck) {
        let Some(hung) = self.hung.as_mut() else { return };
        let (room, pose) = (&hung.room, deck.pose);
        let scale = self.pixels.0 as f32 / room.layers.w as f32;
        let traced = || room.keys.iter().any(|k| k.pose == pose);
        let wrong = |at: ArmPose| at != pose && (room.rig.apart(at, pose) * scale > NUDGE || traced());
        if hung.placed.is_none_or(wrong) {
            gpu.place(enc, &hung.live, &arm::nearest(&room.keys, pose), pose);
            hung.placed = Some(pose);
            self.dirty = true;
        }
    }

    /// Bring the screen up to date, `dt` seconds after the last time.
    pub fn draw(&mut self, gpu: &Gpu, deck: &Deck, dt: f32) {
        if self.hung.is_none() {
            return;
        }
        let mut enc = gpu.encoder();
        self.place(gpu, &mut enc, deck);
        if self.mix < 1.0 {
            self.mix = (self.mix + dt / self.mix_secs).min(1.0);
            self.dirty = true;
            if self.mix >= 1.0 {
                self.before = None;
            }
        }
        if self.risen < 1.0 {
            self.risen = (self.risen + dt / 1.2).min(1.0);
            self.dirty = true;
        }
        if self.dirty {
            self.dirty = !self.show(gpu, enc, deck, true);
        } else if deck.shutter > 0.0 {
            self.show(gpu, enc, deck, false);
        }
    }

    /// Draw one of the panes and put it on screen. Returns whether it is.
    fn show(&mut self, gpu: &Gpu, mut enc: wgpu::CommandEncoder, deck: &Deck, whole: bool) -> bool {
        let Some(hung) = self.hung.as_ref() else { return false };
        let pane = if whole { &self.whole } else { &self.disc };
        // When one pane takes over from the other, the new picture and the
        // change of places have to reach the screen in the same instant.
        let change = self.disc_up == whole;
        let rising = whole && self.whole.layer.opacity() < 1.0;
        let together = change || rising;
        if together {
            CATransaction::begin();
            CATransaction::setDisableActions(true);
            pane.layer.setPresentsWithTransaction(true);
        }
        let frame = pane.next(gpu, self.format);
        let shown = frame.is_some();
        if let Some(frame) = frame {
            let view = frame.texture.create_view(&Default::default());
            self.develop(gpu, &mut enc, &view, self.format, hung, deck, [pane.at[0], pane.at[1]]);
            gpu.submit(enc);
            gpu.queue.present(frame);
            if change {
                self.disc.layer.setHidden(whole);
            }
            if rising {
                self.whole.layer.setOpacity(smooth(self.risen));
                if self.risen >= 1.0 {
                    // Nothing behind it can be seen from here on.
                    self.window.setBackgroundColor(Some(&NSColor::blackColor()));
                    self.window.setOpaque(true);
                }
            }
        } else {
            // The arm may have been drawn even so.
            gpu.submit(enc);
        }
        if together {
            CATransaction::commit();
            pane.layer.setPresentsWithTransaction(false);
        }
        if shown {
            self.disc_up = !whole;
        }
        shown
    }

    // MARK: Captions

    /// Decide where on the picture words can be read.
    fn fit_text(&mut self, survey: &Survey) {
        let small = |(a, b): (f64, f64)| (a as f32, b as f32);
        let fit = textfit::fit(survey, &Ask::new(small(self.points), small(self.inset), self.placement));
        self.text_moved |= fit != self.fit;
        self.fit = fit;
    }

    /// Whether the last picture moved or recoloured the text. Asking clears it.
    pub fn take_text_moved(&mut self) -> bool {
        std::mem::take(&mut self.text_moved)
    }

    /// The small caption in the corner. Deliberately plain: it should read
    /// as part of the desktop, not as a window someone forgot to close.
    pub fn set_caption(&self, text: Option<(&str, &str, &str)>) {
        let fields = [(&self.artist, 0.66), (&self.title, 0.94), (&self.source, 0.50)];
        let Some((source, title, artist)) = text.filter(|_| self.hung.is_some()) else {
            fields.iter().for_each(|(f, _)| f.setHidden(true));
            return;
        };
        // Kept clear of the Dock, wherever the Dock is.
        let gutter = 40.0;
        let x = self.inset.0 + gutter;
        let mut y = self.inset.1 + gutter;
        let width = (self.points.0 * 0.5).min(640.0);
        for ((field, alpha), value) in fields.iter().zip([artist, title, source]) {
            ink(field, self.fit.caption_dark, *alpha);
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
        let Some((before, now, after)) = text.filter(|_| self.hung.is_some()) else {
            self.lines.iter().for_each(|f| f.setHidden(true));
            return;
        };
        let place = self.fit.place;
        let width = textfit::lyric_width(self.points.0 as f32) as f64;
        let anchor = self.points.0 * place.x as f64;
        let (x, align) = match place.align {
            Align::Leading => (anchor, NSTextAlignment::Left),
            Align::Center => (anchor - width * 0.5, NSTextAlignment::Center),
            Align::Trailing => (anchor - width, NSTextAlignment::Right),
        };
        let mut top = self.points.1 * (1.0 - place.y as f64);
        let rows = [(before.unwrap_or(""), 0.50), (now, 0.96), (after.unwrap_or(""), 0.50)];
        for (field, (value, alpha)) in self.lines.iter().zip(rows) {
            ink(field, self.fit.dark, alpha);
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

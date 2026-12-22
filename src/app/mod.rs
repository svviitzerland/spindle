//! The menu-bar app: one wallpaper window per display, and the wiring
//! between what is playing and what the deck is doing.

pub mod lockscreen;
pub mod nowplaying;
pub mod prefs;
mod thumbs;
pub mod ui;
mod wall;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationDidChangeScreenParametersNotification,
    NSScreen, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObject, NSObjectProtocol, NSProcessInfo, NSProcessInfoThermalState, NSRunLoop, NSRunLoopCommonModes,
    NSString, NSTimer,
};

use crate::render::bake::{Job, Stage};
use crate::render::cache;
use crate::render::gpu::{Gpu, Image, Tex};
use crate::scene::deck::ArmPose;
use crate::scene::{self, cover, presets, pressing, time};
use nowplaying::{Event, Lyrics, Monitor, NowPlaying, Source};
use ui::{Action, Ui};
use wall::{Art, Wall};

/// 33⅓ revolutions a minute, in radians a second.
const RPM_33: f32 = 33.333 / 60.0 * std::f32::consts::TAU;
/// A platter is heavy. It takes most of a second to come up to speed and
/// rather longer to coast down, and a record that snaps on and off reads
/// as a video being paused.
const SPIN_UP: f32 = 0.62;
const COAST: f32 = 1.45;
/// How many places the arm stops at on its way across a side. Each is a
/// small bake of its own, so a side is a handful of them and not hundreds.
const ARM_STEPS: f32 = 6.0;
/// How long a half-baked room is kept when nothing is working on it.
const LEFTOVER: Duration = Duration::from_secs(120);

struct App {
    mtm: MainThreadMarker,
    gpu: Gpu,
    ui: Rc<Ui>,
    monitor: Monitor,
    walls: Vec<Wall>,
    /// What the room on screen was built from, to tell when it must be rebuilt.
    room: String,
    placement: scene::TextPlacement,

    art: Art,
    /// The cover of the track before this one, for the stack beside the deck.
    cover: Arc<Tex>,
    /// The sleeve on the deck, small, for the settings window.
    cover_small: Arc<Image>,
    playing: Option<NowPlaying>,
    track: String,
    lyrics: Option<Lyrics>,
    denied: Option<Source>,
    alert: Option<Source>,

    angle: f32,
    speed: f32,
    frame: u32,
    last_tick: Instant,
    last_second: Instant,
    timer: Option<Retained<NSTimer>>,
    interval: f64,
    hidden: bool,

    /// Whether there is power to spare for work nobody is waiting on.
    spare: bool,
    /// A room being baked for later, and the ones still to do.
    ahead: Option<(Stage, Job, String)>,
    /// When that bake was last worked on. Half a bake is a couple of
    /// hundred megabytes of GPU memory, too much to hold for long against
    /// the chance of going back to it.
    ahead_touched: Instant,
    ahead_queue: Vec<&'static str>,

    lock_wanted: bool,
    lock_after: Instant,
    lock_files: HashMap<String, PathBuf>,
    lock_tx: Sender<(String, PathBuf)>,
    lock_rx: Receiver<(String, PathBuf)>,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static DELEGATE: RefCell<Option<Retained<Delegate>>> = const { RefCell::new(None) };
    /// Things the user asked for while the app was busy with something else.
    static PENDING: RefCell<Vec<Action>> = const { RefCell::new(Vec::new()) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SpindleAppDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSApplicationDelegate for Delegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _note: &NSNotification) {
            launch(MainThreadMarker::from(self));
        }

        /// Quitting, logging out and shutting down all come through here.
        /// The lock screen option borrowed the desktop picture; give it
        /// back, so what is left behind is the wallpaper that was there
        /// before and not a still of a room nobody is drawing any more. It
        /// is taken again the next time the app starts.
        #[unsafe(method(applicationWillTerminate:))]
        fn will_terminate(&self, _note: &NSNotification) {
            if prefs::lock_screen() {
                lockscreen::restore(MainThreadMarker::from(self));
            }
        }

        /// There is no window and no Dock icon, so opening the app a second
        /// time is the only way most people will look for its settings.
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            act(Action::OpenSettings);
            false
        }
    }

    impl Delegate {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            with_app(App::tick);
            // A modal alert runs its own event loop, so it is shown only
            // once nothing of the app's is borrowed.
            let alert = with_app(|app| app.alert.take().map(|source| (source, app.ui.clone()))).flatten();
            if let Some((source, ui)) = alert {
                ui.permission_alert(source);
            }
        }

        #[unsafe(method(screensChanged:))]
        fn screens_changed(&self, _note: &NSNotification) {
            with_app(App::rebuild_walls);
        }

        #[unsafe(method(woke:))]
        fn woke(&self, _note: &NSNotification) {
            with_app(|app| {
                app.monitor.refresh();
                app.last_tick = Instant::now();
            });
        }
    }
);

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    /// "AC Power", "Battery Power" or "UPS Power", as a CFString the
    /// caller does not own.
    fn IOPSGetProvidingPowerSourceType(snapshot: *const std::ffi::c_void) -> *const NSString;
}

/// Rooms that are not on screen are baked ahead of time so that changing
/// scene is a dissolve and not a wait. That is minutes of a busy GPU for
/// something nobody asked for yet, so it is done only when it costs
/// nothing anyone would miss: on mains power, with Low Power Mode off and
/// the machine not already running hot.
fn power_to_spare() -> bool {
    let info = NSProcessInfo::processInfo();
    if info.isLowPowerModeEnabled() || info.thermalState().0 >= NSProcessInfoThermalState::Serious.0 {
        return false;
    }
    // SAFETY: passing null asks for the current state, and the string is
    // only read while this function runs.
    let source = unsafe { IOPSGetProvidingPowerSourceType(std::ptr::null()).as_ref() };
    source.is_none_or(|s| s.to_string() != "Battery Power")
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.as_mut().map(f)
    })
}

/// What the menu and the settings window call. If the app is in the middle
/// of something, the request waits for the next tick.
fn act(action: Action) {
    PENDING.with(|p| p.borrow_mut().push(action));
    with_app(App::drain_actions);
}

pub fn run() {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("spindle: must be started on the main thread");
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let delegate: Retained<Delegate> = unsafe { msg_send![super(Delegate::alloc(mtm).set_ivars(())), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    DELEGATE.with(|d| *d.borrow_mut() = Some(delegate));
    app.run();
}

fn launch(mtm: MainThreadMarker) {
    let gpu = match Gpu::new() {
        Ok(gpu) => gpu,
        Err(e) => {
            crate::log::warn(&format!("no GPU: {e}"));
            NSApplication::sharedApplication(mtm).terminate(None);
            return;
        }
    };
    pressing::install_guide();
    let idle_image = cover::cover("spindle", 1024);
    let idle = Arc::new(gpu.art(&idle_image));
    let cover_small = Arc::new(nowplaying::square(idle_image, 168));
    let cover_tex = idle.clone();
    let last = Arc::new(gpu.art(&cover::cover("low hours", 512)));
    let (lock_tx, lock_rx) = channel();
    let monitor = Monitor::start();
    monitor.set_lookup(prefs::lyrics_lookup());
    let now = Instant::now();
    let mut app = App {
        mtm,
        ui: Rc::new(Ui::new(mtm, act)),
        monitor,
        walls: vec![],
        room: String::new(),
        placement: presets::get("daylight").lyrics,
        art: Art { label: idle.clone(), sleeve: idle, last },
        cover: cover_tex,
        cover_small,
        playing: None,
        track: String::new(),
        lyrics: None,
        denied: None,
        alert: None,
        angle: 0.6,
        speed: 0.0,
        frame: 0,
        last_tick: now,
        last_second: now,
        timer: None,
        interval: 0.0,
        hidden: false,
        spare: power_to_spare(),
        ahead: None,
        ahead_touched: now,
        ahead_queue: vec![],
        lock_wanted: prefs::lock_screen(),
        lock_after: now,
        lock_files: HashMap::new(),
        lock_tx,
        lock_rx,
        gpu,
    };
    app.rebuild_walls();
    app.refresh_ui();
    app.set_interval(1.0 / 60.0);
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    DELEGATE.with(|d| {
        let d = d.borrow();
        let Some(delegate) = d.as_ref() else { return };
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                delegate,
                sel!(screensChanged:),
                Some(NSApplicationDidChangeScreenParametersNotification),
                None,
            );
            NSWorkspace::sharedWorkspace().notificationCenter().addObserver_selector_name_object(
                delegate,
                sel!(woke:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
        }
    });
}

impl App {
    // MARK: The room

    /// One window per display, each with the room baked to its own shape.
    fn rebuild_walls(&mut self) {
        self.walls.iter().for_each(Wall::close);
        self.walls.clear();
        for screen in NSScreen::screens(self.mtm).iter() {
            let id = lockscreen::display_id(&screen);
            if let Some(wall) = Wall::new(self.mtm, &self.gpu, &screen, id) {
                self.walls.push(wall);
            }
        }
        self.room.clear();
        self.apply_scene();
        self.update_captions();
    }

    /// Build whichever room should be on screen now, unless it already is.
    fn apply_scene(&mut self) {
        let press = pressing::find(&prefs::pressing_id());
        let (preset, slot) = if prefs::follows_clock() {
            // The hour is rounded to the half, so the room is rebuilt at
            // most twice an hour as the sun moves.
            let hour = (time::hour_now() * 2.0).round() / 2.0;
            (time::scene(hour), format!("@{hour}"))
        } else {
            (presets::get(&prefs::scene_id()), String::new())
        };
        let room = format!("{}{slot}/{}", preset.id, press.id);
        if room == self.room || self.walls.is_empty() {
            return;
        }
        self.room = room;
        self.placement = preset.lyrics;
        let built = scene::build(&preset, &press);
        let pose = self.wanted_pose();
        let (w, h) = self.walls[0].bake_size();
        let stage = Stage::new(&self.gpu, built, w, h);
        // Whatever was half baked is not thrown away: it carries on in the
        // background, and a room that was being made there is picked up
        // from where it had got to.
        let leftover = self.walls[0].take_unfinished();
        for (i, wall) in self.walls.iter_mut().enumerate() {
            let (w, h) = wall.bake_size();
            let sized = stage.resized(w, h);
            let key = cache::key(&sized);
            let resume = match self.ahead.take() {
                Some((_, job, k)) if i == 0 && k == key => Some(job),
                other => {
                    self.ahead = other;
                    None
                }
            };
            wall.set_stage(&self.gpu, sized, pose, preset.lyrics, preset.name, resume);
        }
        if leftover.is_some() {
            self.ahead = leftover;
            self.ahead_touched = Instant::now();
        }
        self.ahead_queue = presets::all().iter().map(|p| p.id).filter(|id| *id != preset.id).collect();
        self.lock_dirty(4.0);
        // A pressing can carry its own label; otherwise the label is the cover.
        self.art.label = match press.label.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| nowplaying::decode_image(&b)) {
            Some(img) => Arc::new(self.gpu.art(&nowplaying::square(img, 1024))),
            None => self.cover.clone(),
        };
    }

    fn active_scene(&self) -> String {
        self.room.split(['@', '/']).next().unwrap_or("daylight").to_string()
    }

    /// Where the arm should be: on the record while it plays, and back on
    /// its rest the moment the music stops.
    fn wanted_pose(&self) -> ArmPose {
        match &self.playing {
            Some(np) if np.is_playing || prefs::spin_when_paused() => {
                let step = ((np.progress() as f32).clamp(0.0, 0.999) * ARM_STEPS).floor();
                ArmPose::Playing((step + 0.5) / ARM_STEPS)
            }
            _ => ArmPose::Parked,
        }
    }

    /// Bake the rooms that are not on screen, one at a time, while nothing
    /// else wants the GPU. Changing scene should be a dissolve, not a wait,
    /// and the only way to have a room ready is to have made it already.
    fn bake_ahead(&mut self, budget: Duration, tile: f32) {
        if let Some((stage, job, key)) = self.ahead.as_mut() {
            self.ahead_touched = Instant::now();
            job.tile_secs = tile;
            job.step(&self.gpu, stage, budget);
            if job.done() {
                cache::save(&self.gpu, key, &job.resolved(&self.gpu, stage), job.pose());
                self.ahead = None;
            }
            return;
        }
        let Some(wall) = self.walls.first() else { return };
        let (w, h) = wall.bake_size();
        let press = pressing::find(&prefs::pressing_id());
        while let Some(id) = self.ahead_queue.pop() {
            let stage = Stage::new(&self.gpu, scene::build(&presets::get(id), &press), w, h);
            let key = cache::key(&stage);
            if !cache::has(&key) {
                let job = Job::full(&self.gpu, &stage, ArmPose::Parked, wall::FINISHED);
                self.ahead = Some((stage, job, key));
                return;
            }
        }
    }

    // MARK: What is playing

    fn handle(&mut self, event: Event) {
        match event {
            Event::Changed(np) => {
                let key = np.as_ref().map(NowPlaying::track_key).unwrap_or_default();
                if key != self.track {
                    self.track = key;
                    self.lyrics = None;
                }
                self.playing = np;
                self.refresh_ui();
                self.update_captions();
            }
            Event::Artwork(img) => self.set_cover(img),
            Event::Lyrics(lyrics) => {
                // A lookup can take seconds; the record may have changed.
                self.lyrics = lyrics.filter(|l| l.track_key() == self.track);
                self.update_captions();
            }
            Event::Denied(source) => {
                self.denied = Some(source);
                self.alert = Some(source);
                self.refresh_ui();
            }
        }
    }

    /// A new record goes on: its cover becomes the sleeve and the label,
    /// and the one that was playing joins the stack.
    fn set_cover(&mut self, img: Option<Image>) {
        let img = img.unwrap_or_else(|| cover::cover(if self.track.is_empty() { "spindle" } else { &self.track }, 1024));
        let tex = Arc::new(self.gpu.art(&img));
        self.cover_small = Arc::new(nowplaying::square(img, 168));
        self.art.last = std::mem::replace(&mut self.cover, tex.clone());
        if Arc::ptr_eq(&self.art.label, &self.art.sleeve) {
            self.art.label = tex.clone();
        }
        self.art.sleeve = tex;
        self.walls.iter_mut().for_each(Wall::art_changed);
        self.lock_dirty(3.0);
        self.refresh_ui();
    }

    fn update_captions(&self) {
        let show_info = prefs::show_track_info();
        let show_lyrics = prefs::show_lyrics();
        let caption = self.playing.as_ref().filter(|_| show_info).map(|np| {
            let mut by = np.artist.clone();
            if !np.album.is_empty() && np.album != np.title {
                by = if by.is_empty() { np.album.clone() } else { format!("{by} · {}", np.album) };
            }
            let state = if np.is_playing { "" } else { "PAUSED · " };
            (format!("{state}{}", np.source.display_name().to_uppercase()), np.title.clone(), by)
        });
        let lyric = match (&self.playing, &self.lyrics) {
            (Some(np), Some(lyrics)) if show_lyrics => Some(lyrics.window(np.elapsed(), np.duration)),
            _ => None,
        };
        for wall in &self.walls {
            wall.set_caption(caption.as_ref().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())));
            wall.set_lyrics(lyric);
        }
    }

    fn refresh_ui(&self) {
        self.ui.refresh(&ui::State {
            active_scene: self.active_scene(),
            playing: self.playing.clone(),
            cover: Some(self.cover_small.clone()),
            denied: self.denied,
        });
    }

    // MARK: The user

    fn drain_actions(&mut self) {
        for action in PENDING.with(|p| std::mem::take(&mut *p.borrow_mut())) {
            self.perform(action);
        }
    }

    fn perform(&mut self, action: Action) {
        match action {
            Action::SelectScene(id) => {
                // Choosing a room by hand is choosing not to follow the clock.
                prefs::set_scene_id(&id);
                prefs::set_follows_clock(false);
                self.apply_scene();
            }
            Action::SetFollowsClock(on) => {
                prefs::set_follows_clock(on);
                self.apply_scene();
            }
            Action::SetPressing(id) => {
                prefs::set_pressing_id(&id);
                self.apply_scene();
            }
            Action::SetSpinWhenPaused(on) => prefs::set_spin_when_paused(on),
            Action::SetShowTrackInfo(on) => prefs::set_show_track_info(on),
            Action::SetShowLyrics(on) => prefs::set_show_lyrics(on),
            Action::SetLyricsLookup(on) => {
                prefs::set_lyrics_lookup(on);
                self.monitor.set_lookup(on);
                self.monitor.refresh();
            }
            Action::SetLockScreen(on) => {
                prefs::set_lock_screen(on);
                self.lock_wanted = on;
                if on {
                    self.lock_dirty(0.5);
                } else {
                    self.lock_files.clear();
                    lockscreen::restore(self.mtm);
                }
            }
            Action::SetLaunchAtLogin(on) => prefs::set_launch_at_login(on),
            Action::RecheckPermissions => {
                self.denied = None;
                self.monitor.clear_denials();
            }
            Action::OpenRecordsFolder => {
                pressing::install_guide();
                if let Some(dir) = pressing::support_dir("Records") {
                    let _ = std::process::Command::new("/usr/bin/open").arg(dir).spawn();
                }
            }
            Action::OpenSettings => self.ui.show_settings(),
            Action::Quit => {
                NSApplication::sharedApplication(self.mtm).terminate(None);
                return;
            }
        }
        self.update_captions();
        self.refresh_ui();
        self.set_interval(1.0 / 60.0);
    }

    // MARK: The lock screen

    fn lock_dirty(&mut self, after: f32) {
        self.lock_after = Instant::now() + Duration::from_secs_f32(after);
    }

    /// The lock screen shows the desktop picture, so a still of the room
    /// is handed to the system whenever the room has settled into a new one.
    fn update_lock_screen(&mut self) {
        while let Ok((display, path)) = self.lock_rx.try_recv() {
            self.lock_files.insert(display, path);
            if self.lock_wanted && self.lock_files.len() >= self.walls.len() {
                let files: Vec<_> = self.lock_files.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                lockscreen::apply(self.mtm, &files);
            }
        }
        let now = Instant::now();
        if !self.lock_wanted || self.lock_after > now || !self.walls.iter().all(|w| w.finished() && !w.busy()) {
            return;
        }
        // Not again until something changes.
        self.lock_after = now + Duration::from_secs(86_400 * 365);
        let Some(dir) = lockscreen::directory() else { return };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        self.lock_files.clear();
        for wall in &self.walls {
            let Some(img) = wall.snapshot(&self.gpu) else { continue };
            let path = dir.join(format!("{}-{stamp}.png", wall.display));
            let (tx, display) = (self.lock_tx.clone(), wall.display.clone());
            // Compressing a full-screen PNG takes long enough to drop frames.
            std::thread::spawn(move || match crate::cli::write_png(&img, &path) {
                Ok(()) => drop(tx.send((display, path))),
                Err(e) => crate::log::warn(&format!("lock screen still: {e}")),
            });
        }
    }

    // MARK: The clock

    fn set_interval(&mut self, seconds: f64) {
        if (seconds - self.interval).abs() < 1e-6 {
            return;
        }
        if let Some(timer) = self.timer.take() {
            timer.invalidate();
        }
        self.interval = seconds;
        DELEGATE.with(|d| {
            let d = d.borrow();
            let Some(delegate) = d.as_ref() else { return };
            let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(seconds, delegate, sel!(tick:), None, true) };
            // Common modes, so the record keeps turning while a menu is open.
            unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
            self.timer = Some(timer);
        });
    }

    fn tick(&mut self) {
        let now = Instant::now();
        // A long gap is the machine having slept, not the record having spun.
        let dt = (now - self.last_tick).as_secs_f32().min(0.25);
        self.last_tick = now;
        self.frame = self.frame.wrapping_add(1);

        self.drain_actions();
        self.ui.poll();
        for event in self.monitor.drain() {
            self.handle(event);
        }

        let visible = self.walls.iter().any(Wall::visible);
        if visible == self.hidden {
            self.hidden = !visible;
            // Nobody is looking: ask the music apps far less often.
            self.monitor.set_interval(if visible { 2.0 } else { 10.0 });
            if visible {
                self.monitor.refresh();
            }
        }

        if now.duration_since(self.last_second).as_secs_f32() >= 1.0 {
            self.last_second = now;
            if let Some(latest) = self.monitor.latest() {
                if self.playing.as_ref().is_some_and(|np| np.track_key() == latest.track_key()) {
                    self.playing = Some(latest);
                }
            }
            if prefs::follows_clock() {
                self.apply_scene();
            }
            self.spare = power_to_spare();
            if self.ahead.is_some() && now.duration_since(self.ahead_touched) > LEFTOVER {
                self.ahead = None;
            }
            if prefs::show_lyrics() && self.lyrics.is_some() {
                self.update_captions();
            }
            self.update_lock_screen();
        }

        // Low Power Mode is the user saying what matters more. The room
        // stays; the motion goes.
        let saving = NSProcessInfo::processInfo().isLowPowerModeEnabled();
        let turning = !saving && self.playing.as_ref().is_some_and(|np| np.is_playing || prefs::spin_when_paused());
        let target = if turning { 1.0 } else { 0.0 };
        let tau = if target > self.speed { SPIN_UP } else { COAST };
        self.speed += (target - self.speed) * (1.0 - (-dt / tau).exp());
        if (self.speed - target).abs() < 0.002 {
            self.speed = target;
        }
        let spinning = self.speed > 0.0;
        self.angle = (self.angle + RPM_33 * self.speed * dt) % std::f32::consts::TAU;

        if !visible {
            self.set_interval(1.0);
            return;
        }

        // A new room is what the user is waiting for, so it gets nearly
        // all of every frame until it is done; the record turns a little
        // less smoothly for those few seconds. An arm patch is nobody's
        // hurry and takes only what is spare.
        let urgent = self.walls.iter().any(Wall::hurried);
        let (budget, tile) = match (urgent, spinning) {
            (true, _) => (Duration::from_millis(26), 0.024),
            (false, true) => (Duration::from_millis(3), 0.006),
            (false, false) => (Duration::from_millis(11), 0.022),
        };
        let wanted = self.wanted_pose();
        let mut finished = false;
        if let Some(wall) = self.walls.iter_mut().find(|w| w.baking()) {
            finished = wall.step(&self.gpu, budget, tile, wanted);
        } else {
            for wall in &mut self.walls {
                wall.step(&self.gpu, budget, tile, wanted);
            }
            if self.spare && !self.walls.iter().any(Wall::baking) {
                self.bake_ahead(budget, tile);
            }
        }
        if finished {
            self.lock_dirty(1.5);
        }

        let mut busy = spinning;
        for wall in &mut self.walls {
            wall.advance(&self.gpu, dt);
            if spinning || wall.busy() {
                wall.draw(&self.gpu, &self.art, self.angle, (self.frame % 64) as f32 * 17.0);
            }
            busy |= wall.busy();
        }
        busy |= self.spare && (self.ahead.is_some() || !self.ahead_queue.is_empty());
        // A new picture can move the lyric to a clearer part of the wall.
        // Every wall is asked, not just the first to say yes: asking clears it.
        if self.walls.iter_mut().map(Wall::take_text_moved).filter(|moved| *moved).count() > 0 {
            self.update_captions();
        }
        self.set_interval(if busy { 1.0 / 60.0 } else { 0.5 });
    }
}

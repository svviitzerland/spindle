//! The menu-bar app: one wallpaper window per display, and the wiring
//! between what is playing and what the deck is doing.
//!
//! The main thread only ever draws. Rooms are baked on a thread of their own
//! (`darkroom.rs`), the music apps are asked about on another
//! (`nowplaying.rs`), and covers are got ready on whichever is free. Each
//! calls `nudge` when it has something, and `App::collect` takes it in.

mod cue;
mod darkroom;
pub mod lockscreen;
pub mod nowplaying;
pub mod prefs;
mod thumbs;
pub mod ui;
mod wall;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate, NSApplicationDidChangeScreenParametersNotification,
    NSScreen, NSWindowDidChangeOcclusionStateNotification, NSWorkspace, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSNotificationSuspensionBehavior, NSObject, NSObjectProtocol, NSProcessInfo,
    NSProcessInfoThermalState, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer,
};
use objc2_quartz_core::{CACurrentMediaTime, CADisplayLink, CAFrameRateRange};

use crate::render::gpu::{Gpu, Image, Tex};
use crate::scene::{cover, presets, pressing, time};
use cue::Cue;
use darkroom::{Darkroom, Want};
use nowplaying::{Event, Lyrics, Monitor, NowPlaying, Source};
use ui::{Action, Ui};
use wall::{Deck, Wall};

/// 33⅓ revolutions a minute, in radians a second.
const RPM_33: f32 = 33.333 / 60.0 * std::f32::consts::TAU;
/// A platter is heavy. It takes most of a second to come up to speed and
/// rather longer to coast down, and a record that snaps on and off reads
/// as a video being paused.
const SPIN_UP: f32 = 0.62;
const COAST: f32 = 1.45;
/// Frames a second while something moves, and how many will do in Low Power
/// Mode. The room could stand still then, but with the music playing a
/// record that does not turn looks broken, not thrifty.
const FRAMES: f64 = 60.0;
const FRAMES_SAVING: f64 = 30.0;
/// How often to do the chores, in seconds, and how often when nobody can
/// see the walls.
const CHORES: f64 = 1.0;
const CHORES_UNSEEN: f64 = 5.0;

/// What calls for each frame while something moves.
enum Pulse {
    /// The display itself, which can say when a frame will be seen.
    Display(Retained<CADisplayLink>),
    /// Before macOS 14 it could not be asked, and a timer has to do.
    Timer(Retained<NSTimer>),
}

impl Pulse {
    fn start(mtm: MainThreadMarker, delegate: &Delegate, frames: f64) -> Option<Pulse> {
        let main = NSRunLoop::mainRunLoop();
        let screen = NSScreen::screens(mtm).firstObject()?;
        // Common modes, so the record keeps turning while a menu is open.
        if screen.respondsToSelector(sel!(displayLinkWithTarget:selector:)) {
            let link = unsafe { screen.displayLinkWithTarget_selector(delegate, sel!(frame:)) };
            // A display that could go faster need not: this is no game.
            let near = |share: f64| (frames * share) as f32;
            link.setPreferredFrameRateRange(CAFrameRateRange { minimum: near(0.66), maximum: near(1.34), preferred: near(1.0) });
            unsafe { link.addToRunLoop_forMode(&main, NSRunLoopCommonModes) };
            return Some(Pulse::Display(link));
        }
        let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(1.0 / frames, delegate, sel!(frame:), None, true) };
        unsafe { main.addTimer_forMode(&timer, NSRunLoopCommonModes) };
        Some(Pulse::Timer(timer))
    }
}

impl Drop for Pulse {
    fn drop(&mut self) {
        match self {
            Pulse::Display(link) => link.invalidate(),
            Pulse::Timer(timer) => timer.invalidate(),
        }
    }
}

/// A cover ready to be put on the deck: which one it is, counting from the
/// first, and a small copy for the settings window.
type Cover = (u32, Arc<Tex>, Arc<Image>);

struct App {
    mtm: MainThreadMarker,
    gpu: Arc<Gpu>,
    ui: Rc<Ui>,
    monitor: Monitor,
    darkroom: Darkroom,
    walls: Vec<Wall>,
    /// The displays the walls were put up for, as `wall::describe` has them.
    screens: Vec<String>,
    /// What the room on screen was made from, to tell when it must change.
    room: String,

    deck: Deck,
    cue: Cue,
    /// How fast the record is turning; 1 is as it should be.
    speed: f32,
    /// The cover of the track that is playing, large and small.
    cover: Arc<Tex>,
    cover_small: Arc<Image>,
    covers_asked: u32,
    cover_tx: Sender<Cover>,
    cover_rx: Receiver<Cover>,

    playing: Option<NowPlaying>,
    track: String,
    lyrics: Option<Lyrics>,
    /// The line of them that is up.
    line: Option<usize>,
    denied: Option<Source>,
    alert: Option<Source>,

    /// There while anything moves, and only then.
    pulse: Option<Pulse>,
    last_frame: f64,
    chores: Option<Retained<NSTimer>>,
    /// Whether any of the walls can be seen.
    seen: bool,
    /// Whether there is power to spare for work nobody is waiting on.
    spare: bool,
    /// Whether Low Power Mode is on. Everything still moves, half as often.
    saving: bool,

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
        /// Sent by a display link or by a timer.
        #[unsafe(method(frame:))]
        fn frame(&self, sender: &AnyObject) {
            let at = sender.downcast_ref::<CADisplayLink>().map_or_else(|| CACurrentMediaTime(), CADisplayLink::targetTimestamp);
            with_app(|app| app.frame(at));
        }

        #[unsafe(method(chores:))]
        fn chores(&self, _timer: &NSTimer) {
            with_app(App::do_chores);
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

        /// Something was moved over the desktop, or away from it.
        #[unsafe(method(coverChanged:))]
        fn cover_changed(&self, _note: &NSNotification) {
            with_app(App::look_up);
        }

        /// Music or Spotify says that it has started, stopped or moved on.
        #[unsafe(method(musicChanged:))]
        fn music_changed(&self, _note: &NSNotification) {
            with_app(|app| app.monitor.look());
        }

        #[unsafe(method(woke:))]
        fn woke(&self, _note: &NSNotification) {
            with_app(|app| app.monitor.look());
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
/// of something, the request waits until it is done.
fn act(action: Action) {
    PENDING.with(|p| p.borrow_mut().push(action));
    with_app(App::drain_actions);
}

/// Have the main thread take in what the others have made. This may be
/// called from any of them, as often as they like: until it gets round to
/// it, once is as good as many times.
fn nudge() {
    static CALLED: AtomicBool = AtomicBool::new(false);
    if !CALLED.swap(true, Ordering::AcqRel) {
        DispatchQueue::main().exec_async(|| {
            CALLED.store(false, Ordering::Release);
            with_app(App::collect);
        });
    }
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
        Ok(gpu) => Arc::new(gpu),
        Err(e) => {
            crate::log::warn(&format!("no GPU: {e}"));
            NSApplication::sharedApplication(mtm).terminate(None);
            return;
        }
    };
    pressing::install_guide();
    let idle_image = cover::cover("spindle", 1024);
    let idle = Arc::new(gpu.art(&idle_image));
    let last = Arc::new(gpu.art(&cover::cover("low hours", 512)));
    let (lock_tx, lock_rx) = channel();
    let (cover_tx, cover_rx) = channel();
    let monitor = Monitor::start(nudge);
    monitor.set_lookup(prefs::lyrics_lookup());
    let mut app = App {
        mtm,
        ui: Rc::new(Ui::new(mtm, gpu.clone(), act, nudge)),
        monitor,
        darkroom: Darkroom::open(gpu.clone(), nudge),
        walls: vec![],
        screens: vec![],
        room: String::new(),
        deck: Deck {
            label: idle.clone(),
            sleeve: idle.clone(),
            last,
            angle: 0.6,
            shutter: 0.0,
            pose: Cue::new().pose(),
            swinging: false,
        },
        cue: Cue::new(),
        speed: 0.0,
        cover: idle,
        cover_small: Arc::new(nowplaying::square(idle_image, 168)),
        covers_asked: 0,
        cover_tx,
        cover_rx,
        playing: None,
        track: String::new(),
        lyrics: None,
        line: None,
        denied: None,
        alert: None,
        pulse: None,
        last_frame: 0.0,
        chores: None,
        seen: true,
        spare: power_to_spare(),
        saving: NSProcessInfo::processInfo().isLowPowerModeEnabled(),
        lock_wanted: prefs::lock_screen(),
        lock_after: Instant::now(),
        lock_files: HashMap::new(),
        lock_tx,
        lock_rx,
        gpu,
    };
    app.rebuild_walls();
    app.refresh_ui();
    app.schedule_chores();
    APP.with(|cell| *cell.borrow_mut() = Some(app));

    DELEGATE.with(|d| {
        let d = d.borrow();
        let Some(delegate) = d.as_ref() else { return };
        let here = NSNotificationCenter::defaultCenter();
        let everywhere = NSDistributedNotificationCenter::defaultCenter();
        unsafe {
            here.addObserver_selector_name_object(delegate, sel!(screensChanged:), Some(NSApplicationDidChangeScreenParametersNotification), None);
            here.addObserver_selector_name_object(delegate, sel!(coverChanged:), Some(NSWindowDidChangeOcclusionStateNotification), None);
            NSWorkspace::sharedWorkspace().notificationCenter().addObserver_selector_name_object(
                delegate,
                sel!(woke:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
            for name in nowplaying::ANNOUNCEMENTS {
                // At once: an app that is never in front would otherwise be
                // told only when it next was.
                everywhere.addObserver_selector_name_object_suspensionBehavior(
                    delegate,
                    sel!(musicChanged:),
                    Some(&NSString::from_str(name)),
                    None,
                    NSNotificationSuspensionBehavior::DeliverImmediately,
                );
            }
        }
    });
}

impl App {
    // MARK: The room

    /// One window per display, each with the room baked to its own shape.
    fn rebuild_walls(&mut self) {
        // The system says that displays have changed a good deal more often
        // than they do.
        let screens = NSScreen::screens(self.mtm);
        let now: Vec<String> = screens.iter().map(|s| wall::describe(&s)).collect();
        if now == self.screens {
            return;
        }
        self.screens = now;
        self.walls.iter().for_each(Wall::close);
        self.walls = screens.iter().filter_map(|screen| Wall::new(self.mtm, &self.gpu, &screen)).collect();
        // Frames were being called for by a display that may be gone.
        self.pulse = None;
        self.room.clear();
        self.apply_scene();
        self.look_up();
    }

    /// Ask for whichever room should be on screen now, unless it already is.
    fn apply_scene(&mut self) {
        let press = prefs::pressing_id();
        let clock = prefs::follows_clock();
        // The hour is rounded to the half, so the room changes at most twice
        // an hour as the sun moves.
        let hour = (time::hour_now() * 2.0).round() / 2.0;
        let preset = if clock { time::scene(hour) } else { presets::get(&prefs::scene_id()) };
        let room = format!("{}{}/{press}", preset.id, if clock { format!("@{hour}") } else { String::new() });
        if room == self.room || self.walls.is_empty() {
            return;
        }
        // Not before it is needed: one of the user's own is read from disk.
        let press = pressing::find(&press);
        // The sun moves on more slowly than anybody changes their mind.
        let secs = if clock && self.active_scene() == preset.id { 6.0 } else { 0.7 };
        self.room = room;
        let mut now = vec![];
        for wall in &mut self.walls {
            let want = Want::new(&preset, &press, wall.bake_size());
            wall.expect(&want.key, preset.name, preset.lyrics, secs);
            now.push(want);
        }
        // Changing scene should be a dissolve, not a wait, and the only way
        // to have a room ready is to have made it already.
        let size = self.walls[0].bake_size();
        let later = if clock {
            [0.5, 1.0].map(|ahead| Want::new(&time::scene((hour + ahead) % 24.0), &press, size)).into()
        } else {
            presets::all().iter().filter(|p| p.id != preset.id).map(|p| Want::new(p, &press, size)).collect()
        };
        self.darkroom.order(now, later);
        self.lock_dirty(4.0);
        // A pressing can carry its own label; otherwise the label is the cover.
        self.deck.label = match press.label.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| nowplaying::decode_image(&b)) {
            Some(img) => Arc::new(self.gpu.art(&nowplaying::square(img, 1024))),
            None => self.cover.clone(),
        };
    }

    fn active_scene(&self) -> String {
        self.room.split(['@', '/']).next().unwrap_or("daylight").to_string()
    }

    /// How far through a side the stylus should be, or None when the arm
    /// should be on its rest.
    fn groove(&self) -> Option<f32> {
        let on = |np: &&NowPlaying| np.is_playing || prefs::spin_when_paused();
        self.playing.as_ref().filter(on).map(|np| np.progress() as f32)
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
                self.pace_monitor();
            }
            Event::Artwork(img) => self.get_cover_ready(img),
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

    /// A cover has to be drawn if there is none, and copied out in every size
    /// before the GPU can use it. That takes longer than a frame does, so it
    /// is not done here.
    fn get_cover_ready(&mut self, img: Option<Image>) {
        self.covers_asked += 1;
        let (nth, tx, gpu) = (self.covers_asked, self.cover_tx.clone(), self.gpu.clone());
        let name = if self.track.is_empty() { "spindle".to_string() } else { self.track.clone() };
        std::thread::spawn(move || {
            let img = img.unwrap_or_else(|| cover::cover(&name, 1024));
            let tex = Arc::new(gpu.art(&img));
            // Nobody listening means the app is on its way out.
            if tx.send((nth, tex, Arc::new(nowplaying::square(img, 168)))).is_ok() {
                nudge();
            }
        });
    }

    /// A new record goes on: its cover becomes the sleeve and the label,
    /// and the one that was playing joins the stack.
    fn set_cover(&mut self, (nth, tex, small): Cover) {
        // One for a track that has been skipped since is of no use.
        if nth != self.covers_asked {
            return;
        }
        // Dissolve to it rather than cut.
        for wall in &mut self.walls {
            wall.dissolve(&self.gpu, &self.deck, 0.9);
        }
        self.cover_small = small;
        self.deck.last = std::mem::replace(&mut self.cover, tex.clone());
        if Arc::ptr_eq(&self.deck.label, &self.deck.sleeve) {
            self.deck.label = tex.clone();
        }
        self.deck.sleeve = tex;
        self.lock_dirty(3.0);
        self.refresh_ui();
    }

    fn update_captions(&mut self) {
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
        self.line = self.current_line();
        for wall in &self.walls {
            wall.set_caption(caption.as_ref().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())));
            wall.set_lyrics(lyric);
        }
    }

    /// The line of the lyrics that is being sung, by its number.
    fn current_line(&self) -> Option<usize> {
        let np = self.playing.as_ref()?;
        self.lyrics.as_ref().map(|l| l.line_index(np.elapsed(), np.duration))
    }

    /// Keep the words in step with the music.
    fn follow_lyrics(&mut self) {
        if self.line != self.current_line() {
            self.update_captions();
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
        self.stir();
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
        if !self.lock_wanted || self.lock_after > now || !self.walls.iter().all(Wall::finished) {
            return;
        }
        // Not again until something changes.
        self.lock_after = now + Duration::from_secs(86_400 * 365);
        let Some(dir) = lockscreen::directory() else { return };
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        self.lock_files.clear();
        for wall in &mut self.walls {
            let Some(still) = wall.portrait(&self.gpu, &self.deck) else { continue };
            let path = dir.join(format!("{}-{stamp}.png", wall.display));
            let (tx, gpu, display) = (self.lock_tx.clone(), self.gpu.clone(), wall.display.clone());
            // Compressing a full-screen PNG takes long enough to drop frames.
            std::thread::spawn(move || match crate::cli::write_png(&gpu.read(&still), &path) {
                Ok(()) => drop(tx.send((display, path))),
                Err(e) => crate::log::warn(&format!("lock screen still: {e}")),
            });
        }
    }

    // MARK: Frames

    /// Bring the walls up to date for `at`, on the clock displays go by, and
    /// see to it that there is another frame if anything is still moving.
    fn frame(&mut self, at: f64) {
        // The first after a rest follows on from nothing.
        let frames = if self.saving { FRAMES_SAVING } else { FRAMES };
        let dt = if self.pulse.is_some() { (at - self.last_frame).clamp(0.0, 0.1) } else { 1.0 / frames } as f32;
        self.last_frame = at;

        let groove = self.groove();
        self.deck.swinging = self.cue.step(groove, dt);
        self.deck.pose = self.cue.pose();

        let target = if groove.is_some() { 1.0 } else { 0.0 };
        let tau = if target > self.speed { SPIN_UP } else { COAST };
        self.speed += (target - self.speed) * (1.0 - (-dt / tau).exp());
        if (self.speed - target).abs() < 0.002 {
            self.speed = target;
        }
        self.deck.angle = (self.deck.angle + RPM_33 * self.speed * dt) % std::f32::consts::TAU;
        // The shutter is open for half of each frame, as in a film camera.
        self.deck.shutter = RPM_33 * self.speed * 0.5 / frames as f32;

        let mut moving = self.speed > 0.0 || self.deck.swinging;
        for wall in self.walls.iter_mut().filter(|w| w.visible()) {
            wall.draw(&self.gpu, &self.deck, dt);
            moving |= wall.busy();
        }
        self.follow_lyrics();
        self.darkroom.keep_posted(self.deck.pose, moving, self.spare, self.seen);
        self.pulse = match self.pulse.take() {
            _ if !moving || !self.seen => None,
            None => DELEGATE.with(|d| d.borrow().as_ref().and_then(|d| Pulse::start(self.mtm, d, frames))),
            running => running,
        };
    }

    /// Something may have changed: draw, unless frames are coming anyway.
    fn stir(&mut self) {
        if self.seen && self.pulse.is_none() {
            self.frame(CACurrentMediaTime());
        }
    }

    /// Take in whatever the other threads have made.
    fn collect(&mut self) {
        self.ui.poll();
        for event in self.monitor.drain() {
            self.handle(event);
        }
        while let Ok(cover) = self.cover_rx.try_recv() {
            self.set_cover(cover);
        }
        for print in self.darkroom.collect() {
            for wall in &mut self.walls {
                wall.receive(&self.gpu, &self.deck, &print);
            }
        }
        // A new picture can move the lyric to a clearer part of the wall.
        // Every wall is asked, not just the first to say yes: asking clears it.
        if self.walls.iter_mut().map(Wall::take_text_moved).filter(|moved| *moved).count() > 0 {
            self.update_captions();
        }
        self.stir();
    }

    // MARK: Chores

    fn schedule_chores(&mut self) {
        if let Some(timer) = self.chores.take() {
            timer.invalidate();
        }
        let every = if self.seen { CHORES } else { CHORES_UNSEEN };
        self.chores = DELEGATE.with(|d| {
            let d = d.borrow();
            let timer = unsafe { NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(every, d.as_ref()?, sel!(chores:), None, true) };
            // None of it is urgent, so the system may put it together with
            // whatever else it has to wake up for.
            timer.setTolerance(every * 0.3);
            unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
            Some(timer)
        });
    }

    /// Notice whether anybody can see the walls. The desktop spends most of
    /// its life covered, and nothing is drawn while it is.
    fn look_up(&mut self) {
        let seen = self.walls.iter().any(Wall::visible);
        if seen == self.seen {
            return;
        }
        self.seen = seen;
        self.schedule_chores();
        self.pace_monitor();
        if seen {
            self.monitor.look();
            // Whatever the arm did meanwhile, it has done.
            self.cue.jump(self.groove());
            self.stir();
        } else {
            self.pulse = None;
            self.walls.iter_mut().for_each(Wall::settle);
            self.darkroom.keep_posted(self.deck.pose, false, self.spare, false);
        }
    }

    /// Ask the music apps no more often than it matters. They say so
    /// themselves when they start, stop or change track, but not when
    /// somebody jumps to another part of one.
    fn pace_monitor(&self) {
        let playing = self.playing.as_ref().is_some_and(|np| np.is_playing);
        self.monitor.set_interval(match (self.seen, playing) {
            (true, true) => 2.0,
            (true, false) => 5.0,
            (false, _) => 30.0,
        });
    }

    /// What wants looking at now and then, whether or not anything moves.
    fn do_chores(&mut self) {
        self.look_up();
        self.drain_actions();
        self.collect();
        if let Some(latest) = self.monitor.latest() {
            if self.playing.as_ref().is_some_and(|np| np.track_key() == latest.track_key()) {
                self.playing = Some(latest);
            }
        }
        if prefs::follows_clock() {
            self.apply_scene();
        }
        self.spare = power_to_spare();
        let saving = NSProcessInfo::processInfo().isLowPowerModeEnabled();
        if saving != self.saving {
            // The next frame starts it again, at the new rate.
            (self.saving, self.pulse) = (saving, None);
        }
        self.darkroom.keep_posted(self.deck.pose, self.pulse.is_some(), self.spare, self.seen);
        self.update_lock_screen();
        self.follow_lyrics();
        self.stir();
        self.gpu.tidy();
    }
}

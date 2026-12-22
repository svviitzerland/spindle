//! The only things you can click: the menu-bar item, the settings window
//! and the alert that explains a refused permission.
//!
//! Spindle has no main window, because the wallpaper is the app. Nothing in
//! here changes a setting. Every click is reported as an `Action` and the
//! controls are then redrawn from what the preferences actually say, so a
//! control can never drift from the thing it claims to show.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSBackingStoreType, NSBitmapImageRep, NSBox, NSBoxType, NSButton,
    NSButtonType, NSCellImagePosition, NSColor, NSControlSize, NSControlStateValueOff, NSControlStateValueOn,
    NSDeviceRGBColorSpace, NSFont, NSFontWeightRegular, NSFontWeightSemibold, NSImage,
    NSImageScaling, NSImageView, NSLayoutAttribute, NSLayoutConstraintOrientation, NSLineBreakMode, NSMenu,
    NSMenuItem, NSStackView, NSStackViewDistribution, NSStatusBar, NSStatusItem, NSSwitch, NSTextAlignment,
    NSTextField, NSTitlePosition, NSUserInterfaceLayoutOrientation, NSVariableStatusItemLength, NSView, NSWindow,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSBundle, NSEdgeInsets, NSPoint, NSRect, NSSize, NSString, NSURL};

use super::nowplaying::{NowPlaying, Source};
use super::{prefs, thumbs};
use crate::render::gpu::{Gpu, Image};
use crate::scene::{presets, pressing};

/// Something the user asked for.
pub enum Action {
    SelectScene(String),
    SetFollowsClock(bool),
    SetPressing(String),
    SetSpinWhenPaused(bool),
    SetShowTrackInfo(bool),
    SetShowLyrics(bool),
    SetLyricsLookup(bool),
    SetLockScreen(bool),
    SetLaunchAtLogin(bool),
    RecheckPermissions,
    OpenRecordsFolder,
    OpenSettings,
    Quit,
}

/// What the controls cannot find out from the preferences alone.
#[derive(Clone)]
pub struct State {
    /// What is on screen, which is not the stored choice when the clock is
    /// driving.
    pub active_scene: String,
    pub playing: Option<NowPlaying>,
    /// The sleeve on the deck, small.
    pub cover: Option<Arc<Image>>,
    /// Set when macOS has refused Apple Events for a source.
    pub denied: Option<Source>,
}

const WIDTH: f64 = 524.0;
const INSET: f64 = 20.0;
/// The room left for content between the insets.
const INNER: f64 = WIDTH - INSET * 2.0;
/// A scene's picture in the gallery, in points, and how many to a row.
const TILE: (f64, f64) = (110.0, 68.0);
const TILES_ACROSS: usize = 4;
/// Room round a picture or a swatch for the ring that marks the one chosen.
const RING: f64 = 4.0;
const SWATCH: f64 = 30.0;
/// Text inside a card stops this far short of its edges.
const PAD: f64 = 12.0;

const AUTOMATION_PANE: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation";

/// Which checkbox sent `toggle:`.
const TAG_FOLLOWS_CLOCK: isize = 1;
const TAG_SPIN_WHEN_PAUSED: isize = 2;
const TAG_SHOW_TRACK_INFO: isize = 3;
const TAG_SHOW_LYRICS: isize = 4;
const TAG_LYRICS_LOOKUP: isize = 5;
const TAG_LOCK_SCREEN: isize = 6;
const TAG_LAUNCH_AT_LOGIN: isize = 7;

// The object every menu item and control reports to

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Target does not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "SpindleUiTarget"]
    #[ivars = fn(Action)]
    struct Target;

    impl Target {
        #[unsafe(method(selectScene:))]
        fn select_scene(&self, sender: &NSMenuItem) {
            if let Some(id) = represented_id(sender) {
                self.send(Action::SelectScene(id));
            }
        }

        #[unsafe(method(sceneChosen:))]
        fn scene_chosen(&self, sender: &NSButton) {
            if let Some(id) = identifier(sender) {
                self.send(Action::SelectScene(id));
            }
        }

        #[unsafe(method(pressingChosen:))]
        fn pressing_chosen(&self, sender: &NSButton) {
            if let Some(id) = identifier(sender) {
                self.send(Action::SetPressing(id));
            }
        }

        #[unsafe(method(toggle:))]
        fn toggle(&self, sender: &NSSwitch) {
            let on = sender.state() == NSControlStateValueOn;
            let action = match sender.tag() {
                TAG_FOLLOWS_CLOCK => Action::SetFollowsClock(on),
                TAG_SPIN_WHEN_PAUSED => Action::SetSpinWhenPaused(on),
                TAG_SHOW_TRACK_INFO => Action::SetShowTrackInfo(on),
                TAG_SHOW_LYRICS => Action::SetShowLyrics(on),
                TAG_LYRICS_LOOKUP => Action::SetLyricsLookup(on),
                TAG_LOCK_SCREEN => Action::SetLockScreen(on),
                TAG_LAUNCH_AT_LOGIN => Action::SetLaunchAtLogin(on),
                _ => return,
            };
            self.send(action);
        }

        #[unsafe(method(recheckPermissions:))]
        fn recheck_permissions(&self, _sender: Option<&AnyObject>) {
            self.send(Action::RecheckPermissions);
        }

        #[unsafe(method(openRecordsFolder:))]
        fn open_records_folder(&self, _sender: Option<&AnyObject>) {
            self.send(Action::OpenRecordsFolder);
        }

        #[unsafe(method(openSettings:))]
        fn open_settings(&self, _sender: Option<&AnyObject>) {
            self.send(Action::OpenSettings);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.send(Action::Quit);
        }
    }

    unsafe impl NSObjectProtocol for Target {}
);

impl Target {
    fn new(mtm: MainThreadMarker, on_action: fn(Action)) -> Retained<Target> {
        let this = Self::alloc(mtm).set_ivars(on_action);
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, action: Action) {
        (self.ivars())(action);
    }
}

/// The scene or pressing id a picture in the settings window stands for.
fn identifier(view: &NSView) -> Option<String> {
    let id: Option<Retained<NSString>> = unsafe { msg_send![view, identifier] };
    id.map(|id| id.to_string())
}

fn set_identifier(view: &NSView, id: &str) {
    let _: () = unsafe { msg_send![view, setIdentifier: &*ns(id)] };
}

/// The scene a menu item stands for.
fn represented_id(item: &NSMenuItem) -> Option<String> {
    let id = item.representedObject()?.downcast::<NSString>().ok()?;
    Some(id.to_string())
}

// The menu-bar item and everything hanging off it

/// Main thread only, which holding AppKit objects already guarantees.
pub struct Ui {
    mtm: MainThreadMarker,
    target: Retained<Target>,
    /// Never read, but the item leaves the menu bar when this is dropped.
    _status_item: Retained<NSStatusItem>,
    /// One per scene, in the order of `presets::all()`, so the tick can be
    /// moved without rebuilding a menu that may be open.
    scene_items: Vec<(&'static str, Retained<NSMenuItem>)>,
    settings: RefCell<Option<Settings>>,
    /// The last state shown, for a settings window opened between refreshes.
    state: RefCell<State>,
    /// Pictures of the scenes, as they arrive from the thread drawing them.
    thumbs: RefCell<Option<Receiver<(String, PathBuf)>>>,
    gpu: Arc<Gpu>,
    /// Has `poll` called, soon.
    nudge: fn(),
}

impl Ui {
    pub fn new(mtm: MainThreadMarker, gpu: Arc<Gpu>, on_action: fn(Action), nudge: fn()) -> Ui {
        let target = Target::new(mtm, on_action);

        let status_item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = status_item.button(mtm) {
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns("opticaldisc"), Some(&ns("Spindle")));
            match image {
                Some(image) => {
                    // A template takes the menu bar's own colour, light or dark.
                    image.setTemplate(true);
                    button.setImage(Some(&image));
                }
                None => button.setTitle(&ns("Spindle")),
            }
        }

        let menu = NSMenu::new(mtm);
        let header = menu_item(mtm, "Spindle", None, "", &target);
        header.setEnabled(false);
        menu.addItem(&header);
        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let mut scene_items = Vec::new();
        for preset in presets::all() {
            let item = menu_item(mtm, preset.name, Some(sel!(selectScene:)), "", &target);
            unsafe { item.setRepresentedObject(Some(&ns(preset.id))) };
            menu.addItem(&item);
            scene_items.push((preset.id, item));
        }

        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&menu_item(mtm, "Open Records Folder…", Some(sel!(openRecordsFolder:)), "", &target));
        menu.addItem(&menu_item(mtm, "Settings…", Some(sel!(openSettings:)), ",", &target));
        // Reported rather than sent straight to the application, so it goes
        // through the same door as everything else the user asks for.
        menu.addItem(&menu_item(mtm, "Quit Spindle", Some(sel!(quit:)), "q", &target));
        status_item.setMenu(Some(&menu));

        let ui = Ui {
            mtm,
            target,
            _status_item: status_item,
            scene_items,
            settings: RefCell::new(None),
            state: RefCell::new(State { active_scene: prefs::active_scene_id(), playing: None, cover: None, denied: None }),
            thumbs: RefCell::new(None),
            gpu,
            nudge,
        };
        ui.tick(&ui.state.borrow().active_scene);
        ui
    }

    /// Show `state`: move the menu's tick and, if the settings window is
    /// open, set every control in it from the preferences.
    pub fn refresh(&self, state: &State) {
        *self.state.borrow_mut() = state.clone();
        self.tick(&state.active_scene);
        if let Some(settings) = self.settings.borrow().as_ref() {
            // A hidden window is brought up to date when it is next shown.
            if settings.window.isVisible() {
                settings.sync(self.mtm, state, &self.target);
            }
        }
    }

    /// Bring the settings window forward, making it the first time.
    pub fn show_settings(&self) {
        let mut slot = self.settings.borrow_mut();
        let fresh = slot.is_none();
        let settings = slot.get_or_insert_with(|| Settings::build(self.mtm, &self.target));
        if fresh {
            // The gallery shows each room as it really looks, which means
            // drawing it. That happens once, off to one side, and the
            // pictures are kept for next time.
            *self.thumbs.borrow_mut() = Some(thumbs::start(self.gpu.clone(), self.nudge));
        }
        settings.sync(self.mtm, &self.state.borrow(), &self.target);
        if fresh {
            settings.window.center();
        }
        // The app is an accessory, so it has to ask for focus explicitly.
        activate(self.mtm);
        settings.window.makeKeyAndOrderFront(None);
    }

    /// Hang any scene pictures that have been finished since the last call.
    pub fn poll(&self) {
        let mut slot = self.thumbs.borrow_mut();
        let Some(pictures) = slot.as_ref() else { return };
        loop {
            match pictures.try_recv() {
                Ok((id, path)) => {
                    if let Some(settings) = self.settings.borrow().as_ref() {
                        settings.hang(&id, &path);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
        *slot = None;
    }

    /// macOS only prompts once. If the answer was no, nothing in the app can
    /// ask again, so point the user straight at the right settings pane.
    pub fn permission_alert(&self, source: Source) {
        let name = source.display_name();
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&ns(&format!("Spindle cannot read {name}")));
        alert.setInformativeText(&ns(&format!(
            "macOS has not granted Spindle permission to talk to {name}, so the record will keep showing its own \
             artwork.\n\nOpen Privacy & Security › Automation, enable {name} under Spindle, then choose \"Re-check \
             Permissions\" in Settings."
        )));
        alert.addButtonWithTitle(&ns("Open Settings"));
        alert.addButtonWithTitle(&ns("Not Now"));
        activate(self.mtm);

        if alert.runModal() == NSAlertFirstButtonReturn {
            if let Some(url) = NSURL::URLWithString(&ns(AUTOMATION_PANE)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }
    }

    /// Tick whatever is actually on screen.
    fn tick(&self, active_scene: &str) {
        for (id, item) in &self.scene_items {
            item.setState(if *id == active_scene { NSControlStateValueOn } else { NSControlStateValueOff });
        }
    }
}

// The settings window
//
// It is laid out to be looked at rather than read: what is playing, with
// its sleeve; the rooms as pictures of themselves; the pressings as small
// records in their own colours; and the handful of switches in one card.

/// A picture that can be clicked, and the ring that says it is the one.
struct Choice {
    id: String,
    /// All of it, to be put in a row.
    view: Retained<NSView>,
    ring: Retained<NSBox>,
    button: Retained<NSButton>,
    caption: Option<Retained<NSTextField>>,
}

impl Choice {
    fn mark(&self, chosen: bool) {
        self.ring.setBorderWidth(if chosen { 2.5 } else { 0.0 });
        if let Some(caption) = &self.caption {
            let weight = unsafe { if chosen { NSFontWeightSemibold } else { NSFontWeightRegular } };
            caption.setFont(Some(&NSFont::systemFontOfSize_weight(11.0, weight)));
            let ink = if chosen { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
            caption.setTextColor(Some(&ink));
        }
    }
}

struct Settings {
    window: Retained<NSWindow>,
    /// Everything in the window. Its fitting height is the window's height.
    content: Retained<NSStackView>,
    cover: Retained<NSImageView>,
    /// The sleeve last shown, to save making the same picture twice.
    cover_shown: RefCell<Option<Arc<Image>>>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    status: Retained<NSTextField>,
    denied: Retained<NSView>,
    denied_title: Retained<NSTextField>,
    scenes: Vec<Choice>,
    tagline: Retained<NSTextField>,
    follows_clock: Retained<NSSwitch>,
    /// The row the pressings sit in, rebuilt when the Records folder changes.
    pressing_row: Retained<NSStackView>,
    pressing_name: Retained<NSTextField>,
    pressings: RefCell<Vec<Choice>>,
    /// What `pressings` was built from, to tell when it needs redoing.
    pressings_from: RefCell<Vec<(String, String)>>,
    spin_when_paused: Retained<NSSwitch>,
    show_track_info: Retained<NSSwitch>,
    show_lyrics: Retained<NSSwitch>,
    lyrics_lookup: Retained<NSSwitch>,
    lock_screen: Retained<NSSwitch>,
    launch_at_login: Retained<NSSwitch>,
}

impl Settings {
    fn build(mtm: MainThreadMarker, target: &Target) -> Settings {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, 640.0));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                frame,
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // Closing only hides it. The default would free a window this
        // struct still points at.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns("Spindle"));

        let content = column(mtm, 16.0);
        content.setEdgeInsets(NSEdgeInsets { top: INSET - 4.0, left: INSET, bottom: INSET - 6.0, right: INSET });

        // Now playing: the sleeve, and what is on it.
        let cover = NSImageView::new(mtm);
        cover.setImageScaling(NSImageScaling::ScaleAxesIndependently);
        round(&cover, 7.0);
        fix_size(&cover, 56.0, 56.0);
        let title = line(mtm, 14.0, unsafe { NSFontWeightSemibold }, false);
        let subtitle = line(mtm, 12.0, unsafe { NSFontWeightRegular }, true);
        let status = line(mtm, 10.0, unsafe { NSFontWeightSemibold }, true);
        let words = column(mtm, 3.0);
        words.addArrangedSubview(&title);
        words.addArrangedSubview(&subtitle);
        words.addArrangedSubview(&status);
        words.setCustomSpacing_afterView(6.0, &subtitle);
        let playing = row(mtm, 12.0);
        playing.addArrangedSubview(&cover);
        playing.addArrangedSubview(&words);
        content.addArrangedSubview(&card(mtm, &playing, PAD));

        // Shown only when macOS has said no.
        let denied_title = line(mtm, 12.0, unsafe { NSFontWeightSemibold }, false);
        let fix = column(mtm, 6.0);
        fix.addArrangedSubview(&denied_title);
        fix.addArrangedSubview(&note(mtm, "Allow it under Privacy & Security › Automation, then re-check.", INNER - PAD * 2.0));
        fix.addArrangedSubview(&button(mtm, "Re-check Permissions", sel!(recheckPermissions:), target));
        let denied = card(mtm, &fix, PAD);
        content.addArrangedSubview(&denied);

        // Scene: every room as a picture of itself.
        let gallery = column(mtm, 8.0);
        gallery.addArrangedSubview(&heading(mtm, "Scene"));
        let all = presets::all();
        let mut scenes = Vec::new();
        for chunk in all.chunks(TILES_ACROSS) {
            let shelf = row(mtm, (INNER - TILES_ACROSS as f64 * (TILE.0 + RING * 2.0)) / (TILES_ACROSS as f64 - 1.0));
            for preset in chunk {
                // Until its picture is ready a room is the colour of its walls.
                let wall = preset.palette.wall.map(|v| (v * 255.0) as u8);
                let blank = picture(&Image::solid(2, 2, [wall[0], wall[1], wall[2], 255]), TILE);
                let choice = choice(mtm, preset.id, TILE, 7.0, Some(preset.name), sel!(sceneChosen:), target);
                choice.button.setImage(blank.as_deref());
                choice.button.setToolTip(Some(&ns(preset.tagline)));
                shelf.addArrangedSubview(&choice.view);
                scenes.push(choice);
            }
            gallery.addArrangedSubview(&shelf);
        }
        let tagline = note(mtm, "", INNER);
        gallery.addArrangedSubview(&tagline);
        let follows_clock = switch(mtm, TAG_FOLLOWS_CLOCK, target);
        let clock = column(mtm, 0.0);
        clock.addArrangedSubview(&option(
            mtm,
            "Follow the time of day",
            Some("Changes the room through the day and moves the sun with it."),
            &follows_clock,
        ));
        gallery.addArrangedSubview(&card(mtm, &clock, 0.0));
        gallery.setCustomSpacing_afterView(10.0, &tagline);
        content.addArrangedSubview(&gallery);

        // Record: the pressings, as the records they are.
        let records = column(mtm, 8.0);
        records.addArrangedSubview(&heading(mtm, "Record"));
        let pressing_row = row(mtm, 2.0);
        let pressing_name = line(mtm, 12.0, unsafe { NSFontWeightRegular }, true);
        let more = button(mtm, "Add Your Own…", sel!(openRecordsFolder:), target);
        more.setControlSize(NSControlSize::Small);
        more.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        more.setToolTip(Some(&ns("Drop a json in the Records folder to add a pressing of your own.")));
        let shelf = row(mtm, 10.0);
        shelf.addArrangedSubview(&pressing_row);
        shelf.addArrangedSubview(&pressing_name);
        shelf.addArrangedSubview(&spacer(mtm));
        shelf.addArrangedSubview(&more);
        shelf.widthAnchor().constraintEqualToConstant(INNER).setActive(true);
        records.addArrangedSubview(&shelf);
        content.addArrangedSubview(&records);

        // Options: one card, one switch a row.
        let spin_when_paused = switch(mtm, TAG_SPIN_WHEN_PAUSED, target);
        let show_track_info = switch(mtm, TAG_SHOW_TRACK_INFO, target);
        let show_lyrics = switch(mtm, TAG_SHOW_LYRICS, target);
        let lyrics_lookup = switch(mtm, TAG_LYRICS_LOOKUP, target);
        let lock_screen = switch(mtm, TAG_LOCK_SCREEN, target);
        let launch_at_login = switch(mtm, TAG_LAUNCH_AT_LOGIN, target);
        let rows = column(mtm, 0.0);
        let entries: [(&str, Option<&str>, &NSSwitch); 6] = [
            ("Keep spinning when paused", None, &spin_when_paused),
            ("Show track info", None, &show_track_info),
            ("Show lyrics", Some("Experimental. Read from your Music library, where a track has any."), &show_lyrics),
            ("Look lyrics up online", Some("Sends title, artist, album and length to lrclib.net. Nothing else."), &lyrics_lookup),
            ("Use the scene as the lock screen", Some("Changes your desktop picture, and restores it when turned off."), &lock_screen),
            ("Launch at login", None, &launch_at_login),
        ];
        for (i, (title, detail, control)) in entries.into_iter().enumerate() {
            if i > 0 {
                rows.addArrangedSubview(&rule(mtm));
            }
            rows.addArrangedSubview(&option(mtm, title, detail, control));
        }
        let options = column(mtm, 8.0);
        options.addArrangedSubview(&heading(mtm, "Options"));
        options.addArrangedSubview(&card(mtm, &rows, 0.0));
        content.addArrangedSubview(&options);

        // Footer
        let version = NSBundle::mainBundle()
            .objectForInfoDictionaryKey(&ns("CFBundleShortVersionString"))
            .and_then(|object| object.downcast::<NSString>().ok())
            .map(|version| version.to_string())
            .unwrap_or_else(|| "dev".to_string());
        let footer = line(mtm, 10.0, unsafe { NSFontWeightRegular }, true);
        footer.setTextColor(Some(&NSColor::tertiaryLabelColor()));
        footer.setAlignment(NSTextAlignment::Center);
        footer.setStringValue(&ns(&format!("Spindle {version}")));
        footer.widthAnchor().constraintEqualToConstant(INNER).setActive(true);
        content.addArrangedSubview(&footer);

        // The stack hangs from the top of a plain view and is as tall as its
        // contents, so its fitting size is all the window has to follow.
        let holder = NSView::new(mtm);
        holder.addSubview(&content);
        content.topAnchor().constraintEqualToAnchor(&holder.topAnchor()).setActive(true);
        content.leadingAnchor().constraintEqualToAnchor(&holder.leadingAnchor()).setActive(true);
        content.widthAnchor().constraintEqualToConstant(WIDTH).setActive(true);
        window.setContentView(Some(&holder));

        let settings = Settings {
            window,
            content,
            cover,
            cover_shown: RefCell::new(None),
            title,
            subtitle,
            status,
            denied,
            denied_title,
            scenes,
            tagline,
            follows_clock,
            pressing_row,
            pressing_name,
            pressings: RefCell::new(Vec::new()),
            pressings_from: RefCell::new(Vec::new()),
            spin_when_paused,
            show_track_info,
            show_lyrics,
            lyrics_lookup,
            lock_screen,
            launch_at_login,
        };
        // Pictures drawn on an earlier day are already on disk.
        for preset in &all {
            if let Some(path) = thumbs::path(preset).filter(|p| p.exists()) {
                settings.hang(preset.id, &path);
            }
        }
        settings
    }

    /// Put a finished picture of a scene in its place in the gallery.
    fn hang(&self, id: &str, path: &Path) {
        let Some(choice) = self.scenes.iter().find(|c| c.id == id) else { return };
        let Some(path) = path.to_str() else { return };
        if let Some(image) = NSImage::initWithContentsOfFile(NSImage::alloc(), &ns(path)) {
            image.setSize(NSSize::new(TILE.0, TILE.1));
            choice.button.setImage(Some(&image));
        }
    }

    /// Set every control from the preferences and `state`. Setting a
    /// control's value from code does not send its action, so none of this
    /// is mistaken for the user changing something.
    fn sync(&self, mtm: MainThreadMarker, state: &State, target: &Target) {
        match &state.playing {
            Some(playing) => {
                self.title.setStringValue(&ns(&playing.title));
                let credit: Vec<&str> =
                    [playing.artist.as_str(), playing.album.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
                self.subtitle.setStringValue(&ns(&credit.join(" · ")));
                let verb = if playing.is_playing { "PLAYING" } else { "PAUSED" };
                self.status.setStringValue(&ns(&format!("{verb} · {}", playing.source.display_name().to_uppercase())));
                let ink = if playing.is_playing { NSColor::controlAccentColor() } else { NSColor::secondaryLabelColor() };
                self.status.setTextColor(Some(&ink));
                self.status.setHidden(false);
            }
            None => {
                self.title.setStringValue(&ns("Nothing playing"));
                self.subtitle.setStringValue(&ns("Start a track in Music or Spotify"));
                self.status.setHidden(true);
            }
        }
        let same = match (&*self.cover_shown.borrow(), &state.cover) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.cover.setImage(state.cover.as_ref().and_then(|c| picture(c, (56.0, 56.0))).as_deref());
            *self.cover_shown.borrow_mut() = state.cover.clone();
        }

        match state.denied {
            Some(source) => {
                self.denied_title.setStringValue(&ns(&format!("Spindle cannot read {}", source.display_name())));
                self.denied.setHidden(false);
            }
            None => self.denied.setHidden(true),
        }

        // The ring goes round the room that is on screen. With the clock
        // driving that is the clock's choice, not the stored one.
        let all = presets::all();
        let stored = prefs::scene_id();
        let shown = if all.iter().any(|p| p.id == state.active_scene) { state.active_scene.as_str() } else { stored.as_str() };
        for choice in &self.scenes {
            choice.mark(choice.id == shown);
        }
        if let Some(preset) = all.iter().find(|p| p.id == shown) {
            self.tagline.setStringValue(&ns(&format!("{}: {}", preset.name, preset.tagline)));
        }
        set_on(&self.follows_clock, prefs::follows_clock());

        // Read from disk every time, so a pressing added while the window
        // is open turns up without a relaunch.
        let found = pressing::all();
        let from: Vec<(String, String)> = found.iter().map(|p| (p.id.clone(), p.name.clone())).collect();
        if *self.pressings_from.borrow() != from {
            let mut choices = self.pressings.borrow_mut();
            choices.drain(..).for_each(|old| old.view.removeFromSuperview());
            for p in &found {
                let choice = choice(mtm, &p.id, (SWATCH, SWATCH), SWATCH * 0.5, None, sel!(pressingChosen:), target);
                choice.button.setImage(picture(&record(p.color, p.translucent, 96), (SWATCH, SWATCH)).as_deref());
                choice.button.setToolTip(Some(&ns(&p.name)));
                self.pressing_row.addArrangedSubview(&choice.view);
                choices.push(choice);
            }
            *self.pressings_from.borrow_mut() = from;
        }
        let stored = prefs::pressing_id();
        let pressings = self.pressings.borrow();
        let chosen = if pressings.iter().any(|c| c.id == stored) { stored.as_str() } else { "black" };
        for choice in pressings.iter() {
            choice.mark(choice.id == chosen);
        }
        let name = self.pressings_from.borrow().iter().find(|(id, _)| id == chosen).map(|(_, name)| name.clone());
        self.pressing_name.setStringValue(&ns(&name.unwrap_or_default()));

        set_on(&self.spin_when_paused, prefs::spin_when_paused());
        set_on(&self.show_track_info, prefs::show_track_info());
        set_on(&self.show_lyrics, prefs::show_lyrics());
        set_on(&self.lyrics_lookup, prefs::lyrics_lookup());
        set_on(&self.lock_screen, prefs::lock_screen());
        set_on(&self.launch_at_login, prefs::launch_at_login());

        self.fit();
    }

    /// Make the window as tall as its contents, which changes when the
    /// permission warning comes and goes. The title bar stays where it is
    /// and the bottom edge moves.
    fn fit(&self) {
        self.content.layoutSubtreeIfNeeded();
        let wanted = self.content.fittingSize();
        let Some(holder) = self.window.contentView() else { return };
        let current = holder.frame().size;
        let (grow_x, grow_y) = (wanted.width - current.width, wanted.height - current.height);
        if grow_x.abs() < 0.5 && grow_y.abs() < 0.5 {
            return;
        }
        let mut frame = self.window.frame();
        frame.origin.y -= grow_y;
        frame.size.width += grow_x;
        frame.size.height += grow_y;
        self.window.setFrame_display(frame, true);
    }
}

// Pictures

/// An image for AppKit, shown at `points` whatever its pixels.
fn picture(image: &Image, points: (f64, f64)) -> Option<Retained<NSImage>> {
    let (w, h) = (image.w as isize, image.h as isize);
    if w == 0 || h == 0 || image.rgba.len() < (w * h * 4) as usize {
        return None;
    }
    // SAFETY: with no planes given AppKit allocates the pixels itself, and
    // exactly `w * h * 4` bytes of them are written below.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            w,
            h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            w * 4,
            32,
        )
    }?;
    let pixels = rep.bitmapData();
    if pixels.is_null() {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(image.rgba.as_ptr(), pixels, (w * h * 4) as usize) };
    let out = NSImage::initWithSize(NSImage::alloc(), NSSize::new(points.0, points.1));
    out.addRepresentation(&rep);
    Some(out)
}

/// A small record in a pressing's colour, seen from above.
fn record(colour: [f32; 3], translucent: bool, side: u32) -> Image {
    let mut rgba = Vec::with_capacity((side * side * 4) as usize);
    let half = side as f32 * 0.5;
    for y in 0..side {
        for x in 0..side {
            let (dx, dy) = ((x as f32 + 0.5 - half) / half, (y as f32 + 0.5 - half) / half);
            let r = (dx * dx + dy * dy).sqrt();
            // The disc, soft at its edge by a pixel.
            let cover = ((0.97 - r) * half).clamp(0.0, 1.0);
            // Light catches a record in two opposite wedges.
            let sweep = (dy.atan2(dx) * 2.0 + 0.9).cos().max(0.0).powi(6);
            let groove = 0.5 + 0.5 * (r * 95.0).sin();
            let mut c = colour.map(|v| v * (0.86 + 0.14 * groove) + sweep * (0.16 + 0.2 * v));
            if translucent {
                c = c.map(|v| v * 0.85 + 0.12);
            }
            if r < 0.36 {
                // The label, and the hole the spindle goes through.
                c = if r < 0.045 { [0.08; 3] } else { [0.93, 0.90, 0.83] };
            }
            // Premultiplied, as AppKit expects.
            rgba.extend(c.map(|v| (v.clamp(0.0, 1.0) * cover * 255.0) as u8));
            rgba.push((cover * 255.0) as u8);
        }
    }
    Image { w: side, h: side, rgba }
}

// Small builders, so the window above reads as a list of what is in it

fn ns(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

#[allow(deprecated)]
fn activate(mtm: MainThreadMarker) {
    // The newer `activate` only asks, and an accessory app that has just
    // been clicked in the menu bar is not always given the focus it asks for.
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Option<Sel>, key: &str, target: &Target) -> Retained<NSMenuItem> {
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &ns(title), action, &ns(key)) };
    if action.is_some() {
        unsafe { item.setTarget(Some(target)) };
    }
    item
}

/// A vertical stack with everything against its leading edge.
fn column(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let stack = NSStackView::new(mtm);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Vertical);
    stack.setAlignment(NSLayoutAttribute::Leading);
    stack.setSpacing(spacing);
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    stack
}

/// A horizontal stack with everything on one centre line.
fn row(mtm: MainThreadMarker, spacing: f64) -> Retained<NSStackView> {
    let stack = NSStackView::new(mtm);
    stack.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    stack.setAlignment(NSLayoutAttribute::CenterY);
    stack.setDistribution(NSStackViewDistribution::Fill);
    stack.setSpacing(spacing);
    stack.setTranslatesAutoresizingMaskIntoConstraints(false);
    stack
}

/// Takes up whatever room a row has left, pushing what follows to the end.
fn spacer(mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::new(mtm);
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    view.setContentHuggingPriority_forOrientation(1.0, NSLayoutConstraintOrientation::Horizontal);
    view
}

fn fix_size(view: &NSView, width: f64, height: f64) {
    view.setTranslatesAutoresizingMaskIntoConstraints(false);
    view.widthAnchor().constraintEqualToConstant(width).setActive(true);
    view.heightAnchor().constraintEqualToConstant(height).setActive(true);
}

fn round(view: &NSView, radius: f64) {
    view.setWantsLayer(true);
    if let Some(layer) = view.layer() {
        layer.setCornerRadius(radius);
        layer.setMasksToBounds(true);
    }
}

/// Fill `parent` with `child`, less `inset` on every side.
fn pin(child: &NSView, parent: &NSView, inset: f64) {
    child.setTranslatesAutoresizingMaskIntoConstraints(false);
    child.topAnchor().constraintEqualToAnchor_constant(&parent.topAnchor(), inset).setActive(true);
    child.leadingAnchor().constraintEqualToAnchor_constant(&parent.leadingAnchor(), inset).setActive(true);
    child.bottomAnchor().constraintEqualToAnchor_constant(&parent.bottomAnchor(), -inset).setActive(true);
    child.trailingAnchor().constraintEqualToAnchor_constant(&parent.trailingAnchor(), -inset).setActive(true);
}

/// A rounded rectangle that follows light and dark mode on its own.
fn plate(mtm: MainThreadMarker, radius: f64) -> Retained<NSBox> {
    let plate = NSBox::new(mtm);
    plate.setBoxType(NSBoxType::Custom);
    plate.setTitlePosition(NSTitlePosition::NoTitle);
    plate.setCornerRadius(radius);
    plate.setBorderWidth(0.0);
    plate.setFillColor(&NSColor::clearColor());
    plate
}

/// `content` on a quiet panel as wide as the window allows.
fn card(mtm: MainThreadMarker, content: &NSView, inset: f64) -> Retained<NSView> {
    let holder = NSView::new(mtm);
    holder.setTranslatesAutoresizingMaskIntoConstraints(false);
    let back = plate(mtm, 10.0);
    back.setFillColor(&NSColor::controlBackgroundColor());
    back.setBorderColor(&NSColor::separatorColor());
    back.setBorderWidth(1.0);
    holder.addSubview(&back);
    pin(&back, &holder, 0.0);
    holder.addSubview(content);
    pin(content, &holder, inset);
    holder.widthAnchor().constraintEqualToConstant(INNER).setActive(true);
    holder
}

/// A hairline between two rows of a card, inset like the text.
fn rule(mtm: MainThreadMarker) -> Retained<NSView> {
    let holder = NSView::new(mtm);
    holder.setTranslatesAutoresizingMaskIntoConstraints(false);
    let line = NSBox::new(mtm);
    line.setBoxType(NSBoxType::Separator);
    line.setTranslatesAutoresizingMaskIntoConstraints(false);
    holder.addSubview(&line);
    line.leadingAnchor().constraintEqualToAnchor_constant(&holder.leadingAnchor(), PAD).setActive(true);
    line.trailingAnchor().constraintEqualToAnchor(&holder.trailingAnchor()).setActive(true);
    line.centerYAnchor().constraintEqualToAnchor(&holder.centerYAnchor()).setActive(true);
    holder.heightAnchor().constraintEqualToConstant(1.0).setActive(true);
    holder.widthAnchor().constraintEqualToConstant(INNER).setActive(true);
    holder
}

/// One setting: what it is, a line on what it costs if it costs anything,
/// and the switch.
fn option(mtm: MainThreadMarker, title: &str, detail: Option<&str>, control: &NSSwitch) -> Retained<NSStackView> {
    let words = column(mtm, 2.0);
    let name = line(mtm, 13.0, unsafe { NSFontWeightRegular }, false);
    name.setStringValue(&ns(title));
    words.addArrangedSubview(&name);
    if let Some(detail) = detail {
        // One line, never wrapped: a row's height is then known before
        // the window is laid out, and every row keeps the same margins.
        let small = line(mtm, NSFont::smallSystemFontSize(), unsafe { NSFontWeightRegular }, true);
        small.setStringValue(&ns(detail));
        words.addArrangedSubview(&small);
    }
    let line = row(mtm, 10.0);
    line.setEdgeInsets(NSEdgeInsets { top: 9.0, left: PAD, bottom: 9.0, right: PAD });
    line.addArrangedSubview(&words);
    line.addArrangedSubview(&spacer(mtm));
    line.addArrangedSubview(control);
    line.widthAnchor().constraintEqualToConstant(INNER).setActive(true);
    line
}

fn heading(mtm: MainThreadMarker, text: &str) -> Retained<NSTextField> {
    let label = line(mtm, 12.0, unsafe { NSFontWeightSemibold }, true);
    label.setStringValue(&ns(text));
    label
}

/// A picture that reports `action` when clicked, with a ring to mark it and
/// perhaps a caption under it.
fn choice(
    mtm: MainThreadMarker,
    id: &str,
    size: (f64, f64),
    radius: f64,
    caption: Option<&str>,
    action: Sel,
    target: &Target,
) -> Choice {
    let button = NSButton::new(mtm);
    button.setButtonType(NSButtonType::MomentaryChange);
    button.setBordered(false);
    button.setTitle(&ns(""));
    button.setImagePosition(NSCellImagePosition::ImageOnly);
    button.setImageScaling(NSImageScaling::ScaleAxesIndependently);
    unsafe {
        button.setTarget(Some(target));
        button.setAction(Some(action));
    }
    set_identifier(&button, id);
    round(&button, radius);
    fix_size(&button, size.0, size.1);
    let ring = plate(mtm, radius + RING);
    ring.setBorderColor(&NSColor::controlAccentColor());
    let caption = caption.map(|text| {
        let label = line(mtm, 11.0, unsafe { NSFontWeightRegular }, true);
        label.setStringValue(&ns(text));
        label.setAlignment(NSTextAlignment::Center);
        label
    });
    let frame = NSView::new(mtm);
    fix_size(&frame, size.0 + RING * 2.0, size.1 + RING * 2.0);
    frame.addSubview(&ring);
    pin(&ring, &frame, 0.0);
    frame.addSubview(&button);
    pin(&button, &frame, RING);
    let view = match &caption {
        Some(caption) => {
            let stack = column(mtm, 1.0);
            stack.setAlignment(NSLayoutAttribute::CenterX);
            stack.addArrangedSubview(&frame);
            stack.addArrangedSubview(caption);
            Retained::into_super(stack)
        }
        None => frame,
    };
    Choice { id: id.to_string(), view, ring, button, caption }
}

/// One line of text that truncates rather than widening the window, since
/// track titles can be any length.
fn line(mtm: MainThreadMarker, size: f64, weight: f64, secondary: bool) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&ns(""), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    if secondary {
        label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    }
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.widthAnchor().constraintLessThanOrEqualToConstant(INNER - PAD * 2.0 - 68.0).setActive(true);
    label
}

/// Small grey text that wraps within `width`.
fn note(mtm: MainThreadMarker, text: &str, width: f64) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&ns(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
    label.setTextColor(Some(&NSColor::secondaryLabelColor()));
    label.setSelectable(false);
    label.setPreferredMaxLayoutWidth(width);
    label.widthAnchor().constraintLessThanOrEqualToConstant(width).setActive(true);
    label
}

fn switch(mtm: MainThreadMarker, tag: isize, target: &Target) -> Retained<NSSwitch> {
    let control = NSSwitch::new(mtm);
    control.setControlSize(NSControlSize::Small);
    control.setTag(tag);
    unsafe {
        control.setTarget(Some(target));
        control.setAction(Some(sel!(toggle:)));
    }
    control
}

fn set_on(control: &NSSwitch, on: bool) {
    control.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
}

fn button(mtm: MainThreadMarker, title: &str, action: Sel, target: &Target) -> Retained<NSButton> {
    unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) }
}

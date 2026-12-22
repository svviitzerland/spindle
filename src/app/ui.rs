//! The only things you can click: the menu-bar item, the settings window
//! and the alert that explains a refused permission.
//!
//! Spindle has no main window, because the wallpaper is the app. Nothing in
//! here changes a setting. Every click is reported as an `Action` and the
//! controls are then redrawn from what the preferences actually say, so a
//! control can never drift from the thing it claims to show.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSBackingStoreType, NSButton, NSColor, NSControlSize,
    NSControlStateValueOff, NSControlStateValueOn, NSFont, NSFontWeightMedium, NSFontWeightRegular,
    NSFontWeightSemibold, NSImage, NSLayoutAttribute, NSLineBreakMode, NSMenu, NSMenuItem, NSPopUpButton, NSStackView,
    NSStatusBar, NSStatusItem, NSTextField, NSUserInterfaceLayoutOrientation, NSVariableStatusItemLength, NSView,
    NSWindow, NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSBundle, NSEdgeInsets, NSPoint, NSRect, NSSize, NSString, NSURL};

use super::nowplaying::{NowPlaying, Source};
use super::prefs;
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
    /// Set when macOS has refused Apple Events for a source.
    pub denied: Option<Source>,
}

const WIDTH: f64 = 460.0;
const INSET: f64 = 20.0;
/// The room left for text between the insets.
const INNER: f64 = WIDTH - INSET * 2.0;
/// How far a note sits in from its checkbox, to line up with the title.
const NOTE_INDENT: f64 = 22.0;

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
        fn scene_chosen(&self, sender: &NSPopUpButton) {
            if let Some(id) = sender.selectedItem().and_then(|item| represented_id(&item)) {
                self.send(Action::SelectScene(id));
            }
        }

        #[unsafe(method(pressingChosen:))]
        fn pressing_chosen(&self, sender: &NSPopUpButton) {
            if let Some(id) = sender.selectedItem().and_then(|item| represented_id(&item)) {
                self.send(Action::SetPressing(id));
            }
        }

        #[unsafe(method(toggle:))]
        fn toggle(&self, sender: &NSButton) {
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

/// The scene or pressing id a menu item stands for.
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
}

impl Ui {
    pub fn new(mtm: MainThreadMarker, on_action: fn(Action)) -> Ui {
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
            state: RefCell::new(State { active_scene: prefs::active_scene_id(), playing: None, denied: None }),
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
                settings.sync(self.mtm, state);
            }
        }
    }

    /// Bring the settings window forward, making it the first time.
    pub fn show_settings(&self) {
        let mut slot = self.settings.borrow_mut();
        let fresh = slot.is_none();
        let settings = slot.get_or_insert_with(|| Settings::build(self.mtm, &self.target));
        settings.sync(self.mtm, &self.state.borrow());
        if fresh {
            settings.window.center();
        }
        // The app is an accessory, so it has to ask for focus explicitly.
        activate(self.mtm);
        settings.window.makeKeyAndOrderFront(None);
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

struct Settings {
    window: Retained<NSWindow>,
    /// Everything in the window. Its fitting height is the window's height.
    content: Retained<NSStackView>,
    title: Retained<NSTextField>,
    subtitle: Retained<NSTextField>,
    status: Retained<NSTextField>,
    denied: Retained<NSStackView>,
    denied_title: Retained<NSTextField>,
    scene: Retained<NSPopUpButton>,
    tagline: Retained<NSTextField>,
    follows_clock: Retained<NSButton>,
    pressing: Retained<NSPopUpButton>,
    /// The id and name behind each entry of the pressing menu, to tell when
    /// a json has been dropped in the Records folder and it needs redoing.
    pressings: RefCell<Vec<(String, String)>>,
    spin_when_paused: Retained<NSButton>,
    show_track_info: Retained<NSButton>,
    show_lyrics: Retained<NSButton>,
    lyrics_lookup: Retained<NSButton>,
    lock_screen: Retained<NSButton>,
    launch_at_login: Retained<NSButton>,
}

impl Settings {
    fn build(mtm: MainThreadMarker, target: &Target) -> Settings {
        let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, 480.0));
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

        let content = column(mtm, 18.0);
        content.setEdgeInsets(NSEdgeInsets { top: INSET, left: INSET, bottom: INSET, right: INSET });

        // Now playing
        let playing = section(mtm, "Now playing");
        let title = line(mtm, 13.0, unsafe { NSFontWeightSemibold }, false);
        let subtitle = line(mtm, 12.0, unsafe { NSFontWeightRegular }, true);
        let status = line(mtm, 10.0, unsafe { NSFontWeightMedium }, true);
        playing.addArrangedSubview(&title);
        playing.addArrangedSubview(&subtitle);
        playing.addArrangedSubview(&status);

        let denied = column(mtm, 6.0);
        let denied_title = line(mtm, 12.0, unsafe { NSFontWeightSemibold }, false);
        denied.addArrangedSubview(&denied_title);
        denied.addArrangedSubview(&note(mtm, "Allow it under Privacy & Security › Automation, then re-check.", INNER));
        denied.addArrangedSubview(&button(mtm, "Re-check Permissions", sel!(recheckPermissions:), target));
        playing.addArrangedSubview(&denied);
        playing.setCustomSpacing_afterView(10.0, &status);
        content.addArrangedSubview(&playing);

        // Scene
        let scenes = section(mtm, "Scene");
        let scene = popup(mtm, sel!(sceneChosen:), target);
        for preset in presets::all() {
            add_choice(mtm, &scene, preset.name, preset.id);
        }
        let tagline = note(mtm, "", INNER);
        let follows_clock = checkbox(mtm, "Follow the time of day", TAG_FOLLOWS_CLOCK, target);
        follows_clock.setToolTip(Some(&ns("Changes the room through the day and moves the sun with it.")));
        scenes.addArrangedSubview(&scene);
        scenes.addArrangedSubview(&tagline);
        scenes.addArrangedSubview(&follows_clock);
        content.addArrangedSubview(&scenes);

        // Pressing
        let pressings = section(mtm, "Pressing");
        let pressing = popup(mtm, sel!(pressingChosen:), target);
        let records = button(mtm, "Open Records Folder…", sel!(openRecordsFolder:), target);
        records.setControlSize(NSControlSize::Small);
        records.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        records.setToolTip(Some(&ns("Drop a json in the Records folder to add a pressing of your own.")));
        let row = NSStackView::new(mtm);
        row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
        row.setSpacing(10.0);
        row.addArrangedSubview(&pressing);
        row.addArrangedSubview(&records);
        pressings.addArrangedSubview(&row);
        content.addArrangedSubview(&pressings);

        // Options
        let options = section(mtm, "Options");
        let spin_when_paused = checkbox(mtm, "Keep spinning when paused", TAG_SPIN_WHEN_PAUSED, target);
        let show_track_info = checkbox(mtm, "Show track info", TAG_SHOW_TRACK_INFO, target);
        let show_lyrics = checkbox(mtm, "Show lyrics (experimental)", TAG_SHOW_LYRICS, target);
        show_lyrics.setToolTip(Some(&ns(
            "From your Music library, if a track has any stored. Coverage and timing vary by track.",
        )));
        let lyrics_lookup = checkbox(mtm, "Look lyrics up online", TAG_LYRICS_LOOKUP, target);
        let lock_screen = checkbox(mtm, "Use the scene as the lock screen background", TAG_LOCK_SCREEN, target);
        let launch_at_login = checkbox(mtm, "Launch at login", TAG_LAUNCH_AT_LOGIN, target);
        options.addArrangedSubview(&spin_when_paused);
        options.addArrangedSubview(&show_track_info);
        options.addArrangedSubview(&show_lyrics);
        options.addArrangedSubview(&lyrics_lookup);
        options.addArrangedSubview(&indented(
            mtm,
            "This sends the track name, artist, album and length to lrclib.net. It is the only thing Spindle sends \
             anywhere.",
        ));
        options.addArrangedSubview(&lock_screen);
        options.addArrangedSubview(&indented(
            mtm,
            "This changes your desktop picture. The previous one is restored when you turn it off.",
        ));
        options.addArrangedSubview(&launch_at_login);
        content.addArrangedSubview(&options);

        // Footer
        let version = NSBundle::mainBundle()
            .objectForInfoDictionaryKey(&ns("CFBundleShortVersionString"))
            .and_then(|object| object.downcast::<NSString>().ok())
            .map(|version| version.to_string())
            .unwrap_or_else(|| "dev".to_string());
        let footer = line(mtm, 10.0, unsafe { NSFontWeightRegular }, true);
        footer.setStringValue(&ns(&format!("Spindle {version}")));
        content.addArrangedSubview(&footer);

        // The stack hangs from the top of a plain view and is as tall as its
        // contents, so its fitting size is all the window has to follow.
        let holder = NSView::new(mtm);
        holder.addSubview(&content);
        content.topAnchor().constraintEqualToAnchor(&holder.topAnchor()).setActive(true);
        content.leadingAnchor().constraintEqualToAnchor(&holder.leadingAnchor()).setActive(true);
        content.widthAnchor().constraintEqualToConstant(WIDTH).setActive(true);
        window.setContentView(Some(&holder));

        Settings {
            window,
            content,
            title,
            subtitle,
            status,
            denied,
            denied_title,
            scene,
            tagline,
            follows_clock,
            pressing,
            pressings: RefCell::new(Vec::new()),
            spin_when_paused,
            show_track_info,
            show_lyrics,
            lyrics_lookup,
            lock_screen,
            launch_at_login,
        }
    }

    /// Set every control from the preferences and `state`. Setting a
    /// control's value from code does not send its action, so none of this
    /// is mistaken for the user changing something.
    fn sync(&self, mtm: MainThreadMarker, state: &State) {
        match &state.playing {
            Some(playing) => {
                self.title.setStringValue(&ns(&playing.title));
                let credit: Vec<&str> =
                    [playing.artist.as_str(), playing.album.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
                self.subtitle.setStringValue(&ns(&credit.join(" · ")));
                let verb = if playing.is_playing { "PLAYING" } else { "PAUSED" };
                self.status.setStringValue(&ns(&format!("{verb} · {}", playing.source.display_name().to_uppercase())));
                self.status.setHidden(false);
            }
            None => {
                self.title.setStringValue(&ns("Nothing playing"));
                self.subtitle.setStringValue(&ns("Start a track in Music or Spotify"));
                self.status.setHidden(true);
            }
        }

        match state.denied {
            Some(source) => {
                self.denied_title.setStringValue(&ns(&format!("Spindle cannot read {}", source.display_name())));
                self.denied.setHidden(false);
            }
            None => self.denied.setHidden(true),
        }

        // The menu shows the room that is on screen. With the clock driving
        // that is the clock's choice, not the stored one.
        let all = presets::all();
        let shown = all
            .iter()
            .position(|preset| preset.id == state.active_scene)
            .or_else(|| all.iter().position(|preset| preset.id == prefs::scene_id()));
        if let Some(index) = shown {
            self.scene.selectItemAtIndex(index as isize);
            self.tagline.setStringValue(&ns(all[index].tagline));
        }
        set_checked(&self.follows_clock, prefs::follows_clock());

        // Read from disk every time, so a pressing added while the window
        // is open turns up without a relaunch.
        let found: Vec<(String, String)> = pressing::all().into_iter().map(|p| (p.id, p.name)).collect();
        if *self.pressings.borrow() != found {
            self.pressing.removeAllItems();
            for (id, name) in &found {
                add_choice(mtm, &self.pressing, name, id);
            }
            *self.pressings.borrow_mut() = found;
        }
        let chosen = prefs::pressing_id();
        let pressings = self.pressings.borrow();
        let index = pressings
            .iter()
            .position(|(id, _)| *id == chosen)
            .or_else(|| pressings.iter().position(|(id, _)| id == "black"));
        if let Some(index) = index {
            self.pressing.selectItemAtIndex(index as isize);
        }

        set_checked(&self.spin_when_paused, prefs::spin_when_paused());
        set_checked(&self.show_track_info, prefs::show_track_info());
        set_checked(&self.show_lyrics, prefs::show_lyrics());
        set_checked(&self.lyrics_lookup, prefs::lyrics_lookup());
        set_checked(&self.lock_screen, prefs::lock_screen());
        set_checked(&self.launch_at_login, prefs::launch_at_login());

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

/// A column that opens with a small grey heading.
fn section(mtm: MainThreadMarker, heading: &str) -> Retained<NSStackView> {
    let stack = column(mtm, 6.0);
    let label = line(mtm, NSFont::smallSystemFontSize(), unsafe { NSFontWeightSemibold }, true);
    label.setStringValue(&ns(heading));
    stack.addArrangedSubview(&label);
    stack.setCustomSpacing_afterView(8.0, &label);
    stack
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
    label.widthAnchor().constraintLessThanOrEqualToConstant(INNER).setActive(true);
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

/// A note that belongs to the checkbox above it.
fn indented(mtm: MainThreadMarker, text: &str) -> Retained<NSStackView> {
    let row = NSStackView::new(mtm);
    row.setOrientation(NSUserInterfaceLayoutOrientation::Horizontal);
    row.setEdgeInsets(NSEdgeInsets { top: 0.0, left: NOTE_INDENT, bottom: 2.0, right: 0.0 });
    row.addArrangedSubview(&note(mtm, text, INNER - NOTE_INDENT));
    row
}

fn checkbox(mtm: MainThreadMarker, title: &str, tag: isize, target: &Target) -> Retained<NSButton> {
    let button = unsafe { NSButton::checkboxWithTitle_target_action(&ns(title), Some(target), Some(sel!(toggle:)), mtm) };
    button.setTag(tag);
    button
}

fn set_checked(button: &NSButton, on: bool) {
    button.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
}

fn button(mtm: MainThreadMarker, title: &str, action: Sel, target: &Target) -> Retained<NSButton> {
    unsafe { NSButton::buttonWithTitle_target_action(&ns(title), Some(target), Some(action), mtm) }
}

fn popup(mtm: MainThreadMarker, action: Sel, target: &Target) -> Retained<NSPopUpButton> {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0));
    let popup = NSPopUpButton::initWithFrame_pullsDown(mtm.alloc(), frame, false);
    unsafe {
        popup.setTarget(Some(target));
        popup.setAction(Some(action));
    }
    popup
}

/// Add an entry that stands for `id`. Added through the menu, because the
/// pop-up's own method silently removes any earlier entry with the same
/// title, and two pressings are allowed to share a name.
fn add_choice(mtm: MainThreadMarker, popup: &NSPopUpButton, title: &str, id: &str) {
    let Some(menu) = popup.menu() else { return };
    let item = unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(mtm.alloc(), &ns(title), None, &ns("")) };
    unsafe { item.setRepresentedObject(Some(&ns(id))) };
    menu.addItem(&item);
}

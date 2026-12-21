//! Puts the current scene on the lock screen, as far as macOS allows.
//!
//! No third-party app can draw on the lock screen. It belongs to the login
//! window, in a different session, and its image is protected by System
//! Integrity Protection. The one lever that exists is this: while you are
//! still logged in, macOS uses your desktop picture as the lock screen
//! background. So a still of the scene is rendered elsewhere and set as the
//! desktop picture here.
//!
//! You never see that picture while you are working, because the wallpaper
//! window covers it. You see it when the screen locks.
//!
//! This changes a system setting, so it is off by default, and the previous
//! wallpaper is remembered and put back when it is turned off.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::{
    NSImageScaling, NSScreen, NSWorkspace, NSWorkspaceDesktopImageAllowClippingKey, NSWorkspaceDesktopImageScalingKey,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use super::prefs;
use crate::log;
use crate::scene::pressing;

pub struct Display {
    /// The screen number as a decimal string, which is stable across
    /// relaunches where a screen object is not. "main" if it has none.
    pub id: String,
    /// Native resolution: the frame in points times the backing scale.
    pub pixels: (u32, u32),
}

pub fn displays(mtm: MainThreadMarker) -> Vec<Display> {
    NSScreen::screens(mtm)
        .iter()
        .map(|screen| {
            let frame = screen.frame();
            let scale = screen.backingScaleFactor();
            Display {
                id: display_id(&screen),
                pixels: (
                    (frame.size.width * scale).round().max(1.0) as u32,
                    (frame.size.height * scale).round().max(1.0) as u32,
                ),
            }
        })
        .collect()
}

/// Where the rendered stills are kept.
pub fn directory() -> Option<PathBuf> {
    pressing::support_dir("LockScreen")
}

/// Set `files` (display id to png) as the desktop picture of the matching
/// screens, then delete every other render.
///
/// The screens are read here rather than passed in, because one may have
/// been unplugged while a 5K frame was rendering.
pub fn apply(mtm: MainThreadMarker, files: &[(String, PathBuf)]) {
    remember_current(mtm);

    let workspace = NSWorkspace::sharedWorkspace();
    let scaling = NSNumber::new_usize(NSImageScaling::ScaleProportionallyUpOrDown.0);
    let clipping = NSNumber::new_bool(true);
    let (scaling, clipping): (&AnyObject, &AnyObject) = (&scaling, &clipping);
    let options: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::from_slices(
        unsafe { &[NSWorkspaceDesktopImageScalingKey, NSWorkspaceDesktopImageAllowClippingKey] },
        &[scaling, clipping],
    );

    for screen in NSScreen::screens(mtm).iter() {
        let id = display_id(&screen);
        let Some((_, path)) = files.iter().find(|(display, _)| *display == id) else { continue };
        let Some(url) = file_url(path) else { continue };
        if let Err(error) = unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) } {
            log::warn(&format!("could not set wallpaper: {}", error.localizedDescription()));
        }
    }

    let keep: Vec<&Path> = files.iter().map(|(_, path)| path.as_path()).collect();
    prune(&keep);
}

/// Put back whatever the wallpaper was before Spindle touched it, forget
/// it, and delete the renders.
pub fn restore(mtm: MainThreadMarker) {
    let Some(saved) = prefs::previous_wallpapers() else { return };

    let workspace = NSWorkspace::sharedWorkspace();
    let options: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::new();
    for screen in NSScreen::screens(mtm).iter() {
        let id = display_id(&screen);
        let Some((_, path)) = saved.iter().find(|(display, _)| *display == id) else { continue };
        let path = Path::new(path);
        if !path.exists() {
            continue;
        }
        let Some(url) = file_url(path) else { continue };
        if let Err(error) = unsafe { workspace.setDesktopImageURL_forScreen_options_error(&url, &screen, &options) } {
            log::warn(&format!("could not restore wallpaper: {}", error.localizedDescription()));
        }
    }

    prefs::clear_previous_wallpapers();
    prune(&[]);
}

/// Recorded once, the first time this is switched on. Recording again later
/// would capture Spindle's own render and make restore a no-op.
fn remember_current(mtm: MainThreadMarker) {
    if prefs::previous_wallpapers().is_some() {
        return;
    }
    let workspace = NSWorkspace::sharedWorkspace();
    let mut saved = Vec::new();
    for screen in NSScreen::screens(mtm).iter() {
        let Some(url) = workspace.desktopImageURLForScreen(&screen) else { continue };
        let Some(path) = url.path() else { continue };
        saved.push((display_id(&screen), path.to_string()));
    }
    prefs::set_previous_wallpapers(&saved);
}

/// Delete every png in the render directory except the ones named. Renders
/// get a fresh name each time, because macOS caches the wallpaper by path
/// and overwriting one in place does not always take effect, so without
/// this they would pile up.
fn prune(keep: &[&Path]) {
    let Some(directory) = directory() else { return };
    let Ok(entries) = std::fs::read_dir(&directory) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        if keep.iter().any(|kept| kept.file_name() == path.file_name()) {
            continue;
        }
        let _ = std::fs::remove_file(&path);
    }
}

fn display_id(screen: &NSScreen) -> String {
    let number = screen
        .deviceDescription()
        .objectForKey(&NSString::from_str("NSScreenNumber"))
        .and_then(|object| object.downcast::<NSNumber>().ok());
    match number {
        Some(number) => number.as_u32().to_string(),
        None => "main".to_string(),
    }
}

fn file_url(path: &Path) -> Option<Retained<NSURL>> {
    Some(NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?)))
}

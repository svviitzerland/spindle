//! Everything the user can change, persisted in the standard user defaults.
//!
//! Deliberately small. A wallpaper that needs a settings manual is a
//! wallpaper nobody leaves running, so anything with one obviously right
//! answer is a constant somewhere else rather than a key in here.
//!
//! The keys are the ones earlier versions wrote, so settings carry over.

#![allow(dead_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::msg_send;
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString, NSUserDefaults};

use crate::log;
use crate::scene::time;

const SCENE: &str = "scene";
const PRESSING: &str = "pressing";
const FOLLOWS_CLOCK: &str = "followsClock";
const SPIN_WHEN_PAUSED: &str = "spinWhenPaused";
const SHOW_TRACK_INFO: &str = "showTrackInfo";
const SHOW_LYRICS: &str = "showLyrics";
const LYRICS_LOOKUP: &str = "lyricsLookup";
const LOCK_SCREEN: &str = "lockScreenBackground";
const LYRICS_ENDPOINT: &str = "lyricsEndpoint";
const PREVIOUS_WALLPAPER: &str = "lockScreenPreviousWallpaper";

fn defaults() -> Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}

fn string(key: &str, fallback: &str) -> String {
    match defaults().stringForKey(&NSString::from_str(key)) {
        Some(value) => value.to_string(),
        None => fallback.to_string(),
    }
}

fn set_string(key: &str, value: &str) {
    let value = NSString::from_str(value);
    unsafe { defaults().setObject_forKey(Some(&value), &NSString::from_str(key)) };
}

/// `boolForKey` cannot tell "never set" from "set to false", which matters
/// for anything that defaults to on, so the object is looked at instead.
fn flag(key: &str, fallback: bool) -> bool {
    let Some(object) = defaults().objectForKey(&NSString::from_str(key)) else { return fallback };
    match object.downcast::<NSNumber>() {
        Ok(number) => number.as_bool(),
        Err(_) => fallback,
    }
}

fn set_flag(key: &str, value: bool) {
    defaults().setBool_forKey(value, &NSString::from_str(key));
}

pub fn scene_id() -> String {
    string(SCENE, "daylight")
}

pub fn set_scene_id(id: &str) {
    set_string(SCENE, id);
}

/// Which record is on the platter. Kept as an id and resolved every time,
/// so a json dropped in the Records folder is picked up.
pub fn pressing_id() -> String {
    string(PRESSING, "black")
}

pub fn set_pressing_id(id: &str) {
    set_string(PRESSING, id);
}

/// Let the hour choose the room, and move the sun through the day.
pub fn follows_clock() -> bool {
    flag(FOLLOWS_CLOCK, false)
}

pub fn set_follows_clock(v: bool) {
    set_flag(FOLLOWS_CLOCK, v);
}

/// Keep the platter turning even when playback is paused.
pub fn spin_when_paused() -> bool {
    flag(SPIN_WHEN_PAUSED, false)
}

pub fn set_spin_when_paused(v: bool) {
    set_flag(SPIN_WHEN_PAUSED, v);
}

pub fn show_track_info() -> bool {
    flag(SHOW_TRACK_INFO, true)
}

pub fn set_show_track_info(v: bool) {
    set_flag(SHOW_TRACK_INFO, v);
}

pub fn show_lyrics() -> bool {
    flag(SHOW_LYRICS, false)
}

pub fn set_show_lyrics(v: bool) {
    set_flag(SHOW_LYRICS, v);
}

/// Look lyrics up by name when the music app has none.
///
/// Off by default, and the only thing in Spindle that sends anything
/// anywhere: the title, artist, album and length go to a lyrics database.
pub fn lyrics_lookup() -> bool {
    flag(LYRICS_LOOKUP, false)
}

pub fn set_lyrics_lookup(v: bool) {
    set_flag(LYRICS_LOOKUP, v);
}

/// Put a still of the scene on the lock screen, by way of the desktop
/// picture. Off by default: it changes a system setting.
pub fn lock_screen() -> bool {
    flag(LOCK_SCREEN, false)
}

pub fn set_lock_screen(v: bool) {
    set_flag(LOCK_SCREEN, v);
}

/// Where lyrics are looked up. The database is open source and can be
/// self-hosted, so the address is a default rather than burned in. There is
/// no control for it; `defaults write` is the way to point it elsewhere.
pub fn lyrics_endpoint() -> String {
    string(LYRICS_ENDPOINT, "https://lrclib.net/api/get")
}

/// The scene that should be on screen now: the clock's choice when it is
/// driving, the stored one otherwise.
pub fn active_scene_id() -> String {
    if follows_clock() {
        time::scene_id(time::hour_now()).to_string()
    } else {
        scene_id()
    }
}

// Launch at login

// Nothing is called from this framework by name, only through the runtime,
// so the link has to be asked for or the class would not be there to find.
#[link(name = "ServiceManagement", kind = "framework")]
extern "C" {}

/// `SMAppServiceStatusEnabled`.
const SERVICE_ENABLED: isize = 1;

fn login_service() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"SMAppService")?;
    unsafe { msg_send![class, mainAppService] }
}

/// Backed by the login-item service rather than a stored flag, so the
/// checkbox always reflects what macOS actually believes.
pub fn launch_at_login() -> bool {
    let Some(service) = login_service() else { return false };
    let status: isize = unsafe { msg_send![&*service, status] };
    status == SERVICE_ENABLED
}

/// Fails outside an app bundle, which is every run from `cargo`, so a
/// refusal is reported and otherwise ignored.
pub fn set_launch_at_login(v: bool) {
    let Some(service) = login_service() else {
        log::warn("launch at login: the login item service is unavailable");
        return;
    };
    let mut error: Option<Retained<NSError>> = None;
    let done: bool = unsafe {
        if v {
            msg_send![&*service, registerAndReturnError: &mut error]
        } else {
            msg_send![&*service, unregisterAndReturnError: &mut error]
        }
    };
    if !done {
        let reason = error.map(|e| e.localizedDescription().to_string()).unwrap_or_else(|| "unknown".to_string());
        log::warn(&format!("launch at login ({v}) failed: {reason}"));
    }
}

// The wallpaper each display had before the lock screen option replaced it

/// Display id to file path. `None` means nothing has been recorded, which
/// is not the same as having recorded that there was nothing.
pub fn previous_wallpapers() -> Option<Vec<(String, String)>> {
    let saved = defaults().dictionaryForKey(&NSString::from_str(PREVIOUS_WALLPAPER))?;
    let mut pairs = Vec::new();
    for key in saved.allKeys().iter() {
        let Some(value) = saved.objectForKey(&key) else { continue };
        if let Ok(path) = value.downcast::<NSString>() {
            pairs.push((key.to_string(), path.to_string()));
        }
    }
    Some(pairs)
}

pub fn set_previous_wallpapers(v: &[(String, String)]) {
    let keys: Vec<Retained<NSString>> = v.iter().map(|(id, _)| NSString::from_str(id)).collect();
    let paths: Vec<Retained<NSString>> = v.iter().map(|(_, path)| NSString::from_str(path)).collect();
    let keys: Vec<&NSString> = keys.iter().map(|k| &**k).collect();
    let paths: Vec<&NSString> = paths.iter().map(|p| &**p).collect();
    let saved = NSDictionary::from_slices(&keys, &paths);
    unsafe { defaults().setObject_forKey(Some(&saved), &NSString::from_str(PREVIOUS_WALLPAPER)) };
}

pub fn clear_previous_wallpapers() {
    defaults().removeObjectForKey(&NSString::from_str(PREVIOUS_WALLPAPER));
}

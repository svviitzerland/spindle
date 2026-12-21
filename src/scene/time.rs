//! Lets the desktop follow the clock.
//!
//! Two things happen. The room changes through the day, because a white
//! gallery at midnight is as wrong as a lamplit corner at ten in the
//! morning. And within a daylit room the sun itself moves: it climbs, it
//! cools toward noon, and it drops and reddens again toward evening.
//!
//! The sun model is a shape, not an ephemeris. It takes no account of
//! latitude or season, which would be a lot of arithmetic for a wallpaper.

use super::{mats, presets, Preset};

/// Which room suits this hour. Wraps at midnight.
const SCHEDULE: [(f32, &str); 8] = [
    (0.0, "lamplight"),
    (6.0, "daylight"),
    (9.0, "conservatory"),
    (11.0, "gallery"),
    (14.0, "sage"),
    (17.0, "clay"),
    (19.0, "dusk"),
    (21.0, "lamplight"),
];

/// Local time as hours, so 13:30 is 13.5.
pub fn hour_now() -> f32 {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm.tm_hour as f32 + tm.tm_min as f32 / 60.0
    }
}

pub fn scene_id(hour: f32) -> &'static str {
    SCHEDULE.iter().rev().find(|(from, _)| hour >= *from).map(|(_, id)| *id).unwrap_or("lamplight")
}

/// 0 at the horizon, 1 at the top of the arc. Zero all night.
pub fn sun_height(hour: f32) -> f32 {
    let (rise, set) = (6.0, 20.0);
    if hour <= rise || hour >= set {
        return 0.0;
    }
    (std::f32::consts::PI * (hour - rise) / (set - rise)).sin()
}

/// The scene for this hour, with its sun placed for the hour.
///
/// The hour is rounded to the half, so the room is rebuilt at most twice an
/// hour and a picture made at 9:10 can be reused at 9:25.
pub fn scene(hour: f32) -> Preset {
    let hour = (hour * 2.0).round() / 2.0;
    adjusted(presets::get(scene_id(hour)), hour)
}

/// Move and recolour a preset's sun for the time of day. A lamp does not
/// care what hour it is, so rooms without a sun come back as written.
pub fn adjusted(mut preset: Preset, hour: f32) -> Preset {
    let height = sun_height(hour);
    let Some(sun) = preset.light.sun.as_mut() else { return preset };
    if height <= 0.0 {
        return preset;
    }
    // Low sun comes in almost level; high sun comes down steeply. The
    // preset's own direction is the mid-morning case.
    sun.from.y *= 0.40 + height * 0.95;
    let low = [1.0, 0.70, 0.42];
    let high = [1.0, 0.975, 0.935];
    sun.color = mats::mix(sun.color, mats::mix(low, high, height.powf(0.55)), 0.65);
    // A low sun is a weaker sun.
    sun.strength *= 0.62 + height * 0.5;
    preset.look.exposure += (1.0 - height) * 0.25;
    preset
}

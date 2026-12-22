//! Pictures of the scenes, for the gallery in the settings window.
//!
//! A scene is best described by showing it, so each is traced small, once,
//! and kept. The tracing happens on a thread of its own with a GPU device
//! of its own: the wallpaper never waits for it.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

use crate::render::bake::{self, Quality, Stage};
use crate::render::gpu::Gpu;
use crate::scene::deck::ArmPose;
use crate::scene::{self, cover, presets, pressing, Preset};

/// Three pixels to the point of a gallery tile: sharp on any display.
const SIZE: (u32, u32) = (330, 204);
/// The cleaning does most of the work at this size.
const QUALITY: Quality = Quality { passes: 4, spp: 16 };

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash = (*hash ^ *b as u64).wrapping_mul(0x100000001b3);
    }
}

/// Where the picture of `preset` is kept. The name changes with the scene,
/// the tracer and the version, so a stale picture is never shown.
pub fn path(preset: &Preset) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Library/Caches/Spindle/Scenes");
    let mut h = 0xcbf29ce484222325u64;
    fnv(&mut h, env!("CARGO_PKG_VERSION").as_bytes());
    fnv(&mut h, include_str!("../render/pt.wgsl").as_bytes());
    fnv(&mut h, include_str!("../render/comp.wgsl").as_bytes());
    fnv(&mut h, format!("{preset:?}").as_bytes());
    Some(dir.join(format!("{}-{h:016x}.png", preset.id)))
}

/// Draw whichever pictures are missing. Each is announced, by scene id, as
/// it is finished; ones already on disk are not announced again.
pub fn start() -> Receiver<(String, PathBuf)> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let missing: Vec<(Preset, PathBuf)> =
            presets::all().into_iter().filter_map(|p| Some((path(&p)?, p))).filter(|(path, _)| !path.exists()).map(|(path, p)| (p, path)).collect();
        if missing.is_empty() {
            return;
        }
        if let Some(dir) = missing[0].1.parent() {
            // Older pictures of these scenes are of no more use.
            if let Ok(entries) = std::fs::read_dir(dir) {
                entries.flatten().for_each(|e| drop(std::fs::remove_file(e.path())));
            }
        }
        let gpu = match Gpu::new() {
            Ok(gpu) => gpu,
            Err(e) => return crate::log::warn(&format!("scene pictures: {e}")),
        };
        let art = gpu.art(&cover::cover("spindle", 512));
        let last = gpu.art(&cover::cover("low hours", 256));
        for (preset, path) in missing {
            let stage = Stage::new(&gpu, scene::build(&preset, &pressing::black()), SIZE.0, SIZE.1);
            let (layers, bloom) = bake::bake_now(&gpu, &stage, ArmPose::Playing(0.28), QUALITY);
            let image = bake::develop_image(&gpu, &stage, &layers, &bloom, &art, &art, &last, 0.6);
            match crate::cli::write_png(&image, &path) {
                // Nobody listening means the app is on its way out.
                Ok(()) => {
                    if tx.send((preset.id.to_string(), path)).is_err() {
                        return;
                    }
                }
                Err(e) => crate::log::warn(&format!("scene picture: {e}")),
            }
        }
    });
    rx
}

//! The non-GUI entry points. `spindle` with no arguments starts the app;
//! these subcommands exist so you can get a wallpaper out of it, or an
//! icon, without launching anything.

use crate::render::bake::{self, Quality, Stage};
use crate::render::gpu::{Gpu, Image};
use crate::scene::deck::ArmPose;
use crate::scene::{self, cover, presets, pressing};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

const USAGE: &str = "spindle: a turntable on your desktop

USAGE
  spindle                      Run the wallpaper (menu bar app)
  spindle render [options]     Write one frame as a PNG
  spindle icon --out <path>    Generate the app icon
  spindle scenes               List scene ids
  spindle contact [--out p]    Render every scene onto one sheet
  spindle icon --out <path>    Generate the app icon
  spindle --help

RENDER OPTIONS
  --scene <id>      see `spindle scenes`
  --size <WxH>      default 2560x1440
  --seed <text>     changes the generated sleeve art
  --pressing <id>   black | clear | ruby | sea-glass | bone | ember
  --progress <0-1>  where the stylus sits in the side
  --parked          leave the arm in its rest
  --hour <0-24>     light the room for this time of day
  --quality <name>  draft | preview | final (default final)
  --out <path>      default ./spindle-<scene>.png";

/// Returns a status when a subcommand handled the invocation and the
/// process should exit without starting the app.
pub fn run(args: &[String]) -> Option<i32> {
    let command = args.first()?;
    let options = parse(&args[1..]);
    match command.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            Some(0)
        }
        "scenes" => {
            for p in presets::all() {
                println!("{}\t{}: {}", p.id, p.name, p.tagline);
            }
            Some(0)
        }
        "render" => Some(render(&options)),
        "contact" => Some(contact(&options)),
        "icon" => {
            let base = expand(options.get("out").map(String::as_str).unwrap_or("icon"));
            match crate::support::icon::write(&base) {
                Ok(path) => {
                    println!("icon  →  {}", path.display());
                    Some(0)
                }
                Err(e) => {
                    eprintln!("spindle: icon failed: {e}");
                    Some(1)
                }
            }
        }
        // Launch services passes -psn_… and friends; those mean "run the app".
        other if other.starts_with('-') => None,
        other => {
            eprintln!("spindle: unknown command '{other}'. Try: spindle --help");
            Some(2)
        }
    }
}

/// Minimal `--key value` parser. Nothing here needs a dependency.
fn parse(args: &[String]) -> HashMap<String, String> {
    let mut options = HashMap::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(key) = args[i].strip_prefix("--") {
            if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                options.insert(key.to_string(), args[i + 1].clone());
                i += 2;
                continue;
            }
            options.insert(key.to_string(), "true".to_string());
        }
        i += 1;
    }
    options
}

pub fn parse_size(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.to_lowercase().split_once('x').map(|(a, b)| (a.parse::<u32>(), b.parse::<u32>()))?;
    match (w, h) {
        (Ok(w), Ok(h)) if (1..=16384).contains(&w) && (1..=16384).contains(&h) => Some((w, h)),
        _ => None,
    }
}

fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

pub fn write_png(img: &Image, path: &Path) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.w, img.h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&img.rgba).map_err(|e| e.to_string())
}

fn quality(options: &HashMap<String, String>) -> Quality {
    match options.get("quality").map(String::as_str) {
        Some("draft") => Quality::DRAFT,
        Some("preview") => Quality::PREVIEW,
        _ => Quality::FINAL,
    }
}

/// One finished frame of `preset`.
pub fn still(gpu: &Gpu, preset: &scene::Preset, press: &pressing::Pressing, size: (u32, u32), seed: &str, pose: ArmPose, q: Quality) -> Image {
    still_with_coverage(gpu, preset, press, size, seed, pose, q).0
}

/// The frame, and the layer that says where album art shows in it.
fn still_with_coverage(gpu: &Gpu, preset: &scene::Preset, press: &pressing::Pressing, size: (u32, u32), seed: &str, pose: ArmPose, q: Quality) -> (Image, Vec<u8>) {
    let t0 = Instant::now();
    let mut built = scene::build(preset, press);
    // Tuning hook: `SPINDLE_EXPOSURE=0.5` adds half a stop without a rebuild.
    if let Some(e) = std::env::var("SPINDLE_EXPOSURE").ok().and_then(|v| v.parse::<f32>().ok()) {
        built.look.exposure += e;
    }
    let tris = built.fixed.tri.len() + built.arm.tri.len();
    let stage = Stage::new(gpu, built, size.0, size.1);
    let t1 = Instant::now();
    let (layers, bloom) = bake::bake_now(gpu, &stage, pose, q);
    if std::env::var_os("SPINDLE_STATS").is_some() {
        let samples = size.0 as f64 * size.1 as f64 * (q.passes * q.spp) as f64;
        eprintln!(
            "{tris} triangles, build {:.2}s, bake {:.2}s, {:.1}M samples/s",
            (t1 - t0).as_secs_f32(),
            t1.elapsed().as_secs_f32(),
            samples / t1.elapsed().as_secs_f64() / 1e6
        );
    }
    let art = gpu.art(&cover::cover(seed, 1024));
    let last = gpu.art(&cover::cover("low hours", 512));
    (bake::develop_image(gpu, &stage, &layers, &bloom, &art, &art, &last, 0.6, q.passes * q.spp), gpu.read_raw(&layers.uv, 8))
}

fn render(options: &HashMap<String, String>) -> i32 {
    let id = options.get("scene").map(String::as_str).unwrap_or("daylight");
    let Some(mut preset) = presets::find(id) else {
        eprintln!("spindle: unknown scene '{id}'. Try: spindle scenes");
        return 2;
    };
    let size_text = options.get("size").map(String::as_str).unwrap_or("2560x1440");
    let Some(size) = parse_size(size_text) else {
        eprintln!("spindle: bad --size '{size_text}'. Expected something like 3840x2160");
        return 2;
    };
    if let Some(hour) = options.get("hour").and_then(|h| h.parse::<f32>().ok()) {
        preset = scene::time::adjusted(preset, hour);
    }
    let progress = options.get("progress").and_then(|p| p.parse::<f32>().ok()).unwrap_or(0.28);
    let pose = if options.contains_key("parked") { ArmPose::Parked } else { ArmPose::Playing(progress) };
    let seed = options.get("seed").map(String::as_str).unwrap_or("spindle");
    let press = pressing::find(options.get("pressing").map(String::as_str).unwrap_or("black"));
    let out = expand(&options.get("out").cloned().unwrap_or(format!("spindle-{}.png", preset.id)));

    let gpu = match Gpu::new() {
        Ok(gpu) => gpu,
        Err(e) => {
            eprintln!("spindle: render failed: {e}");
            return 1;
        }
    };
    let start = Instant::now();
    // `--turn 24` writes that many frames of one revolution from a single
    // bake, numbered, for making a loop of the record going round.
    if let Some(frames) = options.get("turn").and_then(|n| n.parse::<u32>().ok()).filter(|n| *n > 0) {
        let q = quality(options);
        let stage = Stage::new(&gpu, scene::build(&preset, &press), size.0, size.1);
        let (layers, bloom) = bake::bake_now(&gpu, &stage, pose, q);
        let art = gpu.art(&cover::cover(seed, 1024));
        let last = gpu.art(&cover::cover("low hours", 512));
        let stem = out.with_extension("");
        for i in 0..frames {
            let angle = i as f32 / frames as f32 * std::f32::consts::TAU;
            let img = bake::develop_image(&gpu, &stage, &layers, &bloom, &art, &art, &last, angle, q.passes * q.spp);
            if i == 0 && options.contains_key("text") {
                describe_text(&img, &gpu.read_raw(&layers.uv, 8), preset.lyrics);
            }
            let path = PathBuf::from(format!("{}-{i:03}.png", stem.display()));
            if let Err(e) = write_png(&img, &path) {
                eprintln!("spindle: could not write {}: {e}", path.display());
                return 1;
            }
        }
        println!("{frames} frames  {}  →  {}-NNN.png  ({:.1}s)", preset.name, stem.display(), start.elapsed().as_secs_f32());
        return 0;
    }
    let img = still(&gpu, &preset, &press, size, seed, pose, quality(options));
    match write_png(&img, &out) {
        Ok(()) => {
            println!("{}x{}  {}  →  {}  ({:.1}s)", size.0, size.1, preset.name, out.display(), start.elapsed().as_secs_f32());
            0
        }
        Err(e) => {
            eprintln!("spindle: render failed: {e}");
            1
        }
    }
}

/// Print where the app would set its text on this picture, and in what
/// colour, for anything that wants to draw the same captions on a still.
fn describe_text(img: &Image, coverage: &[u8], want: scene::TextPlacement) {
    // Laid out as on a 1512 point wide display, whatever size the still is.
    let (pw, ph): (f32, f32) = (1512.0, 1512.0 * img.h as f32 / img.w as f32);
    let gutter = 40.0 / pw;
    let block = ((pw * 0.34).clamp(300.0, 640.0) / pw, 128.0 / ph);
    let caption = [gutter, 1.0 - (40.0 + 72.0) / ph, 0.2, 72.0 / ph];
    let fit = crate::support::textfit::fit(img, coverage, block, gutter, want, caption);
    let align = match fit.place.align {
        scene::Align::Leading => "leading",
        scene::Align::Center => "center",
        scene::Align::Trailing => "trailing",
    };
    println!("text {:.4} {:.4} {align} {} {}", fit.place.x, fit.place.y, fit.dark, fit.caption_dark);
}

/// Draw bars where the app would set its text, in the colour it would use.
fn mark_text(img: &mut Image, coverage: &[u8], want: scene::TextPlacement, screen: (u32, u32)) {
    // The app lays text out in points; a retina display has two pixels to each.
    let (pw, ph) = (screen.0 as f32 / 2.0, screen.1 as f32 / 2.0);
    let gutter = 40.0 / pw;
    let block = ((pw * 0.34).clamp(300.0, 640.0) / pw, 128.0 / ph);
    let caption = [gutter, 1.0 - (40.0 + 72.0 + 70.0) / ph, 0.2, 72.0 / ph];
    let fit = crate::support::textfit::fit(img, coverage, block, gutter, want, caption);
    let (w, h) = (img.w as f32, img.h as f32);
    let mut bar = |x: f32, y: f32, bw: f32, bh: f32, dark: bool, alpha: f32| {
        let v = if dark { 18.0 } else { 255.0 };
        for py in (y * h) as u32..((y + bh) * h).ceil() as u32 {
            for px in (x * w) as u32..((x + bw) * w) as u32 {
                if px < img.w && py < img.h {
                    let i = ((py * img.w + px) * 4) as usize;
                    for k in 0..3 {
                        img.rgba[i + k] = (img.rgba[i + k] as f32 * (1.0 - alpha) + v * alpha) as u8;
                    }
                }
            }
        }
    };
    let rows = [(0.62, 15.0, 0.5), (0.95, 23.0, 0.95), (0.5, 15.0, 0.5)];
    let mut y = fit.place.y;
    for (len, size, alpha) in rows {
        let bw = block.0 * len;
        let x = match fit.place.align {
            scene::Align::Leading => fit.place.x,
            scene::Align::Center => fit.place.x - bw * 0.5,
            scene::Align::Trailing => fit.place.x - bw,
        };
        bar(x, y + 4.0 / ph, bw, size * 0.72 / ph, fit.dark, alpha);
        y += (size * 1.25 + 7.0) / ph;
    }
    for (i, (len, size, alpha)) in [(0.05, 10.0, 0.5), (0.16, 20.0, 0.94), (0.2, 14.0, 0.66)].into_iter().enumerate() {
        bar(gutter, caption[1] + i as f32 * 24.0 / ph, len, size * 0.72 / ph, fit.caption_dark, alpha);
    }
}

/// Every scene side by side, which is the only way to judge whether a set
/// of palettes belongs together. Rendering them one at a time hides the
/// fact that two rooms have drifted to the same temperature, or that one is
/// a stop brighter than the rest.
fn contact(options: &HashMap<String, String>) -> i32 {
    let out = expand(&options.get("out").cloned().unwrap_or("spindle-contact.png".to_string()));
    let tile_w: u32 = options.get("width").and_then(|w| w.parse().ok()).unwrap_or(560);
    let only = options.get("scene");
    let gpu = match Gpu::new() {
        Ok(gpu) => gpu,
        Err(e) => {
            eprintln!("spindle: contact sheet failed: {e}");
            return 1;
        }
    };
    let list: Vec<_> = presets::all().into_iter().filter(|p| only.is_none_or(|ids| ids.split(',').any(|i| i == p.id))).collect();
    let (columns, gap) = (2u32.min(list.len() as u32).max(1), 14u32);
    // `--shape 3024x1964` lays the sheet out for a particular display, and
    // `--text` marks where the lyric and caption would be set on each scene.
    let shape = options.get("shape").and_then(|s| parse_size(s)).unwrap_or((16, 9));
    let tile_h = tile_w * shape.1 / shape.0;
    let mark = options.contains_key("text");
    let rows = (list.len() as u32).div_ceil(columns);
    let mut sheet = Image::solid(columns * tile_w + (columns + 1) * gap, rows * tile_h + (rows + 1) * gap, [20, 20, 20, 255]);
    let press = pressing::find(options.get("pressing").map(String::as_str).unwrap_or("black"));
    for (i, preset) in list.iter().enumerate() {
        let (mut img, coverage) = still_with_coverage(&gpu, preset, &press, (tile_w, tile_h), "spindle", ArmPose::Playing(0.28), quality(options));
        if mark {
            mark_text(&mut img, &coverage, preset.lyrics, shape);
        }
        let (x0, y0) = (gap + (i as u32 % columns) * (tile_w + gap), gap + (i as u32 / columns) * (tile_h + gap));
        for y in 0..tile_h {
            let src = (y * tile_w * 4) as usize;
            let dst = (((y0 + y) * sheet.w + x0) * 4) as usize;
            sheet.rgba[dst..dst + (tile_w * 4) as usize].copy_from_slice(&img.rgba[src..src + (tile_w * 4) as usize]);
        }
    }
    match write_png(&sheet, &out) {
        Ok(()) => {
            println!("{} scenes  →  {}", list.len(), out.display());
            0
        }
        Err(e) => {
            eprintln!("spindle: contact sheet failed: {e}");
            1
        }
    }
}

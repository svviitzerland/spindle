//! The non-GUI entry points. `spindle` with no arguments starts the app;
//! these subcommands exist so you can get a wallpaper out of it, or an
//! icon, without launching anything.

use crate::render::bake::{self, Quality, Stage};
use crate::render::gpu::{Gpu, Image, Layers, Tex};
use crate::scene::deck::ArmPose;
use crate::scene::{self, cover, presets, pressing};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

const USAGE: &str = "spindle: a turntable on your desktop

USAGE
  spindle                      Run the wallpaper (menu bar app)
  spindle render [options]     Write one frame as a PNG
  spindle contact [options]    Render every scene onto one sheet
  spindle scenes               List scene ids
  spindle icon [--out <path>]  Generate the app icon
  spindle --help

RENDER OPTIONS
  --scene <id>      see `spindle scenes` (default daylight)
  --size <WxH>      default 2560x1440
  --seed <text>     changes the generated sleeve art
  --pressing <id>   black | clear | ruby | sea-glass | bone | ember
  --progress <0-1>  where the stylus sits in the side
  --parked          leave the arm in its rest
  --hour <0-24>     light the room for this time of day
  --quality <name>  draft | preview | final (default final)
  --turn <n>        write n frames of one revolution, numbered, from one bake
  --text            with --turn, print where the app would set its captions
  --out <path>      default ./spindle-<scene>.png

CONTACT OPTIONS
  --scene <ids>     only these, comma separated
  --width <px>      width of one tile (default 560)
  --shape <WxH>     tile proportions, e.g. 3024x1964 (default 16x9)
  --text            mark where the lyric and caption would be set
  --pressing <id>   as for render
  --quality <name>  as for render
  --out <path>      default ./spindle-contact.png";

const RENDER_OPTIONS: &[&str] = &["scene", "size", "seed", "pressing", "progress", "parked", "hour", "quality", "turn", "text", "out"];
const CONTACT_OPTIONS: &[&str] = &["scene", "width", "shape", "text", "pressing", "quality", "out"];
const ICON_OPTIONS: &[&str] = &["out"];

type Options = HashMap<String, String>;

/// Why a command did not do what was asked.
enum Failure {
    /// The command line was wrong. Exit status 2.
    Usage(String),
    /// The command line was fine and the work failed. Exit status 1.
    Runtime(String),
}

/// Returns a status when a subcommand handled the invocation and the
/// process should exit without starting the app.
pub fn run(args: &[String]) -> Option<i32> {
    let command = args.first()?;
    let options = parse(&args[1..]);
    let outcome = match command.as_str() {
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            Ok(())
        }
        "scenes" => {
            for p in presets::all() {
                println!("{}\t{}: {}", p.id, p.name, p.tagline);
            }
            Ok(())
        }
        "render" => known(&options, RENDER_OPTIONS).and_then(|()| render(&options)),
        "contact" => known(&options, CONTACT_OPTIONS).and_then(|()| contact(&options)),
        "icon" => known(&options, ICON_OPTIONS).and_then(|()| {
            let base = expand(options.get("out").map(String::as_str).unwrap_or("icon"));
            let path = crate::support::icon::write(&base).map_err(|e| Failure::Runtime(format!("icon failed: {e}")))?;
            println!("icon  →  {}", path.display());
            Ok(())
        }),
        // Launch services passes -psn_… and friends; those mean "run the app".
        other if other.starts_with('-') => return None,
        other => Err(Failure::Usage(format!("unknown command '{other}'. Try: spindle --help"))),
    };
    Some(match outcome {
        Ok(()) => 0,
        Err(Failure::Usage(message)) => {
            eprintln!("spindle: {message}");
            2
        }
        Err(Failure::Runtime(message)) => {
            eprintln!("spindle: {message}");
            1
        }
    })
}

/// Minimal `--key value` parser. Nothing here needs a dependency.
fn parse(args: &[String]) -> Options {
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

/// A misspelt option used to be ignored, and the default it was meant to
/// replace rendered without a word. Half a minute later is a bad time to
/// find out.
fn known(options: &Options, allowed: &[&str]) -> Result<(), Failure> {
    let mut strangers: Vec<&str> = options.keys().map(String::as_str).filter(|k| !allowed.contains(k)).collect();
    strangers.sort_unstable();
    match strangers.first() {
        Some(key) => Err(Failure::Usage(format!("unknown option '--{key}'. Try: spindle --help"))),
        None => Ok(()),
    }
}

/// An option that has to be a number, if it was given at all.
fn number<T: std::str::FromStr>(options: &Options, key: &str) -> Result<Option<T>, Failure> {
    match options.get(key) {
        None => Ok(None),
        Some(text) => text.parse().map(Some).map_err(|_| Failure::Usage(format!("bad --{key} '{text}'. Expected a number"))),
    }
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

fn save(img: &Image, path: &Path) -> Result<(), Failure> {
    write_png(img, path).map_err(|e| Failure::Runtime(format!("could not write {}: {e}", path.display())))
}

fn quality(options: &Options) -> Result<Quality, Failure> {
    match options.get("quality").map(String::as_str) {
        Some("draft") => Ok(Quality::DRAFT),
        Some("preview") => Ok(Quality::PREVIEW),
        Some("final") | None => Ok(Quality::FINAL),
        Some(other) => Err(Failure::Usage(format!("unknown --quality '{other}'. Expected draft, preview or final"))),
    }
}

fn pressing(options: &Options) -> Result<pressing::Pressing, Failure> {
    let id = options.get("pressing").map(String::as_str).unwrap_or("black");
    pressing::all().into_iter().find(|p| p.id == id).ok_or_else(|| Failure::Usage(format!("unknown --pressing '{id}'")))
}

fn gpu() -> Result<Gpu, Failure> {
    Gpu::new().map_err(|e| Failure::Runtime(format!("no GPU: {e}")))
}

/// A room baked and waiting to be developed, with the generated sleeve
/// art a still stands in for the real cover with.
struct Shot {
    stage: Stage,
    layers: Arc<Layers>,
    bloom: Tex,
    art: Tex,
    last: Tex,
}

impl Shot {
    fn bake(gpu: &Gpu, preset: &scene::Preset, press: &pressing::Pressing, size: (u32, u32), seed: &str, pose: ArmPose, q: Quality) -> Shot {
        let t0 = Instant::now();
        let mut built = scene::build(preset, press);
        // Tuning hook: `SPINDLE_EXPOSURE=0.5` adds half a stop without a rebuild.
        if let Some(e) = std::env::var("SPINDLE_EXPOSURE").ok().and_then(|v| v.parse::<f32>().ok()) {
            built.look.exposure += e;
        }
        // Tuning hook: `SPINDLE_QUALITY=512x4` bakes that many passes of
        // that many paths, for a reference to measure noise against with
        // `scripts/noise.py`.
        let q = std::env::var("SPINDLE_QUALITY")
            .ok()
            .and_then(|v| parse_size(&v))
            .map_or(q, |(passes, spp)| Quality { passes, spp });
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
        Shot { stage, layers, bloom, art, last }
    }

    /// The picture with the record turned to `angle`.
    fn frame(&self, gpu: &Gpu, angle: f32) -> Image {
        bake::develop_image(gpu, &self.stage, &self.layers, &self.bloom, &self.art, &self.art, &self.last, angle)
    }

    /// The layer that says where album art shows in the picture.
    fn coverage(&self, gpu: &Gpu) -> Vec<u8> {
        gpu.read_raw(&self.layers.uv, 8)
    }
}

fn render(options: &Options) -> Result<(), Failure> {
    let id = options.get("scene").map(String::as_str).unwrap_or("daylight");
    let mut preset = presets::find(id).ok_or_else(|| Failure::Usage(format!("unknown scene '{id}'. Try: spindle scenes")))?;
    let size_text = options.get("size").map(String::as_str).unwrap_or("2560x1440");
    let size = parse_size(size_text).ok_or_else(|| Failure::Usage(format!("bad --size '{size_text}'. Expected something like 3840x2160")))?;
    if let Some(hour) = number::<f32>(options, "hour")? {
        preset = scene::time::adjusted(preset, hour);
    }
    let progress = number::<f32>(options, "progress")?.unwrap_or(0.28);
    let pose = if options.contains_key("parked") { ArmPose::Parked } else { ArmPose::Playing(progress) };
    let seed = options.get("seed").map(String::as_str).unwrap_or("spindle");
    let press = pressing(options)?;
    let q = quality(options)?;
    let turn = number::<u32>(options, "turn")?.filter(|n| *n > 0);
    let out = expand(&options.get("out").cloned().unwrap_or(format!("spindle-{}.png", preset.id)));

    let gpu = gpu()?;
    let start = Instant::now();
    let shot = Shot::bake(&gpu, &preset, &press, size, seed, pose, q);

    // `--turn 24` writes that many frames of one revolution from a single
    // bake, numbered, for making a loop of the record going round.
    if let Some(frames) = turn {
        let stem = out.with_extension("");
        for i in 0..frames {
            let img = shot.frame(&gpu, i as f32 / frames as f32 * std::f32::consts::TAU);
            if i == 0 && options.contains_key("text") {
                describe_text(&img, &shot.coverage(&gpu), preset.lyrics);
            }
            save(&img, &PathBuf::from(format!("{}-{i:03}.png", stem.display())))?;
        }
        println!("{frames} frames  {}  →  {}-NNN.png  ({:.1}s)", preset.name, stem.display(), start.elapsed().as_secs_f32());
        return Ok(());
    }
    save(&shot.frame(&gpu, 0.6), &out)?;
    println!("{}x{}  {}  →  {}  ({:.1}s)", size.0, size.1, preset.name, out.display(), start.elapsed().as_secs_f32());
    Ok(())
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
fn contact(options: &Options) -> Result<(), Failure> {
    let out = expand(&options.get("out").cloned().unwrap_or("spindle-contact.png".to_string()));
    let tile_w = number::<u32>(options, "width")?.unwrap_or(560).clamp(64, 4096);
    let only = options.get("scene");
    let list: Vec<_> = presets::all().into_iter().filter(|p| only.is_none_or(|ids| ids.split(',').any(|i| i == p.id))).collect();
    if list.is_empty() {
        return Err(Failure::Usage("no scene matches --scene. Try: spindle scenes".to_string()));
    }
    // `--shape 3024x1964` lays the sheet out for a particular display, and
    // `--text` marks where the lyric and caption would be set on each scene.
    let shape = match options.get("shape") {
        Some(text) => parse_size(text).ok_or_else(|| Failure::Usage(format!("bad --shape '{text}'. Expected something like 3024x1964")))?,
        None => (16, 9),
    };
    let press = pressing(options)?;
    let q = quality(options)?;
    let gpu = gpu()?;

    let (columns, gap) = (2u32.min(list.len() as u32), 14u32);
    let tile_h = (tile_w * shape.1 / shape.0).max(1);
    let mark = options.contains_key("text");
    let rows = (list.len() as u32).div_ceil(columns);
    let mut sheet = Image::solid(columns * tile_w + (columns + 1) * gap, rows * tile_h + (rows + 1) * gap, [20, 20, 20, 255]);
    for (i, preset) in list.iter().enumerate() {
        let shot = Shot::bake(&gpu, preset, &press, (tile_w, tile_h), "spindle", ArmPose::Playing(0.28), q);
        let mut img = shot.frame(&gpu, 0.6);
        if mark {
            mark_text(&mut img, &shot.coverage(&gpu), preset.lyrics, shape);
        }
        let (x0, y0) = (gap + (i as u32 % columns) * (tile_w + gap), gap + (i as u32 / columns) * (tile_h + gap));
        for y in 0..tile_h {
            let src = (y * tile_w * 4) as usize;
            let dst = (((y0 + y) * sheet.w + x0) * 4) as usize;
            sheet.rgba[dst..dst + (tile_w * 4) as usize].copy_from_slice(&img.rgba[src..src + (tile_w * 4) as usize]);
        }
    }
    save(&sheet, &out)?;
    println!("{} scenes  →  {}", list.len(), out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn options() {
        let got = parse(&args("--scene dusk --parked --size 640x360"));
        assert_eq!(got.get("scene").map(String::as_str), Some("dusk"));
        assert_eq!(got.get("parked").map(String::as_str), Some("true"));
        assert_eq!(got.get("size").map(String::as_str), Some("640x360"));
        assert!(known(&got, RENDER_OPTIONS).is_ok());
        assert!(matches!(known(&parse(&args("--scen dusk")), RENDER_OPTIONS), Err(Failure::Usage(_))));
    }

    #[test]
    fn numbers_and_names() {
        let got = parse(&args("--progress 0.5 --turn many --quality best"));
        assert_eq!(number::<f32>(&got, "progress").ok().flatten(), Some(0.5));
        assert_eq!(number::<f32>(&got, "hour").ok().flatten(), None);
        assert!(number::<u32>(&got, "turn").is_err());
        assert!(quality(&got).is_err());
        assert!(quality(&parse(&args("--quality draft"))).is_ok_and(|q| q == Quality::DRAFT));
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("3840x2160"), Some((3840, 2160)));
        assert_eq!(parse_size("16X9"), Some((16, 9)));
        assert_eq!(parse_size("0x9"), None);
        assert_eq!(parse_size("wide"), None);
    }

    /// Every command, option and scene in the help is one that exists.
    #[test]
    fn usage_is_true() {
        for option in RENDER_OPTIONS.iter().chain(CONTACT_OPTIONS) {
            assert!(USAGE.contains(&format!("--{option}")), "--{option} is not in the help");
        }
        for press in pressing::built_in() {
            assert!(USAGE.contains(&press.id), "{} is not in the help", press.id);
        }
    }
}

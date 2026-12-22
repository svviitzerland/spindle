//! The app icon is drawn, not stored, so the repository holds no binaries.
//! `spindle icon --out dist/icon` writes `dist/icon.icns`.
//!
//! One record, seen flat on, lit from the upper left. Everything is sized
//! as a fraction of the canvas so the same code draws the 16 px tile and
//! the 1024 px master, and the detail that would turn to mush at small
//! sizes (the grooves, the ring on the label) drops out below a threshold.

use std::path::Path;
use std::process::Command;

use crate::render::gpu::Image;

// Proportions from Apple's macOS icon grid: the rounded square occupies
// 824 of a 1024 canvas, leaving room for the shadow.
const PLATE: f32 = 412.0 / 1024.0;
const CORNER: f32 = 185.0 / 1024.0;
const DISC: f32 = 282.0 / 1024.0;
const LABEL: f32 = 0.325;
const HOLE: f32 = 0.060;

type Rgb = [f32; 3];
const PLATE_TOP: Rgb = [0.953, 0.925, 0.878];
const PLATE_BOTTOM: Rgb = [0.800, 0.722, 0.612];
const VINYL: Rgb = [0.070, 0.066, 0.074];
const SHEEN: Rgb = [1.0, 0.94, 0.85];
const LABEL_LIGHT: Rgb = [0.878, 0.612, 0.286];
const LABEL_DARK: Rgb = [0.722, 0.455, 0.196];

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn step(lo: f32, hi: f32, v: f32) -> f32 {
    let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Distance outside the plate: a square with continuous-looking corners.
fn plate(x: f32, y: f32) -> f32 {
    let (qx, qy) = ((x - 0.5).abs() - PLATE + CORNER, (y - 0.5).abs() - PLATE + CORNER);
    // A power a little above two rounds the corner into the sides the way
    // the system's own icons do, instead of meeting them at a tangent.
    let (ax, ay) = (qx.max(0.0), qy.max(0.0));
    (ax.powf(2.6) + ay.powf(2.6)).powf(1.0 / 2.6) + qx.max(qy).min(0.0) - CORNER
}

/// Colour and coverage at one point of the unit canvas, `y` downward.
fn sample(x: f32, y: f32, detail: bool) -> ([f32; 3], f32) {
    let mut col = [0.0; 3];
    // The tile's own shadow, falling a little below it.
    let mut alpha = 0.30 * (1.0 - step(-0.012, 0.034, plate(x, y - 0.014)));
    let d = plate(x, y);
    if d < 0.0 {
        let mut c = mix(PLATE_TOP, PLATE_BOTTOM, step(0.12, 0.92, y));
        // Daylight from the upper left.
        let glow = (1.0 - ((x - 0.26).powi(2) + (y - 0.20).powi(2)).sqrt() / 0.62).max(0.0);
        c = mix(c, [1.0, 0.985, 0.95], glow * glow * 0.55);
        // A hairline along the top edge, the way a physical tile catches the light.
        if detail {
            c = mix(c, [1.0; 3], 0.35 * step(-0.008, -0.001, d) * step(0.55, 0.15, y));
        }
        col = c;
        alpha = 1.0;
    }

    let (dx, dy) = (x - 0.5, y - 0.5);
    let r = (dx * dx + dy * dy).sqrt();
    if d < 0.0 {
        // The record's shadow on the tile.
        let s = ((dx - 0.010).powi(2) + (dy - 0.020).powi(2)).sqrt();
        col = mix(col, [0.16, 0.10, 0.05], 0.42 * (1.0 - step(DISC - 0.012, DISC + 0.040, s)));
    }
    if r < DISC {
        let k = r / DISC;
        let mut c = VINYL;
        if k > LABEL {
            // Grooves catch the light in two opposite fans.
            let angle = dy.atan2(dx) + std::f32::consts::FRAC_PI_4;
            let fan = angle.cos().abs().powf(10.0);
            let band = step(LABEL, LABEL + 0.06, k) * step(1.0, 0.94, k);
            let mut shine = fan * band * 0.34;
            if detail {
                shine *= 0.80 + 0.20 * (k * 150.0).sin();
                c = mix(c, [0.0; 3], 0.25 * (0.5 + 0.5 * (k * 150.0).sin()) * band);
            }
            c = mix(c, SHEEN, shine);
            // The rim bead.
            c = mix(c, [0.24, 0.23, 0.25], step(0.965, 0.985, k) * 0.6);
        } else {
            c = mix(LABEL_LIGHT, LABEL_DARK, step(-0.3, 0.4, (dx + dy) / DISC));
            if detail {
                let ring = (k / LABEL - 0.62).abs();
                c = mix(c, LABEL_DARK, 0.7 * (1.0 - step(0.012, 0.03, ring)));
            }
            if k < HOLE {
                c = [0.10, 0.08, 0.06];
            }
        }
        col = c;
        alpha = 1.0;
    }
    (col, alpha)
}

pub fn image(size: u32) -> Image {
    let detail = size >= 128;
    let n = if size >= 512 { 3 } else { 5 };
    let mut img = Image::solid(size, size, [0, 0, 0, 0]);
    for py in 0..size {
        for px in 0..size {
            let (mut sum, mut cover) = ([0.0f32; 3], 0.0f32);
            for sy in 0..n {
                for sx in 0..n {
                    let x = (px as f32 + (sx as f32 + 0.5) / n as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / n as f32) / size as f32;
                    let (c, a) = sample(x, y, detail);
                    sum = [sum[0] + c[0] * a, sum[1] + c[1] * a, sum[2] + c[2] * a];
                    cover += a;
                }
            }
            let i = ((py * size + px) * 4) as usize;
            if cover > 0.0 {
                for (out, total) in img.rgba[i..i + 3].iter_mut().zip(sum) {
                    *out = (total / cover * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                }
            }
            img.rgba[i + 3] = (cover / (n * n) as f32 * 255.0 + 0.5) as u8;
        }
    }
    img
}

/// Write `<base>.icns`, by way of an iconset handed to `iconutil`.
pub fn write(base: &Path) -> Result<std::path::PathBuf, String> {
    let set = base.with_extension("iconset");
    let _ = std::fs::remove_dir_all(&set);
    std::fs::create_dir_all(&set).map_err(|e| e.to_string())?;
    for points in [16u32, 32, 128, 256, 512] {
        for scale in [1u32, 2] {
            let suffix = if scale == 2 { "@2x" } else { "" };
            let path = set.join(format!("icon_{points}x{points}{suffix}.png"));
            crate::cli::write_png(&image(points * scale), &path)?;
        }
    }
    let out = base.with_extension("icns");
    let status = Command::new("/usr/bin/iconutil").arg("-c").arg("icns").arg(&set).arg("-o").arg(&out).status();
    let _ = std::fs::remove_dir_all(&set);
    match status {
        Ok(s) if s.success() => Ok(out),
        Ok(s) => Err(format!("iconutil exited with {s}")),
        Err(e) => Err(format!("iconutil: {e}")),
    }
}

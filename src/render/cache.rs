//! Finished bakes, kept on disk.
//!
//! A room takes the best part of a minute to bake and looks the same every
//! time, so the second visit should cost nothing. The three layers are
//! written out when a bake finishes and read back when the same room, at
//! the same size, is asked for again: at login, or on switching scenes.

use std::io::{Read, Write};
use std::path::PathBuf;

use super::bake::Stage;
use super::gpu::{Gpu, Layers};
use crate::scene::deck::ArmPose;

const MAGIC: &[u8; 8] = b"SPNDBK01";
/// Bakes kept: each scene, with room for a second pressing or size. Each is several tens of megabytes.
const KEEP: usize = 16;

fn dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Library/Caches/Spindle/Bakes");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash = (*hash ^ *b as u64).wrapping_mul(0x100000001b3);
    }
}

/// A name for everything the picture depends on: the geometry, the
/// materials, the lights, the camera, the size and the tracer itself. Any
/// change to any of them is a different picture and a different name.
pub fn key(stage: &Stage) -> String {
    let mut h = 0xcbf29ce484222325u64;
    let built = &stage.built;
    fnv(&mut h, env!("CARGO_PKG_VERSION").as_bytes());
    fnv(&mut h, include_str!("pt.wgsl").as_bytes());
    fnv(&mut h, bytemuck::cast_slice(&built.mats));
    for mesh in [&built.fixed, &built.arm] {
        fnv(&mut h, bytemuck::cast_slice(&mesh.pos));
        fnv(&mut h, bytemuck::cast_slice(&mesh.nrm));
        fnv(&mut h, bytemuck::cast_slice(&mesh.uv));
        fnv(&mut h, bytemuck::cast_slice(&mesh.tri));
        fnv(&mut h, bytemuck::cast_slice(&mesh.mat));
    }
    fnv(&mut h, &built.atlas.rgba);
    let mut g = stage.globals;
    // The arm is the one thing that moves; it is stored beside the bake.
    g.arm_inv = [0.0; 16];
    g.arm_fwd = [0.0; 16];
    fnv(&mut h, bytemuck::bytes_of(&g));
    format!("{h:016x}")
}

/// Most of the art and coverage layers is empty, so runs of empty pixels
/// are stored as a count.
fn pack(out: &mut Vec<u8>, data: &[u8]) {
    let px: &[[u8; 8]] = bytemuck::cast_slice(data);
    let mut i = 0;
    while i < px.len() {
        let zeros = px[i..].iter().take_while(|p| **p == [0; 8]).count();
        i += zeros;
        let solid = px[i..].windows(2).position(|w| w[0] == [0; 8] && w[1] == [0; 8]).unwrap_or(px.len() - i);
        out.extend_from_slice(&(zeros as u32).to_le_bytes());
        out.extend_from_slice(&(solid as u32).to_le_bytes());
        out.extend_from_slice(bytemuck::cast_slice(&px[i..i + solid]));
        i += solid;
    }
}

fn unpack(input: &mut &[u8], pixels: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(pixels * 8);
    while out.len() < pixels * 8 {
        let zeros = u32::from_le_bytes(input.get(..4)?.try_into().ok()?) as usize;
        let solid = u32::from_le_bytes(input.get(4..8)?.try_into().ok()?) as usize * 8;
        *input = &input[8..];
        if out.len() + zeros * 8 + solid > pixels * 8 {
            return None;
        }
        out.resize(out.len() + zeros * 8, 0);
        out.extend_from_slice(input.get(..solid)?);
        *input = &input[solid..];
    }
    Some(out)
}

/// Keep a finished bake. The pixels are fetched here; packing and writing
/// them happens on another thread so no frame waits for the disk.
pub fn save(gpu: &Gpu, key: &str, layers: &Layers, pose: ArmPose, samples: u32) {
    let Some(dir) = dir() else { return };
    let path = dir.join(format!("{key}.bake"));
    let raw = [gpu.read_raw(&layers.base, 8), gpu.read_raw(&layers.art, 8), gpu.read_raw(&layers.uv, 8)];
    let (w, h) = (layers.w, layers.h);
    let arm = match pose {
        ArmPose::Parked => -1.0f32,
        ArmPose::Playing(t) => t,
    };
    std::thread::spawn(move || {
        let mut out = Vec::with_capacity(raw[0].len());
        out.extend_from_slice(MAGIC);
        for v in [w, h, samples, arm.to_bits()] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        raw.iter().for_each(|layer| pack(&mut out, layer));
        // Written beside its final name and moved, so a crash cannot leave
        // half a bake to be read back later.
        let tmp = path.with_extension("part");
        let done = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&out)).and_then(|_| std::fs::rename(&tmp, &path));
        if let Err(e) = done {
            crate::log::warn(&format!("could not keep the bake: {e}"));
        }
        prune(&dir);
    });
}

fn prune(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "bake"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort();
    let extra = files.len().saturating_sub(KEEP);
    files.iter().take(extra).for_each(|(_, path)| drop(std::fs::remove_file(path)));
}

/// Whether this room has been baked and kept.
pub fn has(key: &str) -> bool {
    dir().is_some_and(|d| d.join(format!("{key}.bake")).exists())
}

/// A bake made earlier for exactly this room, if there is one.
pub fn load(gpu: &Gpu, key: &str, w: u32, h: u32) -> Option<(Layers, ArmPose, u32)> {
    let path = dir()?.join(format!("{key}.bake"));
    let mut bytes = Vec::new();
    std::fs::File::open(&path).ok()?.read_to_end(&mut bytes).ok()?;
    let mut input = bytes.as_slice();
    if input.get(..8)? != MAGIC {
        return None;
    }
    let field = |i: usize| Some(u32::from_le_bytes(input.get(8 + i * 4..12 + i * 4)?.try_into().ok()?));
    let (fw, fh, samples, arm) = (field(0)?, field(1)?, field(2)?, f32::from_bits(field(3)?));
    if (fw, fh) != (w, h) {
        return None;
    }
    input = &input[24..];
    let layers = gpu.layers(w, h);
    for tex in [&layers.base, &layers.art, &layers.uv] {
        gpu.write_raw(tex, &unpack(&mut input, (w * h) as usize)?, 8);
    }
    // Touched, so the rooms used most recently are the ones kept.
    let _ = std::fs::File::options().append(true).open(&path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    let pose = if arm < 0.0 { ArmPose::Parked } else { ArmPose::Playing(arm) };
    Some((layers, pose, samples))
}

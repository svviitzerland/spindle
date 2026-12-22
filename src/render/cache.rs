//! Finished rooms, kept on disk.
//!
//! A room takes the best part of a minute to bake and looks the same every
//! time, so the second visit should cost nothing. When a bake is done, all
//! that it takes to show it is written out: the picture, the lie of the land
//! round the tonearm, and the arm in each of the places it was traced. When
//! the same room is asked for at the same size again, at login or on
//! switching scenes, that is all that is read, and the scene itself need
//! never be built.
//!
//! What is kept on disk is also what is kept on screen. A bake in the making
//! needs all the precision there is; a finished one does not, so its light
//! is packed into half the space, four bytes a pixel, and the layers that
//! say how album art is lit are cut down to where there is any.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use bytemuck::Pod;

use super::arm::{self, Key, Rig};
use super::bake::Room;
use super::gpu::{Gpu, Layers, Look, Tex, HDR};
use crate::scene::deck::ArmPose;
use crate::scene::pressing::Pressing;
use crate::scene::Preset;

/// Light, three channels sharing one exponent.
const LIGHT: wgpu::TextureFormat = wgpu::TextureFormat::Rgb9e5Ufloat;
/// The first bytes of a file, so that anything else is recognised.
const MAGIC: &[u8; 8] = b"SPNDBK03";
/// Rooms kept: each scene, with some to spare for a second pressing or
/// display. Each is a few tens of megabytes.
const KEEP: usize = 16;

fn dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let dir = PathBuf::from(home).join("Library/Caches/Spindle/Bakes");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

pub fn fnv(hash: &mut u64, bytes: &[u8]) {
    for b in bytes {
        *hash = (*hash ^ *b as u64).wrapping_mul(0x100000001b3);
    }
}

/// A name for everything a picture depends on: the scene, the hour and the
/// weather in it, what the record is made of, the size, and, by way of
/// `build.rs`, all the code that has a hand in it.
pub fn key(preset: &Preset, press: &Pressing, (w, h): (u32, u32)) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    fnv(&mut hash, env!("CARGO_PKG_VERSION").as_bytes());
    fnv(&mut hash, env!("SPINDLE_SOURCES").as_bytes());
    fnv(&mut hash, format!("{preset:?} {:?} {} {w}x{h}", press.color, press.translucent).as_bytes());
    format!("{hash:016x}")
}

// MARK: Making it small

/// What each half float is worth. There are few enough to list.
pub(super) fn half(bits: u16) -> f32 {
    static WORTH: OnceLock<Vec<f32>> = OnceLock::new();
    let worth = WORTH.get_or_init(|| {
        let one = |bits: u16| {
            let (exponent, fraction) = ((bits >> 10 & 31) as i32, (bits & 1023) as f32);
            match (bits >> 15, exponent) {
                (1, _) => 0.0,
                (_, 0) => fraction * 2f32.powi(-24),
                (_, 31) => 65408.0,
                _ => (1.0 + fraction / 1024.0) * 2f32.powi(exponent - 15),
            }
        };
        (0..=u16::MAX).map(one).collect()
    });
    worth[bits as usize]
}

/// Pack light: half floats, four to a pixel of which three count, into four
/// bytes, as the graphics hardware defines `Rgb9e5Ufloat`.
fn squeeze(halves: &[u8]) -> Vec<u8> {
    let pack = |px: &[u8; 8]| {
        let c = [0, 2, 4].map(|i| half(u16::from_le_bytes([px[i], px[i + 1]])));
        let most = c[0].max(c[1]).max(c[2]);
        if most <= 0.0 {
            return [0; 4];
        }
        // The power of two just above the brightest channel, which then
        // has nine bits to itself and the others what that leaves them.
        let mut e = ((most.to_bits() >> 23) as i32 - 126).max(-15);
        if (most * 2f32.powi(9 - e)).round() >= 512.0 {
            e += 1;
        }
        let scale = 2f32.powi(9 - e);
        let [r, g, b] = c.map(|v| (v * scale).round() as u32);
        (r | g << 9 | b << 18 | ((e + 15) as u32) << 27).to_le_bytes()
    };
    halves.as_chunks::<8>().0.iter().flat_map(pack).collect()
}

/// The part of the picture that has album art in it, going by the last
/// channel of `Layers::uv`, with a little to spare: x, y, width, height.
fn covered(uv: &[u8], w: u32, h: u32) -> [u32; 4] {
    let (mut lo, mut hi) = ([w, h], [0, 0]);
    for (y, row) in uv.chunks_exact(w as usize * 8).enumerate() {
        let shows = |px: &[u8]| px[6..8] != [0, 0];
        let Some(first) = row.chunks_exact(8).position(shows) else { continue };
        let last = row.chunks_exact(8).rposition(shows).unwrap_or(first);
        lo = [lo[0].min(first as u32), lo[1].min(y as u32)];
        hi = [hi[0].max(last as u32), y as u32];
    }
    if lo[0] >= w {
        return [0, 0, 1, 1];
    }
    let (x, y) = (lo[0].saturating_sub(2), lo[1].saturating_sub(2));
    [x, y, (hi[0] + 3).min(w) - x, (hi[1] + 3).min(h) - y]
}

/// Cut a rectangle out of a picture of `N` bytes a pixel, `w` pixels wide.
fn cut<const N: usize>(px: &[u8], w: u32, [x, y, cw, ch]: [u32; 4]) -> Vec<u8> {
    let row = |i: u32| ((i * w + x) as usize * N)..((i * w + x + cw) as usize * N);
    (y..y + ch).flat_map(|i| px[row(i)].iter().copied()).collect()
}

fn shrink(gpu: &Gpu, tex: &Tex) -> Vec<u8> {
    squeeze(&gpu.read_raw(tex, 8))
}

// MARK: Files

/// Much of what is kept is empty, so runs of empty pixels are stored as a
/// count. `N` is the bytes in a pixel.
fn pack<const N: usize>(out: &mut Vec<u8>, data: &[u8]) {
    let px: &[[u8; N]] = bytemuck::cast_slice(data);
    let mut i = 0;
    while i < px.len() {
        let zeros = px[i..].iter().take_while(|p| **p == [0; N]).count();
        i += zeros;
        let solid = px[i..].windows(2).position(|w| w[0] == [0; N] && w[1] == [0; N]).unwrap_or(px.len() - i);
        out.extend_from_slice(&(zeros as u32).to_le_bytes());
        out.extend_from_slice(&(solid as u32).to_le_bytes());
        out.extend_from_slice(bytemuck::cast_slice(&px[i..i + solid]));
        i += solid;
    }
}

fn unpack<const N: usize>(input: &mut &[u8], pixels: usize) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(pixels * N);
    while out.len() < pixels * N {
        let zeros = u32::from_le_bytes(input.get(..4)?.try_into().ok()?) as usize;
        let solid = u32::from_le_bytes(input.get(4..8)?.try_into().ok()?) as usize * N;
        *input = &input[8..];
        if out.len() + zeros * N + solid > pixels * N {
            return None;
        }
        out.resize(out.len() + zeros * N, 0);
        out.extend_from_slice(input.get(..solid)?);
        *input = &input[solid..];
    }
    Some(out)
}

/// Plain numbers, as they lie in memory.
fn put<T: Pod>(out: &mut Vec<u8>, value: &T) {
    out.extend_from_slice(bytemuck::bytes_of(value));
}

fn take<T: Pod>(input: &mut &[u8]) -> Option<T> {
    let value = bytemuck::pod_read_unaligned(input.get(..size_of::<T>())?);
    *input = &input[size_of::<T>()..];
    Some(value)
}

/// `Look`, number by number.
fn numbers(look: &Look) -> [f32; 9] {
    [look.exposure, look.contrast, look.saturation, look.bloom, look.vignette, look.grain, look.white[0], look.white[1], look.white[2]]
}

fn look([exposure, contrast, saturation, bloom, vignette, grain, r, g, b]: [f32; 9]) -> Look {
    Look { exposure, contrast, saturation, bloom, vignette, grain, white: [r, g, b] }
}

/// Write a file beside its final name and then move it there, so that a
/// crash cannot leave half of one to be read back later. The disk is slow,
/// so this is done on another thread.
fn write(path: PathBuf, bytes: Vec<u8>) {
    std::thread::spawn(move || {
        let part = path.with_extension("part");
        let done = std::fs::File::create(&part).and_then(|mut f| f.write_all(&bytes)).and_then(|_| std::fs::rename(&part, &path));
        if let Err(e) = done {
            crate::log::warn(&format!("could not keep the bake: {e}"));
        }
        path.parent().map(prune);
    });
}

fn read(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.read_to_end(&mut bytes).ok()?;
    // Touched, so the rooms used most recently are the ones kept.
    let _ = std::fs::File::options().append(true).open(path).and_then(|f| f.set_modified(std::time::SystemTime::now()));
    Some(bytes)
}

/// A room is two files, because its arm is done long after its picture.
const PICTURE: &str = "bake";
const ARM: &str = "arm";

/// Clear out rooms not visited for the longest time, and any that were left
/// by an older Spindle, which can never be read again.
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut rooms = vec![];
    for path in entries.flatten().map(|e| e.path()) {
        match path.extension().and_then(|x| x.to_str()) {
            Some(PICTURE | ARM) => {}
            _ => continue,
        }
        let mut magic = [0u8; 8];
        let ours = std::fs::File::open(&path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == MAGIC;
        if !ours {
            let _ = std::fs::remove_file(&path);
        } else if path.extension().is_some_and(|x| x == PICTURE) {
            let used = path.metadata().and_then(|m| m.modified()).ok();
            rooms.push((used, path));
        }
    }
    rooms.sort();
    let extra = rooms.len().saturating_sub(KEEP);
    for (_, path) in rooms.into_iter().take(extra) {
        let _ = std::fs::remove_file(path.with_extension(ARM));
        let _ = std::fs::remove_file(path);
    }
}

// MARK: Keeping and finding

/// Whether this room has been baked and kept, arm and all.
pub fn has(key: &str) -> bool {
    dir().is_some_and(|d| [PICTURE, ARM].iter().all(|kind| d.join(key).with_extension(kind).exists()))
}

/// Keep a finished picture, and give it back in the space it takes from now
/// on. The arm is kept apart: see `keep_arm`.
pub fn keep(gpu: &Gpu, key: &str, room: &Room) -> Layers {
    let (small, bytes) = close(gpu, room);
    if let Some(dir) = dir() {
        write(dir.join(key).with_extension(PICTURE), bytes);
    }
    small
}

/// Keep the arm of a room in all the places it was traced, and give it back
/// in the space it takes from now on.
pub fn keep_arm(gpu: &Gpu, key: &str, keys: &[Arc<Key>]) -> Vec<Arc<Key>> {
    let (small, bytes) = close_arm(gpu, keys);
    if let Some(dir) = dir() {
        write(dir.join(key).with_extension(ARM), bytes);
    }
    small
}

/// A room baked earlier, if there is one: complete, or without its arm if
/// the bake was cut short before that was done.
pub fn find(gpu: &Gpu, key: &str) -> Option<Room> {
    let path = dir()?.join(key);
    let mut room = open(gpu, &read(&path.with_extension(PICTURE))?)?;
    room.keys = read(&path.with_extension(ARM)).and_then(|bytes| open_arm(gpu, &bytes)).unwrap_or_default();
    Some(room)
}

/// All but the arm of a room, as it will be shown and as it will be written.
fn close(gpu: &Gpu, room: &Room) -> (Layers, Vec<u8>) {
    let (w, h) = (room.layers.w, room.layers.h);
    let uv = gpu.read_raw(&room.layers.uv, 8);
    let covers = covered(&uv, w, h);
    let uv = cut::<8>(&uv, w, covers);
    let art = cut::<4>(&shrink(gpu, &room.layers.art), w, covers);
    let base = shrink(gpu, &room.layers.base);
    let small = hang(gpu, (w, h), covers, [&base, &art, &uv]);

    let mut out = Vec::with_capacity(base.len() + art.len() + uv.len() / 2);
    out.extend_from_slice(MAGIC);
    put(&mut out, &[w, h]);
    put(&mut out, &covers);
    put(&mut out, &numbers(&room.look));
    put(&mut out, &room.rig.plan);
    put(&mut out, &(room.rig.corners.len() as u32));
    out.extend_from_slice(bytemuck::cast_slice(&room.rig.corners));
    pack::<2>(&mut out, &gpu.read_raw(&room.rig.ground, 2));
    pack::<4>(&mut out, &base);
    pack::<4>(&mut out, &art);
    pack::<8>(&mut out, &uv);
    (small, out)
}

fn hang(gpu: &Gpu, (w, h): (u32, u32), covers: [u32; 4], [base, art, uv]: [&[u8]; 3]) -> Layers {
    let [_, _, cw, ch] = covers;
    Layers { w, h, covers, base: gpu.flat(w, h, LIGHT, base), art: gpu.flat(cw, ch, LIGHT, art), uv: gpu.flat(cw, ch, HDR, uv) }
}

fn close_arm(gpu: &Gpu, keys: &[Arc<Key>]) -> (Vec<Arc<Key>>, Vec<u8>) {
    let mut out = MAGIC.to_vec();
    put(&mut out, &(keys.len() as u32));
    let small = keys.iter().map(|k| {
        let (own, shade) = (shrink(gpu, &k.own), shrink(gpu, &k.shade));
        put(&mut out, &[k.pose.yaw, k.pose.lift]);
        put(&mut out, &[k.at[0], k.at[1], k.own.w, k.own.h, k.shade.w, k.shade.h]);
        pack::<4>(&mut out, &own);
        pack::<4>(&mut out, &shade);
        let own = gpu.flat(k.own.w, k.own.h, LIGHT, &own);
        Arc::new(Key { pose: k.pose, at: k.at, own, shade: gpu.flat(k.shade.w, k.shade.h, LIGHT, &shade) })
    });
    let small = small.collect();
    (small, out)
}

fn open(gpu: &Gpu, bytes: &[u8]) -> Option<Room> {
    let mut input = bytes.strip_prefix(MAGIC)?;
    let [w, h] = take::<[u32; 2]>(&mut input)?;
    let covers = take::<[u32; 4]>(&mut input)?;
    let look = look(take(&mut input)?);
    let plan: arm::Plan = take(&mut input)?;
    let size = take::<u32>(&mut input)? as usize * 12;
    let corners = bytemuck::pod_collect_to_vec(input.get(..size)?);
    input = &input[size..];
    let ([_, _, rw, rh], [_, _, cw, ch]) = (plan.reach, covers);
    let ground = unpack::<2>(&mut input, (rw * rh) as usize)?;
    let base = unpack::<4>(&mut input, (w * h) as usize)?;
    let art = unpack::<4>(&mut input, (cw * ch) as usize)?;
    let uv = unpack::<8>(&mut input, (cw * ch) as usize)?;

    let layers = hang(gpu, (w, h), covers, [&base, &art, &uv]);
    let bloom = Arc::new(gpu.bloom(&layers, look.exposure));
    let rig = Arc::new(Rig::again(gpu, plan, corners, gpu.flat(rw, rh, arm::FAR, &ground)));
    Some(Room { layers: Arc::new(layers), bloom, look, rig, keys: vec![] })
}

fn open_arm(gpu: &Gpu, bytes: &[u8]) -> Option<Vec<Arc<Key>>> {
    let mut input = bytes.strip_prefix(MAGIC)?;
    let count = take::<u32>(&mut input)?;
    let one = |input: &mut &[u8]| {
        let [yaw, lift] = take::<[f32; 2]>(input)?;
        let [x, y, ow, oh, sw, sh] = take::<[u32; 6]>(input)?;
        let own = unpack::<4>(input, (ow * oh) as usize)?;
        let shade = unpack::<4>(input, (sw * sh) as usize)?;
        let (own, shade) = (gpu.flat(ow, oh, LIGHT, &own), gpu.flat(sw, sh, LIGHT, &shade));
        Some(Arc::new(Key { pose: ArmPose { yaw, lift }, at: [x, y], own, shade }))
    };
    (0..count).map(|_| one(&mut input)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::bake::{bake_now, develop_image, Quality, Stage};
    use crate::scene::{cover, presets, pressing};

    /// What is shown once a bake is done, and what is shown the next time,
    /// look the same, and as good as what was baked.
    #[test]
    fn a_room_comes_back_as_it_was() {
        // Tracing needs a GPU. Without one there is nothing to check.
        let Ok(gpu) = Gpu::new() else { return };
        let size = (320, 208);
        let stage = Stage::new(&gpu, &presets::get("daylight"), &pressing::black(), size);
        let (rest, groove) = (ArmPose::parked(), ArmPose::playing(0.0));
        let baked = bake_now(&gpu, &stage, &[rest, groove], Quality::DRAFT);
        let ((layers, picture), (keys, arm)) = (close(&gpu, &baked), close_arm(&gpu, &baked.keys));
        let kept = Room { layers: Arc::new(layers), keys, ..baked.clone() };
        let mut found = open(&gpu, &picture).expect("a picture");
        found.keys = open_arm(&gpu, &arm).expect("an arm");

        let art = gpu.art(&cover::cover("spindle", 64));
        for pose in [rest, groove, ArmPose { yaw: (rest.yaw + groove.yaw) / 2.0, lift: rest.lift }] {
            let [was, is, will_be] = [&baked, &kept, &found].map(|room| develop_image(&gpu, room, pose, [&art; 3], 0.4, size).rgba);
            let off = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            let (keeping, finding) = (off(&was, &is), off(&is, &will_be));
            assert!(keeping <= 3, "keeping it changed it by {keeping} levels");
            // The glow round what is bright is not kept but made afresh, and
            // from what was kept, which may round a number the other way.
            assert!(finding <= 1, "it is {finding} levels off the second time");
        }
        // Half a file is no file.
        assert!(open(&gpu, &picture[..picture.len() - 9]).is_none() && open_arm(&gpu, &arm[..arm.len() - 9]).is_none());
        assert!(open(&gpu, b"something else entirely").is_none());
    }

    #[test]
    fn packing() {
        // Two pixels of light, a long gap, one more: the gap costs nothing.
        let mut data = vec![0u8; 4 * 1000];
        data[..8].copy_from_slice(&[1; 8]);
        data[4 * 999..].copy_from_slice(&[2; 4]);
        let mut out = Vec::new();
        pack::<4>(&mut out, &data);
        assert!(out.len() < 64, "{} bytes", out.len());
        assert_eq!(unpack::<4>(&mut out.as_slice(), 1000).as_deref(), Some(data.as_slice()));
        // A file cut short is refused, not read past.
        assert_eq!(unpack::<4>(&mut &out[..out.len() - 1], 1000), None);
    }

    /// Light comes through being packed as good as unharmed, from a dark
    /// corner to the glint of the sun.
    #[test]
    fn squeezing() {
        // Back from four bytes, by the definition of the format.
        let open = |b: &[u8]| {
            let v = u32::from_le_bytes(b.try_into().unwrap());
            [0, 9, 18].map(|s| (v >> s & 511) as f32 * 2f32.powi((v >> 27) as i32 - 24))
        };
        for bits in (0..0x7c00u16).step_by(7) {
            let px = [bits, bits / 2, bits / 3, 0x3c00];
            let small = squeeze(bytemuck::cast_slice(&px));
            let (want, got) = ([px[0], px[1], px[2]].map(half), open(&small));
            for (a, b) in want.iter().zip(got) {
                assert!((a - b).abs() <= want[0] / 510.0 + 2f32.powi(-24), "{want:?} became {got:?}");
            }
        }
        assert_eq!(half(0x3c00), 1.0);
        assert_eq!(squeeze(&[0; 16]), [0; 8]);
    }

    #[test]
    fn cropping() {
        // Art in two pixels of a picture of 12 by 8.
        let mut uv = vec![0u8; 12 * 8 * 8];
        for (x, y) in [(4, 3), (7, 5)] {
            uv[(y * 12 + x) * 8 + 7] = 1;
        }
        let part = covered(&uv, 12, 8);
        assert_eq!(part, [2, 1, 8, 7]);
        let small = cut::<8>(&uv, 12, part);
        assert_eq!(small.len(), 8 * 7 * 8);
        assert_eq!(small.chunks(8).filter(|px| px[7] == 1).count(), 2);
        assert_eq!(covered(&[0; 12 * 8 * 8], 12, 8), [0, 0, 1, 1]);
    }
}

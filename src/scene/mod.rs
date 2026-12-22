//! Stages the room: camera, light, desk, deck and dressing.
//!
//! A scene is pure data until `build` turns it into triangles and lights.
//! All of the object detail lives in `deck` and `props`; what is left here
//! is composition, which is the part worth being able to read in one sitting.

pub mod cover;
pub mod deck;
pub mod mats;
pub mod presets;
pub mod pressing;
pub mod props;
pub mod time;

use crate::render::gpu::{Camera, Image, LightRaw, Look, MatRaw};
use crate::render::mesh::*;
use deck::{ArmPose, Deck};
use glam::{vec3, Mat4, Vec3};
use mats::{lin, Mats, Rgb};
use pressing::Pressing;

/// The colour of a room, as one decision instead of seven.
///
/// Each one follows the shape interior designers use: a dominant neutral
/// covering most of the frame, a secondary that carries the furniture, and
/// a small accent that appears only in details.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub name: &'static str,
    /// The dominant surface: wall paint.
    pub wall: Rgb,
    /// The secondary: timber, dark and light of the grain.
    pub desk: (Rgb, Rgb),
    /// How much varnish is on it, 0 bare to 1 mirror.
    pub desk_gloss: f32,
    /// The deck's body: veneer if `plinth_wood` is set, lacquer otherwise.
    pub plinth: Rgb,
    pub plinth_wood: Option<(Rgb, Rgb)>,
    pub metal: Rgb,
    /// The ten per cent: the cartridge, the power light, small warm points.
    pub accent: Rgb,
    pub foliage: Rgb,
    pub pot: Rgb,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    /// Direction toward the sun. Only the direction matters.
    pub from: Vec3,
    pub color: Rgb,
    pub strength: f32,
    /// Angular radius in radians. The real sun is 0.0047; haze makes it more.
    pub soft: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Window {
    /// Six panes of glass.
    Panes,
    /// Louvred shutters, tilted by this many radians. Broad slats, because
    /// the stripes of a narrow blind dissolve before they reach the wall.
    Blinds(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lighting {
    pub sun: Option<Sun>,
    pub window: Window,
    /// Which wall the window is in when there is no sun to decide it.
    pub side: f32,
    /// Brightness of the sky seen through the window.
    pub sky: Rgb,
    /// A second, unseen window behind the camera.
    pub fill: Rgb,
    /// Brightness of the lamp's bulb, where the scene has a lamp.
    pub lamp: Rgb,
}

/// Where a block of text sits on screen, as fractions from the top left.
/// Every scene puts its furniture somewhere different, so each names its
/// own clear wall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextPlacement {
    pub x: f32,
    pub y: f32,
    pub align: Align,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Leading,
    Center,
    Trailing,
}

/// What else is in the room. A deck alone on a desk reads as a product
/// shot; the clutter is what makes it somebody's room.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Dressing {
    pub sleeve: bool,
    /// Show the sleeve in a wooden cradle rather than propped on the wall.
    pub sleeve_stand: bool,
    pub stack: bool,
    pub framed_art: bool,
    pub lamp: bool,
    pub plant: bool,
    /// A second, larger plant. For rooms where the green is the point.
    pub big_plant: bool,
    pub headphones: bool,
    pub books: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub id: &'static str,
    pub name: &'static str,
    pub tagline: &'static str,
    pub palette: Palette,
    pub cam_pos: Vec3,
    pub cam_target: Vec3,
    /// Horizontal field of view in degrees. Smaller means a longer lens and
    /// the flatter, more photographic perspective that comes with it.
    pub fov: f32,
    /// A real aperture on a real 35 mm frame: 2.8 is shallow, 8 is deep.
    pub fstop: f32,
    /// Tilt, in radians. A degree or two stops the frame feeling mechanical.
    pub roll: f32,
    /// Turn the deck off square. Nothing in a real room lines up with the
    /// camera, and perfect alignment reads as a diagram.
    pub deck_yaw: f32,
    pub light: Lighting,
    pub look: Look,
    pub lyrics: TextPlacement,
    pub dressing: Dressing,
}

/// A scene turned into things the renderer can use.
pub struct Built {
    pub fixed: Mesh,
    pub arm: Mesh,
    pub mats: Vec<MatRaw>,
    pub lights: Vec<LightRaw>,
    pub camera: Camera,
    pub atlas: Image,
    pub look: Look,
    pub deck_place: Mat4,
    pub arm_reach: Vec<Vec3>,
}

impl Built {
    pub fn arm_matrix(&self, pose: ArmPose) -> Mat4 {
        self.deck_place * mv(deck::PIVOT.x, deck::ARM_Y, deck::PIVOT.y) * pose.local()
    }
}

pub const WALL_Z: f32 = -0.56;
const SIDE_X: f32 = 1.75;
const CEIL_Y: f32 = 3.0;
const FLOOR_Y: f32 = -0.76;
const FRONT_Z: f32 = 3.3;

fn slab(mesh: &mut Mesh, lo: Vec3, hi: Vec3, mat: u32) {
    let size = hi - lo;
    let centre = (lo + hi) * 0.5;
    let edge = (size.min_element() * 0.2).min(0.002);
    mesh.put(cbox(size.x, size.y, size.z, edge, mat), mv(centre.x, centre.y, centre.z));
}

/// Where the tonearm's shadow falls under the sun, given the corners of
/// the arm. A low sun carries it well clear of the arm itself, and that
/// part of the picture changes with the arm as surely as the arm does.
/// `place` is where the deck stands.
///
/// Only the sun is followed. The sheets of sky and fill throw nothing sharp
/// enough to see. A lamp's light comes in so low across the deck that where
/// its shadows end cannot be told without tracing them: followed the same
/// way, it trebled the patch in the lamp-lit rooms to mend a sliver.
fn shadows(points: &[Vec3], lights: &[LightRaw], place: Mat4) -> Vec<Vec3> {
    // Past this a shadow has run off the desk, or out of anyone's notice.
    const FAR: f32 = 0.7;
    let to_deck = place.inverse();
    let mut out = vec![];
    for light in lights.iter().filter(|light| light.pos[3] == 0.0) {
        let sun = Vec3::from_slice(&light.pos[..3]);
        if sun.y <= 1e-3 {
            continue;
        }
        for p in points.iter().filter(|p| p.y > deck::PLINTH_TOP) {
            // Most of the shadow lands on the deck the arm stands on.
            let on_deck = *p - sun * ((p.y - deck::PLINTH_TOP) / sun.y);
            let local = to_deck.transform_point3(on_deck);
            if local.x.abs() <= deck::PLINTH_W * 0.5 && local.z.abs() <= deck::PLINTH_D * 0.5 {
                out.push(on_deck);
                continue;
            }
            // What misses the deck carries on down to the desk.
            let foot = vec3(p.x, 0.0, p.z);
            let fall = *p - sun * (p.y / sun.y);
            out.push(foot + (fall - foot).clamp_length_max(FAR));
        }
    }
    out
}

pub fn build(p: &Preset, pressing: &Pressing) -> Built {
    let mut m = Mats::default();
    let mut mesh = Mesh::new();
    let mut lights: Vec<LightRaw> = vec![];
    let pal = &p.palette;

    // MARK: Room

    let wall = m.add(mats::plaster(lin(pal.wall), 0.16));
    let ceiling = m.add(mats::plaster(lin([0.90, 0.89, 0.86]), 0.1));
    let trim = m.add(mats::lacquer(lin([0.88, 0.87, 0.84]), 0.42));
    let floor = m.add(mats::wood(lin(mats::scaled(pal.desk.0, 0.9)), lin(mats::scaled(pal.desk.1, 0.9)), 0.4, 0.5, 9.0));
    let desk_rough = 0.62 - 0.5 * pal.desk_gloss;
    let desk = m.add(mats::wood(lin(pal.desk.0), lin(pal.desk.1), desk_rough, 0.62, 1.0));

    // The desk, thick enough that its front edge reads as timber.
    mesh.put(rbox(3.3, 0.044, 1.31, 0.010, 0.0035, desk), mv(0.0, -0.044, 0.10));
    mesh.put(rbox(3.2, 0.085, 0.028, 0.004, 0.002, desk), mv(0.0, -0.129, 0.72));
    for sx in [-1.0, 1.0] {
        mesh.put(rbox(0.06, 0.72, 0.06, 0.006, 0.002, desk), mv(sx * 1.56, FLOOR_Y, 0.68));
    }

    slab(&mut mesh, vec3(-SIDE_X - 0.2, FLOOR_Y - 0.1, WALL_Z - 0.12), vec3(SIDE_X + 0.2, CEIL_Y + 0.1, WALL_Z), wall);
    slab(&mut mesh, vec3(-SIDE_X - 0.2, FLOOR_Y - 0.1, FRONT_Z), vec3(SIDE_X + 0.2, CEIL_Y + 0.1, FRONT_Z + 0.12), wall);
    slab(&mut mesh, vec3(-SIDE_X - 0.2, CEIL_Y, WALL_Z - 0.12), vec3(SIDE_X + 0.2, CEIL_Y + 0.12, FRONT_Z + 0.12), ceiling);
    slab(&mut mesh, vec3(-SIDE_X - 0.2, FLOOR_Y - 0.12, WALL_Z - 0.12), vec3(SIDE_X + 0.2, FLOOR_Y, FRONT_Z + 0.12), floor);
    // Skirting: a small thing that makes a plane read as a wall.
    slab(&mut mesh, vec3(-SIDE_X, FLOOR_Y, WALL_Z), vec3(SIDE_X, FLOOR_Y + 0.09, WALL_Z + 0.014), trim);

    // MARK: Window

    let sun_dir = p.light.sun.map(|s| s.from.normalize());
    let side = match sun_dir {
        Some(d) if d.x.abs() > 0.05 => d.x.signum(),
        _ => p.light.side,
    };
    let (hy, hz) = (0.80, 0.62);
    let aim = vec3(0.0, 0.08, -0.10);
    let (mut cy, mut cz) = (1.05, 0.75);
    if let Some(d) = sun_dir {
        if d.x.abs() > 0.05 {
            let t = (side * SIDE_X - aim.x) / d.x;
            cy = aim.y + d.y * t;
            cz = aim.z + d.z * t;
        }
    }
    cy = cy.clamp(FLOOR_Y + 0.85 + hy, CEIL_Y - 0.12 - hy);
    cz = cz.clamp(WALL_Z + hz + 0.20, FRONT_Z - hz - 0.2);
    let (x0, x1) = (side * SIDE_X, side * (SIDE_X + 0.16));
    let (xa, xb) = (x0.min(x1), x0.max(x1));
    slab(&mut mesh, vec3(xa, FLOOR_Y - 0.1, WALL_Z - 0.12), vec3(xb, cy - hy, FRONT_Z + 0.12), wall);
    slab(&mut mesh, vec3(xa, cy + hy, WALL_Z - 0.12), vec3(xb, CEIL_Y + 0.1, FRONT_Z + 0.12), wall);
    slab(&mut mesh, vec3(xa, cy - hy, WALL_Z - 0.12), vec3(xb, cy + hy, cz - hz), wall);
    slab(&mut mesh, vec3(xa, cy - hy, cz + hz), vec3(xb, cy + hy, FRONT_Z + 0.12), wall);
    // The opposite wall is plain.
    slab(&mut mesh, vec3(-xb, FLOOR_Y - 0.1, WALL_Z - 0.12), vec3(-xa, CEIL_Y + 0.1, FRONT_Z + 0.12), wall);

    // What the light arrives through. Bare, a window is a spotlight; with
    // glazing bars or slats across it, it is a room.
    let bar = |mesh: &mut Mesh, lo: Vec3, hi: Vec3| {
        let (a, b) = (vec3(side * lo.x, lo.y, lo.z), vec3(side * hi.x, hi.y, hi.z));
        slab(mesh, a.min(b), a.max(b), trim);
    };
    let (f0, f1) = (SIDE_X + 0.05, SIDE_X + 0.11);
    bar(&mut mesh, vec3(SIDE_X - 0.01, cy - hy - 0.03, cz - hz - 0.05), vec3(SIDE_X + 0.16, cy - hy + 0.03, cz + hz + 0.05));
    bar(&mut mesh, vec3(SIDE_X - 0.01, cy + hy - 0.03, cz - hz - 0.05), vec3(SIDE_X + 0.16, cy + hy + 0.03, cz + hz + 0.05));
    bar(&mut mesh, vec3(SIDE_X - 0.01, cy - hy, cz - hz - 0.03), vec3(SIDE_X + 0.16, cy + hy, cz - hz + 0.03));
    bar(&mut mesh, vec3(SIDE_X - 0.01, cy - hy, cz + hz - 0.03), vec3(SIDE_X + 0.16, cy + hy, cz + hz + 0.03));
    match p.light.window {
        Window::Panes => {
            bar(&mut mesh, vec3(f0, cy - hy, cz - 0.019), vec3(f1, cy + hy, cz + 0.019));
            for k in [-1.0, 1.0] {
                let y = cy + k * hy / 3.0;
                bar(&mut mesh, vec3(f0, y - 0.016, cz - hz), vec3(f1, y + 0.016, cz + hz));
            }
        }
        Window::Blinds(tilt) => {
            let blind = m.add(mats::lacquer(lin([0.86, 0.85, 0.82]), 0.5));
            let pitch = 0.088;
            let n = (2.0 * hy / pitch) as i32;
            for i in 0..n {
                let y = cy - hy + (i as f32 + 0.5) * pitch;
                mesh.put(
                    cbox(0.085, 0.006, 2.0 * hz, 0.002, blind),
                    mv(side * (SIDE_X + 0.06), y, cz) * rot_z(side * tilt),
                );
            }
        }
    }

    if let Some(s) = p.light.sun {
        let d = s.from.normalize();
        let c = lin(s.color);
        lights.push(LightRaw {
            pos: [d.x, d.y, d.z, 0.0],
            u: [0.0, 0.0, 0.0, s.soft],
            v: [0.0; 4],
            color: [c[0] * s.strength, c[1] * s.strength, c[2] * s.strength, 0.0],
        });
    }
    // The sky, as a sheet of light filling the window.
    if p.light.sky.iter().sum::<f32>() > 0.0 {
        lights.push(LightRaw {
            pos: [side * (SIDE_X + 0.15), cy, cz, 1.0],
            u: [0.0, 0.0, side * hz, 0.0],
            v: [0.0, hy, 0.0, 0.0],
            color: [p.light.sky[0], p.light.sky[1], p.light.sky[2], 0.0],
        });
    }
    if p.light.fill.iter().sum::<f32>() > 0.0 {
        lights.push(LightRaw {
            pos: [-side * 0.5, 1.25, FRONT_Z - 0.02, 1.0],
            u: [-1.1, 0.0, 0.0, 0.0],
            v: [0.0, 0.8, 0.0, 0.0],
            color: [p.light.fill[0], p.light.fill[1], p.light.fill[2], 0.0],
        });
    }

    // MARK: Deck

    let place = rot_y(p.deck_yaw);
    let finish = deck::Finish {
        wood: pal.plinth_wood.map(|(a, b)| (lin(a), lin(b))),
        plinth: lin(pal.plinth),
        metal: lin(pal.metal),
        accent: lin(pal.accent),
        vinyl: lin(pressing.color),
        translucent: pressing.translucent,
    };
    let d = Deck::build(place, &finish, &mut m);
    mesh.add(&d.fixed, Mat4::IDENTITY);

    // MARK: Dressing

    let mut props = props::Props { mesh: &mut mesh, m: &mut m, pal, vinyl: lin(pressing.color) };
    let dr = &p.dressing;
    if dr.sleeve {
        if dr.sleeve_stand {
            props.sleeve_stand(mv(-0.425, 0.0, -0.235) * rot_y(0.10));
        } else {
            props.sleeve_leaning(mv(-0.400, 0.0, -0.30) * rot_y(0.30));
        }
    }
    if dr.stack {
        props.stack(mv(0.478, 0.0, 0.192) * rot_y(-0.44));
    }
    if dr.plant {
        // Far enough along that no leaf reaches the sleeve.
        props.plant(mv(-0.865, 0.0, -0.270));
    }
    if dr.big_plant {
        props.big_plant(mv(0.660, 0.0, -0.270) * rot_y(0.6));
    }
    if dr.books {
        props.books(mv(0.475, 0.0, -0.330) * rot_y(0.14));
    }
    if dr.headphones {
        props.headphones(mv(-0.512, 0.0, 0.150) * rot_y(0.95));
    }
    if dr.framed_art {
        props.framed_art(mv(0.300, 0.440, WALL_Z) , 0.250, 0.310);
    }
    if dr.lamp {
        let bulb = props.lamp(mv(0.600, 0.0, -0.270));
        let c = p.light.lamp;
        lights.push(LightRaw { pos: [bulb.x, bulb.y, bulb.z, 2.0], u: [0.0, 0.0, 0.0, 0.026], v: [0.0; 4], color: [c[0], c[1], c[2], 0.0] });
    }

    let focal = 0.018 / (p.fov.to_radians() * 0.5).tan();
    let camera = Camera { pos: p.cam_pos, target: p.cam_target, fov: p.fov, roll: p.roll, lens: focal / (2.0 * p.fstop) };

    let mut arm_reach = d.arm_reach();
    let cast = shadows(&arm_reach, &lights, place);
    arm_reach.extend(cast);

    Built {
        fixed: mesh.finish(),
        arm_reach,
        arm: d.arm,
        mats: m.0,
        lights,
        camera,
        atlas: cover::atlas(),
        look: p.look,
        deck_place: place,
    }
}

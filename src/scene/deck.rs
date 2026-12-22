//! The turntable, in real millimetres.
//!
//! Honest dimensions matter more than they look: a 12-inch record is 0.30 m
//! across and a tonearm is 0.235 m from pivot to stylus, and once those are
//! right the light and the perspective fall into place without fudging.

use super::mats::{self, Mats, Rgb};
use crate::render::mesh::*;
use glam::{vec3, Mat4, Vec2, Vec3};
use std::f32::consts::PI;

pub const RECORD_R: f32 = 0.1495;
pub const RECORD_T: f32 = 0.0019;
pub const LABEL_R: f32 = 0.0505;
pub const MAT_R: f32 = 0.1510;
pub const MAT_T: f32 = 0.0022;
pub const PLATTER_R: f32 = 0.1545;
pub const PLATTER_H: f32 = 0.0205;
pub const PLATTER_GAP: f32 = 0.0035;

pub const PLINTH_W: f32 = 0.445;
pub const PLINTH_H: f32 = 0.052;
pub const PLINTH_D: f32 = 0.358;
pub const FOOT_H: f32 = 0.016;
pub const PLINTH_TOP: f32 = FOOT_H + PLINTH_H;
pub const PLATTER_TOP: f32 = PLINTH_TOP + PLATTER_GAP + PLATTER_H;
pub const RECORD_TOP: f32 = PLATTER_TOP + MAT_T + RECORD_T;

pub const ARM_LEN: f32 = 0.235;
/// Height of the arm tube's axis: a cartridge's depth above the record.
pub const ARM_Y: f32 = RECORD_TOP + 0.0205;
/// Where the platter's axis stands, relative to the deck's centre (x, z).
pub const SPINDLE: Vec2 = Vec2::new(-0.048, 0.012);
/// Where the tonearm is bolted down.
pub const PIVOT: Vec2 = Vec2::new(0.157, -0.122);
/// Where the stylus sits when the arm is off the record.
pub const PARK_R: f32 = RECORD_R + 0.055;
pub const LEAD_IN_R: f32 = 0.1430;
pub const RUN_OUT_R: f32 = 0.0580;
/// How far the arm is tipped up lying in its cradle, in radians.
pub const LIFT: f32 = 0.030;
/// And how far it is raised to swing clear of the cradle and the record.
pub const RAISED: f32 = 0.052;

/// Solve the pivot angle that lands the stylus `radius` from the spindle.
///
/// Pivot, spindle and stylus form a triangle with two known sides, so the
/// law of cosines gives the angle outright, and the arc the arm sweeps is
/// then the one a real arm sweeps: about 21 degrees across a side.
pub fn arm_yaw(radius: f32) -> f32 {
    let d = SPINDLE - PIVOT;
    let dist = d.length();
    let c = (ARM_LEN * ARM_LEN + dist * dist - radius * radius) / (2.0 * ARM_LEN * dist);
    (-d.x).atan2(-d.y) + c.clamp(-1.0, 1.0).acos()
}

/// Where the arm is: how far round it has swung, and how far it is tipped
/// up off the record. Radians, both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmPose {
    pub yaw: f32,
    pub lift: f32,
}

impl ArmPose {
    /// Resting in its cradle.
    pub fn parked() -> ArmPose {
        ArmPose { yaw: arm_yaw(PARK_R), lift: LIFT }
    }

    /// In the groove, some fraction of the way through a side.
    pub fn playing(t: f32) -> ArmPose {
        let r = LEAD_IN_R - t.clamp(0.0, 1.0) * (LEAD_IN_R - RUN_OUT_R);
        ArmPose { yaw: arm_yaw(r), lift: 0.0 }
    }

    pub fn local(self) -> Mat4 {
        rot_y(self.yaw) * rot_x(self.lift)
    }
}

pub struct Finish {
    /// Dark and light of the veneer, or `None` for a lacquered plinth.
    pub wood: Option<(Rgb, Rgb)>,
    pub plinth: Rgb,
    pub metal: Rgb,
    pub accent: Rgb,
    pub vinyl: Rgb,
    pub translucent: bool,
}

pub struct Deck {
    /// Everything that never moves, already placed in the room.
    pub fixed: Mesh,
    /// The arm, modelled about its own bearing and pointing down -Z.
    pub arm: Mesh,
    /// Puts the deck in the room.
    pub place: Mat4,
}

impl Deck {
    /// The arm's bearing in the room, with the arm turned to `pose`.
    pub fn arm_matrix(&self, pose: ArmPose) -> Mat4 {
        self.place * mv(PIVOT.x, ARM_Y, PIVOT.y) * pose.local()
    }

    /// The volume the arm and its shadow can occupy, as corner points, so
    /// the part of the picture it can change is known in advance.
    pub fn arm_reach(&self) -> Vec<Vec3> {
        let mut pts = vec![];
        for pose in [ArmPose::parked(), ArmPose::playing(0.0), ArmPose::playing(1.0)] {
            let m = self.arm_matrix(pose);
            for z in [0.085, -0.255] {
                for x in [-0.03, 0.03] {
                    pts.push(m.transform_point3(vec3(x, 0.024, z)));
                    let low = m.transform_point3(vec3(x, 0.0, z));
                    pts.push(vec3(low.x, 0.0, low.z));
                }
            }
        }
        pts
    }

    pub fn build(place: Mat4, f: &Finish, m: &mut Mats) -> Deck {
        let spindle = place.transform_point3(vec3(SPINDLE.x, 0.0, SPINDLE.y));
        let along = place.transform_vector3(Vec3::X);

        let plinth = match f.wood {
            Some((dark, light)) => m.add(mats::wood(dark, light, 0.34, 1.15, 3.0)),
            None => m.add(mats::lacquer(f.plinth, 0.30)),
        };
        let alu = m.add(mats::turned(f.metal, 0.30, spindle));
        let alu_brushed = m.add(mats::brushed(f.metal, 0.28, along));
        let polished = m.add(mats::metal(mats::scaled(f.metal, 1.02), 0.14));
        let rubber = m.add(mats::plain([0.022, 0.022, 0.024], 0.72));
        let felt = m.add(mats::felt([0.035, 0.035, 0.038], 5200.0));
        let black = m.add(mats::lacquer([0.018, 0.018, 0.020], 0.36));
        let vinyl = m.add(mats::vinyl(f.vinyl, spindle, 5.0, if f.translucent { 0.22 } else { 0.0 }));
        let label = m.add(mats::art(0, 0.62, Some((spindle, LABEL_R))));
        let accent = m.add(mats::lacquer(f.accent, 0.32));
        let led = m.add(mats::glow(f.accent, 9.0));

        let mut d = Mesh::new();

        // Feet: a machined cup on a rubber ring.
        for (x, z) in [(-0.180, -0.138), (0.180, -0.138), (-0.180, 0.138), (0.180, 0.138)] {
            d.put(turned(&[(0.0, 0.0), (0.0195, 0.0), (0.0195, 0.0035), (0.0, 0.0035)], 0.0008, 28, rubber), mv(x, 0.0, z));
            d.put(
                turned(&[(0.0, 0.0035), (0.021, 0.0035), (0.023, 0.0075), (0.023, FOOT_H), (0.0, FOOT_H)], 0.001, 32, polished),
                mv(x, 0.0, z),
            );
        }

        // Plinth. The big radius on its corners is the thing the eye reads
        // first; a box with square corners is a box.
        d.put(rbox(PLINTH_W, PLINTH_H, PLINTH_D, 0.016, 0.0028, plinth), mv(0.0, FOOT_H, 0.0));

        // Platter, with the groove a lathe leaves round its rim.
        let (r, g, h) = (PLATTER_R, PLINTH_TOP + PLATTER_GAP, PLATTER_H);
        d.put(
            turned(
                &[
                    (0.0, g),
                    (r - 0.0028, g),
                    (r, g + 0.0028),
                    (r, g + 0.0082),
                    (r - 0.0011, g + 0.0090),
                    (r - 0.0011, g + 0.0104),
                    (r, g + 0.0112),
                    (r, g + h - 0.0016),
                    (r - 0.0016, g + h),
                    (0.0, g + h),
                ],
                0.00035,
                128,
                alu,
            ),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );
        // The bearing the platter rides on, visible as a dark line beneath it.
        d.put(
            turned(&[(0.0, PLINTH_TOP), (0.060, PLINTH_TOP), (0.060, g + 0.001), (0.0, g + 0.001)], 0.0005, 48, black),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );
        d.put(
            turned(
                &[(0.0, PLATTER_TOP), (MAT_R, PLATTER_TOP), (MAT_R, PLATTER_TOP + MAT_T), (0.0, PLATTER_TOP + MAT_T)],
                0.0007,
                96,
                felt,
            ),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );

        // The record: flat playing surface, a raised bead at the rim.
        let (yb, yt) = (PLATTER_TOP + MAT_T, RECORD_TOP);
        d.put(
            turned(
                &[
                    (0.0036, yb),
                    (RECORD_R - 0.0007, yb),
                    (RECORD_R, yb + 0.0009),
                    (RECORD_R - 0.0006, yt + 0.00028),
                    (RECORD_R - 0.0032, yt + 0.00028),
                    (RECORD_R - 0.0048, yt),
                    (LABEL_R + 0.0004, yt),
                    (0.0036, yt),
                ],
                0.00022,
                160,
                vinyl,
            ),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );
        d.put(
            lathe(&[(LABEL_R, yt + 0.00007), (0.0037, yt + 0.00007)], 96, label),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );
        d.put(
            turned(&[(0.0, yb), (0.0036, yb), (0.0036, yt + 0.0085), (0.0017, yt + 0.0112), (0.0, yt + 0.0112)], 0.0009, 24, polished),
            mv(SPINDLE.x, 0.0, SPINDLE.y),
        );

        // Arm base and pillar.
        let (px, pz) = (PIVOT.x, PIVOT.y);
        let top = PLINTH_TOP;
        d.put(
            turned(&[(0.0, top), (0.031, top), (0.031, top + 0.0045), (0.021, top + 0.0062), (0.0, top + 0.0062)], 0.0007, 56, alu_brushed),
            mv(px, 0.0, pz),
        );
        d.put(
            turned(
                &[(0.0, top + 0.006), (0.0105, top + 0.006), (0.0105, ARM_Y - 0.021), (0.0, ARM_Y - 0.021)],
                0.0008,
                32,
                black,
            ),
            mv(px, 0.0, pz),
        );
        // The yoke the bearing sits in.
        d.put(
            turned(
                &[
                    (0.0, ARM_Y - 0.022),
                    (0.0165, ARM_Y - 0.022),
                    (0.0165, ARM_Y - 0.0125),
                    (0.0135, ARM_Y - 0.0115),
                    (0.0, ARM_Y - 0.0115),
                ],
                0.001,
                40,
                alu_brushed,
            ),
            mv(px, 0.0, pz),
        );

        // The cradle, placed from the park angle so arm and rest cannot disagree.
        let yaw = arm_yaw(PARK_R);
        let rest_at = ARM_LEN - 0.040;
        let dir = vec3(-yaw.sin(), 0.0, -yaw.cos());
        let rest = vec3(px, 0.0, pz) + dir * rest_at;
        let rest_y = ARM_Y + LIFT * rest_at - 0.0046;
        d.put(turned(&[(0.0, top), (0.0085, top), (0.0085, top + 0.003), (0.0042, top + 0.0045), (0.0042, rest_y - 0.004), (0.0, rest_y - 0.004)], 0.0006, 24, black), mv(rest.x, 0.0, rest.z));
        let cradle = mv(rest.x, rest_y - 0.0045, rest.z) * rot_y(yaw);
        d.put(cbox(0.0155, 0.0045, 0.008, 0.0012, black), cradle * mv(0.0, 0.0022, 0.0));
        for sx in [-1.0, 1.0] {
            d.put(cbox(0.003, 0.0105, 0.008, 0.0011, black), cradle * mv(sx * 0.0064, 0.0075, 0.0));
        }

        // Cueing lever.
        let cue = vec3(px + 0.041, top, pz + 0.050);
        d.put(rbox(0.016, 0.011, 0.030, 0.004, 0.0015, black), mv(cue.x, cue.y, cue.z));
        d.put(
            tube(
                &[cue + vec3(0.0, 0.008, 0.006), cue + vec3(0.0, 0.019, 0.016), cue + vec3(0.0, 0.022, 0.030)],
                |_| 0.0017,
                10,
                true,
                polished,
            ),
            Mat4::IDENTITY,
        );
        d.put(turned(&[(0.0, 0.0), (0.0034, 0.0), (0.0034, 0.007), (0.0, 0.007)], 0.0014, 14, black), mv(cue.x, cue.y + 0.0195, cue.z + 0.030) * rot_x(PI * 0.5));

        // One knob, and a light to say it is on.
        let (kx, kz) = (-0.186, 0.141);
        d.put(
            turned(&[(0.0, top), (0.0150, top), (0.0150, top + 0.0012), (0.0128, top + 0.0022), (0.0128, top + 0.0128), (0.0, top + 0.0128)], 0.0011, 48, alu_brushed),
            mv(kx, 0.0, kz),
        );
        d.put(cbox(0.0011, 0.0006, 0.0085, 0.00025, black), mv(kx, top + 0.01305, kz - 0.0065) );
        d.put(turned(&[(0.0, top), (0.0019, top), (0.0019, top + 0.0007), (0.0, top + 0.0009)], 0.0003, 14, led), mv(kx + 0.030, 0.0, kz + 0.012));

        // Hinge blocks for a lid that is not there.
        for sx in [-1.0, 1.0] {
            d.put(rbox(0.034, 0.010, 0.013, 0.003, 0.0015, black), mv(sx * 0.150, top, -PLINTH_D * 0.5 + 0.0105));
        }

        // The arm itself.
        let mut a = Mesh::new();
        let arm_metal = m.add(mats::brushed(mats::scaled(f.metal, 0.98), 0.24, Vec3::Z));
        a.put(tube(&[vec3(0.0, 0.0, 0.034), vec3(0.0, 0.0, -0.204)], |t| 0.0046 - 0.0007 * t, 20, true, arm_metal), Mat4::IDENTITY);
        // Bearing block the tube passes through.
        a.put(turned(&[(0.0, -0.0105), (0.0118, -0.0105), (0.0118, 0.0095), (0.0085, 0.0118), (0.0, 0.0118)], 0.001, 36, black), Mat4::IDENTITY);
        // Counterweight on its stub.
        a.put(tube(&[vec3(0.0, 0.0, 0.030), vec3(0.0, 0.0, 0.080)], |_| 0.0030, 12, true, black), Mat4::IDENTITY);
        a.put(
            turned(
                &[(0.0, 0.0), (0.0165, 0.0), (0.0165, 0.0115), (0.0156, 0.0122), (0.0156, 0.0138), (0.0165, 0.0145), (0.0165, 0.030), (0.0, 0.030)],
                0.0014,
                44,
                black,
            ),
            mv(0.0, 0.0, 0.044) * rot_x(PI * 0.5),
        );
        // Headshell, cartridge, cantilever, stylus.
        a.put(cbox(0.0185, 0.0019, 0.047, 0.0007, black), mv(0.0, -0.0006, -0.2225));
        a.put(tube(&[vec3(0.0, 0.0, -0.198), vec3(0.0, 0.0, -0.208)], |_| 0.0054, 16, true, black), Mat4::IDENTITY);
        a.put(cbox(0.0165, 0.0150, 0.0235, 0.0016, accent), mv(0.0, -0.0091, -0.2265));
        a.put(cbox(0.0120, 0.0026, 0.0150, 0.0008, black), mv(0.0, -0.0178, -0.2290));
        a.put(tube(&[vec3(0.0, -0.0185, -0.2290), vec3(0.0, -0.0200, -0.2348)], |_| 0.00042, 6, true, polished), Mat4::IDENTITY);
        a.put(turned(&[(0.0, -0.00055), (0.0005, -0.0001), (0.0, 0.0004)], 0.0, 8, polished), mv(0.0, ARM_TIP, -ARM_LEN));
        for sx in [-1.0f32, 1.0] {
            a.put(turned(&[(0.0, 0.0), (0.0016, 0.0), (0.0016, 0.0012), (0.0, 0.0012)], 0.0003, 10, polished), mv(sx * 0.0064, 0.0004, -0.2265));
        }
        a.put(
            tube(
                &[vec3(0.009, -0.0004, -0.240), vec3(0.016, 0.0006, -0.2425), vec3(0.0225, 0.0040, -0.2440), vec3(0.0265, 0.0058, -0.2445)],
                |_| 0.0011,
                8,
                true,
                polished,
            ),
            Mat4::IDENTITY,
        );

        let mut fixed = Mesh::new();
        fixed.add(&d, place);
        Deck { fixed, arm: a.finish(), place }
    }
}

/// Height of the stylus tip in the arm's own space: exactly on the record.
const ARM_TIP: f32 = RECORD_TOP - ARM_Y;

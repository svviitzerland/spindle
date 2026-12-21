//! The scenes Spindle ships.
//!
//! Each one is a palette, a camera and where the light comes from. The room
//! is real: a window in a side wall with the sun and the sky behind it, and
//! everything else in the frame is that light bouncing. So a preset never
//! says how bright the shadows are; it says where the sun is.

use super::*;
use glam::vec3;

const WALNUT: (Rgb, Rgb) = ([0.250, 0.155, 0.098], [0.470, 0.315, 0.200]);
const OAK: (Rgb, Rgb) = ([0.520, 0.395, 0.250], [0.700, 0.570, 0.395]);
const ASH: (Rgb, Rgb) = ([0.640, 0.545, 0.410], [0.800, 0.715, 0.570]);
const ALUMINIUM: Rgb = [0.830, 0.820, 0.800];
const BRASS: Rgb = [0.830, 0.690, 0.420];
const TERRACOTTA: Rgb = [0.640, 0.400, 0.290];

/// Warm cream plaster, walnut, aluminium. The default room.
pub const LINEN: Palette = Palette {
    name: "Linen",
    wall: [0.800, 0.760, 0.690],
    desk: ([0.150, 0.100, 0.070], [0.275, 0.190, 0.130]),
    desk_gloss: 0.45,
    plinth: [0.415, 0.395, 0.355],
    plinth_wood: Some(WALNUT),
    metal: ALUMINIUM,
    accent: [0.920, 0.500, 0.190],
    foliage: [0.160, 0.330, 0.140],
    pot: TERRACOTTA,
};

/// Warm white. Never blue-white: that reads as a screen, not plaster.
pub const PAPER: Palette = Palette {
    name: "Paper",
    wall: [0.905, 0.893, 0.872],
    desk: ([0.175, 0.108, 0.065], [0.300, 0.195, 0.118]),
    desk_gloss: 0.72,
    plinth: [0.860, 0.850, 0.825],
    plinth_wood: None,
    metal: ALUMINIUM,
    accent: [0.920, 0.500, 0.190],
    foliage: [0.160, 0.330, 0.140],
    pot: TERRACOTTA,
};

/// Grey-green walls with pale oak and brass. Sage is a neutral that happens
/// to be green, which is why it carries a whole room without the room
/// becoming about the colour.
pub const SAGE: Palette = Palette {
    name: "Sage",
    wall: [0.618, 0.664, 0.566],
    desk: ([0.330, 0.240, 0.155], [0.470, 0.360, 0.240]),
    desk_gloss: 0.50,
    plinth: [0.528, 0.508, 0.462],
    plinth_wood: Some(OAK),
    metal: BRASS,
    accent: [0.930, 0.530, 0.200],
    foliage: [0.140, 0.290, 0.130],
    pot: [0.780, 0.760, 0.700],
};

/// Sun-faded clay. Chalky rather than saturated, with a muted green
/// companion in the planting to keep all that warmth from going flat.
pub const CLAY: Palette = Palette {
    name: "Clay",
    wall: [0.660, 0.440, 0.345],
    desk: ([0.285, 0.210, 0.148], [0.430, 0.330, 0.235]),
    desk_gloss: 0.48,
    plinth: [0.850, 0.810, 0.730],
    plinth_wood: None,
    metal: BRASS,
    accent: [0.950, 0.560, 0.220],
    foliage: [0.150, 0.310, 0.170],
    pot: [0.760, 0.730, 0.660],
};

/// Bright white, light ash, steel, and a lot of leaves. The green here is
/// mass rather than tint: the walls stay neutral and the planting supplies
/// all of the colour.
pub const CONSERVATORY: Palette = Palette {
    name: "Conservatory",
    wall: [0.890, 0.888, 0.866],
    desk: ([0.400, 0.300, 0.200], [0.540, 0.430, 0.300]),
    desk_gloss: 0.55,
    plinth: [0.500, 0.492, 0.468],
    plinth_wood: Some(ASH),
    metal: [0.800, 0.795, 0.780],
    accent: [0.900, 0.480, 0.180],
    foliage: [0.180, 0.360, 0.140],
    pot: TERRACOTTA,
};

/// One lamp against a dark room.
pub const EMBER: Palette = Palette {
    name: "Ember",
    wall: [0.420, 0.300, 0.230],
    desk: ([0.120, 0.075, 0.048], [0.215, 0.135, 0.085]),
    desk_gloss: 0.45,
    plinth: [0.395, 0.370, 0.325],
    plinth_wood: Some(WALNUT),
    metal: BRASS,
    accent: [0.980, 0.560, 0.220],
    foliage: [0.120, 0.215, 0.140],
    pot: TERRACOTTA,
};

/// Blue hour outside, a warm lamp inside. Warm and cool opposites intensify
/// each other, so neither has to be saturated to read.
pub const DUSK: Palette = Palette {
    name: "Dusk",
    wall: [0.470, 0.500, 0.560],
    desk: ([0.125, 0.085, 0.060], [0.215, 0.150, 0.105]),
    desk_gloss: 0.62,
    plinth: [0.060, 0.060, 0.066],
    plinth_wood: Some(WALNUT),
    metal: [0.800, 0.740, 0.620],
    accent: [0.980, 0.570, 0.230],
    foliage: [0.130, 0.260, 0.150],
    pot: [0.620, 0.600, 0.560],
};

/// Dark timber and black lacquer, for the view straight down.
pub const SLATE: Palette = Palette {
    name: "Slate",
    wall: [0.560, 0.520, 0.470],
    desk: ([0.140, 0.090, 0.058], [0.250, 0.165, 0.108]),
    desk_gloss: 0.52,
    plinth: [0.070, 0.070, 0.074],
    plinth_wood: None,
    metal: ALUMINIUM,
    accent: [0.920, 0.500, 0.190],
    foliage: [0.160, 0.330, 0.140],
    pot: TERRACOTTA,
};

const SKY: Rgb = [2.40, 2.85, 3.70];

fn daylight_from(from: Vec3, color: Rgb, strength: f32, window: Window) -> Lighting {
    // Slats need a harder sun than panes, or their stripes blur away.
    let soft = if matches!(window, Window::Blinds(_)) { 0.005 } else { 0.012 };
    Lighting {
        sun: Some(Sun { from, color, strength, soft }),
        window,
        side: -1.0,
        sky: SKY,
        fill: [1.10, 1.15, 1.25],
        lamp: [0.0; 3],
    }
}

fn top_left(x: f32, y: f32) -> TextPlacement {
    TextPlacement { x, y, align: Align::Leading }
}

pub fn all() -> Vec<Preset> {
    vec![daylight(), gallery(), sage(), clay(), conservatory(), dusk(), lamplight(), overhead()]
}

pub fn find(id: &str) -> Option<Preset> {
    all().into_iter().find(|p| p.id == id)
}

pub fn get(id: &str) -> Preset {
    find(id).unwrap_or_else(daylight)
}

/// Raking morning light, shot from near desk height on a long lens so the
/// arm and the label sit sharp against a soft room.
pub fn daylight() -> Preset {
    Preset {
        id: "daylight",
        name: "Daylight",
        tagline: "Morning, and the window is doing most of the work.",
        palette: LINEN,
        cam_pos: vec3(0.735, 0.272, 1.215),
        cam_target: vec3(-0.035, 0.090, 0.005),
        fov: 33.0,
        fstop: 6.3,
        roll: -0.012,
        deck_yaw: -0.038,
        light: daylight_from(vec3(-0.87, 0.80, 0.88), [1.0, 0.93, 0.82], 9.0, Window::Panes),
        look: Look { exposure: 0.55, ..Default::default() },
        // The deck sits right of centre with the sleeve beside it; the wall
        // above and left of both is the only space wide enough.
        lyrics: top_left(0.055, 0.125),
        dressing: Dressing { sleeve: true, stack: true, plant: true, books: true, ..Default::default() },
    }
}

/// A white room seen square on, with the blinds half open. The wall does
/// the work: bare plaster is dull, plaster with slats across it is the
/// whole picture.
pub fn gallery() -> Preset {
    Preset {
        id: "gallery",
        name: "Gallery",
        tagline: "A white room, a wooden desk, the blinds half open.",
        palette: PAPER,
        cam_pos: vec3(0.050, 0.460, 1.620),
        cam_target: vec3(0.000, 0.220, -0.020),
        fov: 42.0,
        fstop: 7.1,
        roll: -0.008,
        deck_yaw: -0.038,
        light: daylight_from(vec3(-0.95, 0.78, 1.06), [1.0, 0.95, 0.86], 9.0, Window::Blinds(0.55)),
        look: Look { exposure: 0.55, ..Default::default() },
        // Blinds cross the middle of the wall and the print hangs upper
        // right, so the text keeps to the quiet corner on the left.
        lyrics: top_left(0.05, 0.105),
        dressing: Dressing { sleeve: true, sleeve_stand: true, framed_art: true, ..Default::default() },
    }
}

/// Grey-green walls, pale oak, brass.
pub fn sage() -> Preset {
    Preset {
        id: "sage",
        name: "Sage",
        tagline: "Green walls, pale oak, and a quiet afternoon.",
        palette: SAGE,
        cam_pos: vec3(-0.605, 0.318, 1.265),
        cam_target: vec3(0.020, 0.108, 0.000),
        fov: 36.0,
        fstop: 6.3,
        roll: 0.010,
        deck_yaw: 0.046,
        light: daylight_from(vec3(0.92, 0.82, 0.92), [1.0, 0.94, 0.84], 9.0, Window::Panes),
        look: Look { exposure: 0.55, ..Default::default() },
        // The camera is round to the left here, which pushes the deck right
        // and leaves the upper wall open.
        lyrics: top_left(0.058, 0.115),
        dressing: Dressing { sleeve: true, sleeve_stand: true, plant: true, books: true, ..Default::default() },
    }
}

/// Sun-faded terracotta, late in the day. All that warmth needs a cool
/// companion or it goes flat, so the planting is the only green in frame
/// and it is doing a job.
pub fn clay() -> Preset {
    Preset {
        id: "clay",
        name: "Clay",
        tagline: "Terracotta plaster, low sun, one plant for balance.",
        palette: CLAY,
        cam_pos: vec3(0.235, 0.300, 1.325),
        cam_target: vec3(-0.020, 0.105, 0.000),
        fov: 38.0,
        fstop: 6.3,
        roll: -0.014,
        deck_yaw: -0.038,
        light: daylight_from(vec3(-1.04, 0.50, 0.88), [1.0, 0.80, 0.58], 8.0, Window::Blinds(0.35)),
        look: Look { exposure: 0.55, ..Default::default() },
        // Sleeve and planting take the left of frame, so the text crosses
        // to the bare clay on the right.
        lyrics: TextPlacement { x: 0.945, y: 0.125, align: Align::Trailing },
        dressing: Dressing { sleeve: true, sleeve_stand: true, plant: true, big_plant: true, ..Default::default() },
    }
}

/// Bright white and a lot of leaves.
pub fn conservatory() -> Preset {
    Preset {
        id: "conservatory",
        name: "Conservatory",
        tagline: "White walls, light oak, and more plants than sense.",
        palette: CONSERVATORY,
        cam_pos: vec3(0.085, 0.400, 1.495),
        cam_target: vec3(0.000, 0.182, -0.020),
        fov: 41.0,
        fstop: 7.1,
        roll: 0.006,
        deck_yaw: -0.038,
        light: daylight_from(vec3(-0.88, 0.92, 1.10), [1.0, 0.96, 0.90], 9.5, Window::Panes),
        look: Look { exposure: 0.55, ..Default::default() },
        // Planting on both sides. The gap is the middle of the wall.
        lyrics: TextPlacement { x: 0.5, y: 0.1, align: Align::Center },
        dressing: Dressing { sleeve: true, sleeve_stand: true, plant: true, big_plant: true, ..Default::default() },
    }
}

/// Blue hour through the window, one warm lamp inside.
pub fn dusk() -> Preset {
    Preset {
        id: "dusk",
        name: "Dusk",
        tagline: "Blue outside, warm inside, the last side of the night.",
        palette: DUSK,
        cam_pos: vec3(0.455, 0.292, 1.145),
        cam_target: vec3(-0.020, 0.100, 0.000),
        fov: 38.0,
        fstop: 5.0,
        roll: 0.012,
        deck_yaw: -0.038,
        // Blue hour is a blue room with a warm lamp in it, so the window
        // has to be the key and the lamp the accent.
        light: Lighting {
            sun: None,
            window: Window::Panes,
            side: -1.0,
            sky: [0.30, 0.46, 0.95],
            fill: [0.05, 0.07, 0.14],
            lamp: [420.0, 215.0, 80.0],
        },
        look: Look { exposure: 2.9, bloom: 0.09, vignette: 0.26, ..Default::default() },
        // The lamp owns the right of the desk but not the wall above it,
        // and dark blue plaster is the best ground pale text ever gets.
        lyrics: TextPlacement { x: 0.945, y: 0.14, align: Align::Trailing },
        dressing: Dressing { sleeve: true, sleeve_stand: true, lamp: true, plant: true, ..Default::default() },
    }
}

/// Very low, very close, one warm lamp behind the deck so the metal and the
/// record rim catch a rim light and everything else falls away.
pub fn lamplight() -> Preset {
    Preset {
        id: "lamplight",
        name: "Lamplight",
        tagline: "One lamp, side two, nobody else awake.",
        palette: EMBER,
        cam_pos: vec3(-0.565, 0.335, 0.985),
        cam_target: vec3(0.010, 0.085, -0.015),
        fov: 37.0,
        fstop: 5.0,
        roll: 0.016,
        deck_yaw: -0.038,
        light: Lighting {
            sun: None,
            window: Window::Panes,
            side: -1.0,
            sky: [0.060, 0.085, 0.170],
            fill: [0.020, 0.028, 0.055],
            lamp: [700.0, 350.0, 120.0],
        },
        look: Look { exposure: 2.2, bloom: 0.07, vignette: 0.34, ..Default::default() },
        // Everything falls off into shadow on the left, which is exactly
        // where pale text wants to be.
        lyrics: top_left(0.055, 0.13),
        dressing: Dressing { sleeve: true, stack: true, lamp: true, headphones: true, ..Default::default() },
    }
}

/// Nearly overhead, but tilted and rolled: a plan view is a diagram, and a
/// few degrees off axis is a photograph.
pub fn overhead() -> Preset {
    Preset {
        id: "overhead",
        name: "Overhead",
        tagline: "Straight down on the deck, nothing else in the frame.",
        palette: SLATE,
        cam_pos: vec3(0.185, 1.300, 0.585),
        cam_target: vec3(-0.030, 0.090, -0.005),
        fov: 31.0,
        fstop: 9.0,
        roll: 0.040,
        deck_yaw: -0.038,
        light: daylight_from(vec3(-0.90, 0.72, 0.52), [1.0, 0.90, 0.76], 8.0, Window::Panes),
        look: Look { exposure: 0.9, vignette: 0.24, ..Default::default() },
        // No wall at all from up here; the bare desk to the left of the
        // deck is the only clear ground.
        lyrics: top_left(0.045, 0.2),
        dressing: Dressing::default(),
    }
}

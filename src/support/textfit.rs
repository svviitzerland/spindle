//! Deciding where words can be read on a picture.
//!
//! A scene knows roughly where its clear wall is, but not where tonight's
//! sunlight falls or how large the cover stands on this display. So the
//! finished picture is looked at: the lyric goes on the calmest stretch
//! that has no album art under it, and takes its colour from what turns
//! out to be behind it.

use crate::render::gpu::Image;
use crate::scene::{Align, TextPlacement};

const GRID: (usize, usize) = (96, 60);
/// As big as a picture need be to be looked at: six samples across a cell.
pub const LOOK: (u32, u32) = (GRID.0 as u32 * 6, GRID.1 as u32 * 6);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub place: TextPlacement,
    /// Near-black text, for a bright wall. Otherwise white.
    pub dark: bool,
    pub caption_dark: bool,
}

/// What has to be fitted in, all as fractions of the screen.
pub struct Ask {
    /// The size the three lines of the lyric need.
    block: (f32, f32),
    /// The margin the caption keeps from the left edge.
    gutter: f32,
    want: TextPlacement,
    /// The caption's box: x, y, width, height.
    caption: [f32; 4],
}

impl Ask {
    /// For a screen this many points across and down, of which the Dock
    /// takes `inset` on the left and at the bottom. `want` is where the
    /// scene would like the lyric.
    pub fn new((w, h): (f32, f32), inset: (f32, f32), want: TextPlacement) -> Ask {
        let gutter = (inset.0 + 40.0) / w;
        Ask {
            block: (lyric_width(w) / w, 128.0 / h),
            gutter,
            want,
            caption: [gutter, 1.0 - (inset.1 + 40.0 + 72.0) / h, 0.2, 72.0 / h],
        }
    }

    pub fn block(&self) -> (f32, f32) {
        self.block
    }

    pub fn caption(&self) -> [f32; 4] {
        self.caption
    }
}

/// How wide a line of the lyric may be on a screen `w` points across.
pub fn lyric_width(w: f32) -> f32 {
    (w * 0.34).clamp(300.0, 640.0)
}

/// The picture boiled down to a coarse grid: how bright each cell is, and
/// whether album art shows in it.
pub struct Survey {
    lum: Vec<f32>,
    fine: Vec<f32>,
    art: Vec<bool>,
}

impl Survey {
    /// Look at a picture. `shows_art` tells whether a pixel is of a cover.
    pub fn new(pixels: &Image, shows_art: impl Fn(u32, u32) -> bool) -> Survey {
        let (gw, gh) = GRID;
        let (w, h) = (pixels.w as usize, pixels.h as usize);
        let mut survey = Survey { lum: vec![0.0; gw * gh], fine: vec![0.0; gw * gh], art: vec![false; gw * gh] };
        for cy in 0..gh {
            for cx in 0..gw {
                let (x0, x1) = (cx * w / gw, ((cx + 1) * w / gw).max(cx * w / gw + 1).min(w));
                let (y0, y1) = (cy * h / gh, ((cy + 1) * h / gh).max(cy * h / gh + 1).min(h));
                let step = ((x1 - x0) / 6).max(1);
                let (mut sum, mut sq, mut n, mut art) = (0.0f32, 0.0f32, 0.0f32, false);
                for y in (y0..y1).step_by(step) {
                    for x in (x0..x1).step_by(step) {
                        let i = (y * w + x) * 4;
                        let p = &pixels.rgba[i..i + 3];
                        let v = (0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32) / 255.0;
                        sum += v;
                        sq += v * v;
                        n += 1.0;
                        art |= shows_art(x as u32, y as u32);
                    }
                }
                let mean = sum / n.max(1.0);
                survey.lum[cy * gw + cx] = mean;
                // Detail finer than a cell: blind stripes, a lamp's stem.
                survey.fine[cy * gw + cx] = (sq / n.max(1.0) - mean * mean).max(0.0).sqrt();
                survey.art[cy * gw + cx] = art;
            }
        }
        survey
    }

    /// Mean brightness, busyness, and whether any art falls inside a block
    /// of cells. Busyness is how much neighbouring cells differ plus the
    /// detail inside them, so the slow fall-off of lamplight counts as
    /// calm and the edge of a shadow does not.
    fn block(&self, x: usize, y: usize, w: usize, h: usize) -> (f32, f32, bool) {
        let (x1, y1) = ((x + w).min(GRID.0), (y + h).min(GRID.1));
        let (x, y) = (x.min(GRID.0 - 1), y.min(GRID.1 - 1));
        let at = |cx: usize, cy: usize| self.lum[cy * GRID.0 + cx];
        let (mut sum, mut edges, mut fine, mut art, mut n) = (0.0, 0.0f32, 0.0f32, false, 0.0f32);
        for cy in y..y1 {
            for cx in x..x1 {
                let v = at(cx, cy);
                sum += v;
                n += 1.0;
                if cx + 1 < x1 {
                    edges = edges.max((at(cx + 1, cy) - v).abs());
                }
                if cy + 1 < y1 {
                    edges = edges.max((at(cx, cy + 1) - v).abs());
                }
                fine = fine.max(self.fine[cy * GRID.0 + cx]);
                art |= self.art[cy * GRID.0 + cx];
            }
        }
        (sum / n.max(1.0), edges + fine, art)
    }
}

/// Find the lyric's place.
///
/// The block is only ever set on one of three columns: against the left
/// gutter, where it lines up with the caption below it; mirrored against
/// the right; or dead centre. Anywhere else looks like an accident.
pub fn fit(survey: &Survey, &Ask { block, gutter, want, caption }: &Ask) -> Fit {
    let (gw, gh) = GRID;
    let cells = |f: f32, n: usize| ((f * n as f32).ceil() as usize).clamp(1, n);
    let (bw, bh) = (cells(block.0, gw), cells(block.1, gh) + 1);
    // Clear of the menu bar above, and of the deck, caption and Dock below.
    let (top, bottom) = (cells(0.075, gh), cells(0.60, gh));
    let columns = [(gutter, Align::Leading), (0.5 - block.0 * 0.5, Align::Center), (1.0 - gutter - block.0, Align::Trailing)];
    let mut best: Option<(f32, TextPlacement, f32)> = None;
    for (left, align) in columns {
        let home = (left.max(0.0) * gw as f32) as usize;
        for y in top..bottom.saturating_sub(bh).max(top + 1) {
            // A side column blocked by the cover may step inward until it
            // clears it, and then lines up with the cover's edge instead.
            let reach = if align == Align::Center { 1 } else { gw / 4 };
            let clear = (0..reach).map(|i| if align == Align::Leading { home + i } else { home.saturating_sub(i) }).find(|x| {
                // A cell of air on every side, so words never touch an edge.
                !survey.block(x.saturating_sub(1), y.saturating_sub(1), bw + 2, bh + 2).2
            });
            let Some(x) = clear else { continue };
            let (mean, busy, _) = survey.block(x.saturating_sub(1), y.saturating_sub(1), bw + 2, bh + 2);
            let row = y as f32 / gh as f32;
            // Calm matters most; then a wall that is plainly dark or
            // plainly light; then keeping to the height and the side the
            // scene asked for, and to the column's own place.
            let mid = 1.0 - ((mean - 0.5).abs() * 2.0).min(1.0);
            let agrees = if align == want.align { 0.0 } else { 0.03 };
            let moved = (x as f32 - home as f32).abs() / gw as f32;
            let score = busy * 2.2 + mid * 0.10 + (row - want.y).abs() * 0.22 + agrees + moved * 0.3;
            if best.as_ref().is_none_or(|b| score < b.0) {
                let anchor = match align {
                    Align::Leading => x as f32 / gw as f32 + if x == home { left - home as f32 / gw as f32 } else { 0.012 },
                    Align::Center => 0.5,
                    Align::Trailing => (x + bw) as f32 / gw as f32 - if x == home { 0.0 } else { 0.012 },
                };
                let anchor = if align == Align::Trailing && x == home { 1.0 - gutter } else { anchor };
                best = Some((score, TextPlacement { x: anchor, y: row, align }, mean));
            }
        }
    }
    let (place, mean) = best.map(|b| (b.1, b.2)).unwrap_or((want, 0.0));
    let (cap, _, _) = survey.block(cells(caption[0], gw) - 1, cells(caption[1], gh) - 1, cells(caption[2], gw), cells(caption[3], gh));
    Fit { place, dark: mean > 0.56, caption_dark: cap > 0.56 }
}

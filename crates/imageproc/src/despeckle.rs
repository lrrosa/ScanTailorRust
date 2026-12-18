//! Speckle removal. Port of `core/Despeckle`, used by the content detection; the output uses the
//! despeckling of ScanTailor OCR ([`crate::speckles`]).
//!
//! Small connected components survive only if they are "anchored" (directly or through a chain
//! of other components) to a big component. Proximity is measured through a Voronoi diagram of
//! the components, built with a vector distance transform in which vertical distances count
//! twice (`VERTICAL_SCALE = 2`), like the original.

use std::collections::{HashMap, VecDeque};

use crate::binary::{BinaryImage, Connectivity};
use crate::conncomp::ConnectivityMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DespeckleLevel {
    Cautious,
    Normal,
    Aggressive,
}

impl DespeckleLevel {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "cautious" => Some(Self::Cautious),
            "normal" => Some(Self::Normal),
            "aggressive" => Some(Self::Aggressive),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Cautious => "cautious",
            Self::Normal => "normal",
            Self::Aggressive => "aggressive",
        }
    }
}

struct Settings {
    min_relative_parent_weight: f64,
    pixels_to_sq_dist: u64,
    big_object_threshold: i32,
}

impl Settings {
    fn get(level: DespeckleLevel, dpi: (u32, u32)) -> Self {
        let dpi_factor = dpi.0.min(dpi.1) as f64 / 300.0;
        let (rel, dist, big): (f64, f64, f64) = match level {
            DespeckleLevel::Cautious => (0.125, 10.0, 7.0),
            DespeckleLevel::Normal => (0.175, 6.5, 12.0),
            DespeckleLevel::Aggressive => (0.225, 3.5, 17.0),
        };
        Settings {
            min_relative_parent_weight: rel * dpi_factor,
            // The original stores 6.5 * 6.5 etc. in a uint32_t, truncating the fraction.
            pixels_to_sq_dist: (dist * dist) as u64,
            big_object_threshold: (big * dpi_factor).round() as i32,
        }
    }
}

const VERTICAL_SCALE_SQ: i64 = 4;
const INF: i16 = i16::MAX;

/// Vector distance transform state: per pixel, the offset to the nearest seed and its label.
struct Voronoi {
    w: usize,
    h: usize,
    vx: Vec<i16>,
    vy: Vec<i16>,
    label: Vec<u32>,
    /// Pixels that keep their label and offset and never propagate (second-chance pass).
    fixed: Vec<bool>,
}

impl Voronoi {
    #[inline]
    fn sq(vx: i32, vy: i32) -> i64 {
        vx as i64 * vx as i64 + VERTICAL_SCALE_SQ * vy as i64 * vy as i64
    }

    #[inline]
    fn valid(&self, i: usize) -> bool {
        self.vx[i] != INF
    }

    /// Tries to improve pixel `i` from neighbour `j`, whose nearest point is offset by
    /// `(dx, dy)` relative to `i` on top of its own vector.
    #[inline]
    fn relax(&mut self, i: usize, j: usize, dx: i32, dy: i32) {
        if self.fixed[i] || self.fixed[j] || !self.valid(j) {
            return;
        }
        let cx = self.vx[j] as i32 + dx;
        let cy = self.vy[j] as i32 + dy;
        if cx.abs() >= INF as i32 || cy.abs() >= INF as i32 {
            return;
        }
        let cand = Self::sq(cx, cy);
        let cur = if self.valid(i) {
            Self::sq(self.vx[i] as i32, self.vy[i] as i32)
        } else {
            i64::MAX
        };
        if cand < cur {
            self.vx[i] = cx as i16;
            self.vy[i] = cy as i16;
            self.label[i] = self.label[j];
        }
    }

    /// Danielsson-style 4-neighbour propagation (forward and backward raster passes).
    fn propagate(&mut self) {
        let (w, h) = (self.w, self.h);
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if x > 0 {
                    self.relax(i, i - 1, -1, 0);
                }
                if y > 0 {
                    self.relax(i, i - w, 0, -1);
                }
            }
            for x in (0..w.saturating_sub(1)).rev() {
                let i = y * w + x;
                self.relax(i, i + 1, 1, 0);
            }
        }
        for y in (0..h).rev() {
            for x in (0..w).rev() {
                let i = y * w + x;
                if x + 1 < w {
                    self.relax(i, i + 1, 1, 0);
                }
                if y + 1 < h {
                    self.relax(i, i + w, 0, 1);
                }
            }
            for x in 1..w {
                let i = y * w + x;
                self.relax(i, i - 1, -1, 0);
            }
        }
    }

    /// For each pair of 4-adjacent pixels belonging to different regions, the squared
    /// (unscaled) distance between their nearest points; the minimum per pair of labels is kept.
    fn distances(&self, conns: &mut HashMap<(u32, u32), u64>) {
        let (w, h) = (self.w, self.h);
        let near = |i: usize| -> (i64, i64) {
            let (x, y) = ((i % w) as i64, (i / w) as i64);
            (x + self.vx[i] as i64, y + self.vy[i] as i64)
        };
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if !self.valid(i) || self.label[i] == 0 {
                    continue;
                }
                let mut check = |j: usize| {
                    if !self.valid(j) || self.label[j] == 0 || self.label[j] == self.label[i] {
                        return;
                    }
                    let (x1, y1) = near(i);
                    let (x2, y2) = near(j);
                    let d = ((x1 - x2).pow(2) + (y1 - y2).pow(2)) as u64;
                    let (a, b) = (
                        self.label[i].min(self.label[j]),
                        self.label[i].max(self.label[j]),
                    );
                    let e = conns.entry((a, b)).or_insert(u64::MAX);
                    *e = (*e).min(d);
                };
                if x + 1 < w {
                    check(i + 1);
                }
                if y + 1 < h {
                    check(i + w);
                }
            }
        }
    }
}

/// Removes speckles in place. `dpi` should be (nearly) symmetric for best results.
pub fn despeckle_in_place(image: &mut BinaryImage, dpi: (u32, u32), level: DespeckleLevel) {
    let settings = Settings::get(level, dpi);
    let cmap = ConnectivityMap::new(image, Connectivity::Conn8);
    if cmap.count == 0 {
        return;
    }
    let (w, h) = (image.width() as usize, image.height() as usize);
    let comps = cmap.components();

    // Unify big components into one.
    let mut remap = vec![0u32; cmap.count as usize + 1];
    let mut num_pixels: Vec<u64> = vec![0];
    let mut unified_big = 0u32;
    for c in &comps {
        if c.rect.w < settings.big_object_threshold && c.rect.h < settings.big_object_threshold {
            remap[c.label as usize] = num_pixels.len() as u32;
            num_pixels.push(c.pixels as u64);
        } else {
            if unified_big == 0 {
                unified_big = num_pixels.len() as u32;
                // A huge weight, so that anything may attach to it.
                num_pixels.push((w * h) as u64);
            }
            remap[c.label as usize] = unified_big;
        }
    }
    let n = num_pixels.len();

    let mut vor = Voronoi {
        w,
        h,
        vx: vec![INF; w * h],
        vy: vec![INF; w * h],
        label: vec![0; w * h],
        fixed: vec![false; w * h],
    };
    for (i, &l) in cmap.labels.iter().enumerate() {
        if l != 0 {
            vor.vx[i] = 0;
            vor.vy[i] = 0;
            vor.label[i] = remap[l as usize];
        }
    }
    vor.propagate();
    let mut conns: HashMap<(u32, u32), u64> = HashMap::new();
    vor.distances(&mut conns);

    // Tag components as anchored to a big or to a small one.
    let mut anchored_big = vec![false; n];
    let mut anchored_small = vec![false; n];
    let tag = |src: usize, tgt: usize, sqdist: u64, ab: &mut Vec<bool>, asm: &mut Vec<bool>| {
        if ab[src] || sqdist > num_pixels[src] * settings.pixels_to_sq_dist {
            return;
        }
        if num_pixels[tgt] as f64 >= settings.min_relative_parent_weight * num_pixels[src] as f64 {
            ab[src] = true;
        } else {
            asm[src] = true;
        }
    };
    for (&(a, b), &d) in &conns {
        tag(
            a as usize,
            b as usize,
            d,
            &mut anchored_big,
            &mut anchored_small,
        );
        tag(
            b as usize,
            a as usize,
            d,
            &mut anchored_big,
            &mut anchored_small,
        );
    }
    anchored_big[unified_big as usize] = true;

    // Second chance for components anchored only to small ones: maybe Voronoi regions of other
    // small components block their way to a big one.
    let asbnb: Vec<bool> = (0..n)
        .map(|l| anchored_small[l] && !anchored_big[l])
        .collect();
    if asbnb.iter().any(|&b| b) {
        for i in 0..w * h {
            let l = vor.label[i] as usize;
            if l == 0 || asbnb[l] {
                continue;
            }
            if vor.vx[i] == 0 && vor.vy[i] == 0 {
                vor.fixed[i] = true;
            } else {
                vor.vx[i] = INF;
                vor.vy[i] = INF;
                vor.label[i] = 0;
            }
        }
        vor.propagate();
        vor.distances(&mut conns);
    }
    drop(vor);

    // Directed "can be attached to" graph, explored from the big component.
    let can_attach = |comp: usize, target: usize, sqdist: u64| {
        sqdist <= num_pixels[comp] * settings.pixels_to_sq_dist
            && num_pixels[target] as f64
                >= num_pixels[comp] as f64 * settings.min_relative_parent_weight
    };
    let mut sources_of: Vec<Vec<u32>> = vec![Vec::new(); n];
    for (&(a, b), &d) in &conns {
        if can_attach(a as usize, b as usize, d) {
            sources_of[b as usize].push(a);
        }
        if can_attach(b as usize, a as usize, d) {
            sources_of[a as usize].push(b);
        }
    }
    let mut keep = vec![false; n];
    let mut queue = VecDeque::from([unified_big]);
    while let Some(l) = queue.pop_front() {
        if keep[l as usize] {
            continue;
        }
        keep[l as usize] = true;
        queue.extend(sources_of[l as usize].iter().copied());
    }
    if unified_big == 0 {
        // No big components at all: like the original, nothing is anchored.
        keep[0] = false;
    }

    for y in 0..h {
        let line = image.line_mut(y as u32);
        for x in 0..w {
            let l = cmap.labels[y * w + x];
            if l != 0 && !keep[remap[l as usize] as usize] {
                line[x >> 5] &= !((1u32 << 31) >> (x & 31));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BWColor;
    use crate::geom::Rect;

    #[test]
    fn removes_isolated_dots_keeps_text_and_its_dots() {
        let mut img = BinaryImage::new(300, 200);
        // "Letters": big components.
        for i in 0..8 {
            img.fill_rect(Rect::new(20 + i * 30, 50, 18, 30), BWColor::Black);
        }
        // The dot of an "i": small, but close to a letter.
        img.fill_rect(Rect::new(26, 42, 4, 4), BWColor::Black);
        // Isolated speckles far from everything.
        img.fill_rect(Rect::new(150, 170, 2, 2), BWColor::Black);
        img.set(280, 10, true);
        let before = img.count_black();
        despeckle_in_place(&mut img, (300, 300), DespeckleLevel::Normal);
        assert!(img.get(27, 43), "the i-dot must survive");
        assert!(!img.get(150, 170) && !img.get(280, 10), "speckles must go");
        assert_eq!(img.count_black(), before - 5);
    }
}

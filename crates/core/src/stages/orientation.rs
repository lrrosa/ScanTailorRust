//! Stage 1, "Fix Orientation": the detection of pages lying on their side or upside down, an
//! addition of this port (upstream has none).
//!
//! The direction of the text lines comes from the nearest neighbor of every letter (as in
//! O'Gorman's docstrum): the letters of a line are closer to each other than to the letters of
//! the lines around it. Which way is up comes from the projection profiles of the lines, taken
//! across them in small tiles of the image: in Latin scripts the strokes
//! that rise above the middle band of a line (ascenders, capitals, accents, the dots of i and j)
//! outnumber the ones that hang below it (descenders). Scripts without that asymmetry, such as
//! Japanese, give no answer, and so do pages with little text: the image then keeps the
//! orientation of the settings.

use scantailor_imageproc::conncomp::{Component, find_components};
use scantailor_imageproc::reduce::reduce_threshold;
use scantailor_imageproc::{BinaryImage, Connectivity, GrayImage, Rect};

use super::holes::remove_hole_rows;
use crate::params::Orientation;

/// The resolution the detection works at.
const DPI: u32 = 150;
/// Tiles of this size (pixels at [`DPI`]): small enough for the lines of one column, and for a
/// slant to be followed by a shear.
const TILE: usize = 150;
/// Shears tried, tangents of up to about 5 degrees.
const MAX_SHEAR: f64 = 0.09;
const SHEAR_STEP: f64 = 0.009;
/// A tile with less ink (pixels) is left out.
const MIN_TILE_INK: u32 = 200;
/// Letters: components from this size (pixels at [`DPI`], about 0.7 mm; smaller ones are dots,
/// accents and specks) to [`MAX_LETTER`] (about 10 mm).
const MIN_LETTER: i32 = 4;
const MAX_LETTER: i32 = 60;
/// Neighbors farther apart than this (pixels at [`DPI`], about 5 mm) are not looked for.
const MAX_GAP: i32 = 30;
/// Lines of text: from this height to [`MAX_LINE`] (pixels at [`DPI`]), with a middle band (the
/// x-height) of at least [`MIN_BAND`].
const MIN_LINE: usize = 4;
const MAX_LINE: usize = 45;
const MIN_BAND: usize = 3;
/// The letters whose nearest neighbor is along the lines must outnumber the ones whose nearest
/// neighbor is across them by this much.
const MIN_LINE_RATIO: f64 = 2.0;
/// Down to this ratio the lines are still taken to run that way, with a clearer asymmetry
/// ([`WEAK_LINES_SCORE`]): in typewritten text the letters stand far apart, and the ratio is
/// often between this and [`MIN_LINE_RATIO`].
const WEAK_LINE_RATIO: f64 = 1.5;
/// The [`OrientationEvidence::score`] needed to tell which way is up. Turning a page upside
/// down needs much more, and a clear [`OrientationEvidence::asymmetry`] too: the page was most
/// likely right, and texts in other scripts reach scores of 3 by chance.
const MIN_SCORE: f64 = 2.5;
/// The score needed when the direction of the lines is less clear ([`WEAK_LINE_RATIO`]).
const WEAK_LINES_SCORE: f64 = 3.0;
const UPSIDE_DOWN_SCORE: f64 = 5.0;
const UPSIDE_DOWN_ASYMMETRY: f64 = 0.3;
/// From this score on, a page with such an asymmetry is worth a look.
const MAYBE_UPSIDE_DOWN_SCORE: f64 = 1.5;

/// What the words alone have to show for that.
const WORDS_UPSIDE_DOWN_SCORE: f64 = 2.0;
const WORDS_UPSIDE_DOWN_ASYMMETRY: f64 = 0.25;
/// Letters side by side that are a word or more, not the label of a part in a drawing.
const MIN_WORD: usize = 8;
/// The height of the letters of words, pixels at [`DPI`] (1.2 mm): the edge of the paper and the
/// shadows of a copy leave rows of smaller marks.
const MIN_WORD_LETTER: i32 = 7;

/// What the detection measured.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OrientationEvidence {
    /// The letters whose nearest neighbor is beside them against the ones whose nearest neighbor
    /// is above or below them: above 1, the lines of text run across the image.
    pub line_ratio: f64,
    /// `(above - below) / (above + below)`: the ink above the middle band of the lines against
    /// the ink below it, "above" being toward the top of the image (lines across) or toward its
    /// left (lines down).
    pub asymmetry: f64,
    /// The lines of text measured.
    pub lines: usize,
}

impl OrientationEvidence {
    /// The asymmetry weighted by the number of lines, like a z-score: positive when the tops of
    /// the letters point up (lines across) or left (lines down).
    pub fn score(&self) -> f64 {
        self.asymmetry * (self.lines as f64).sqrt()
    }

    /// Whether the text looks upside down, but there is too little of it to turn the page. To be
    /// confirmed with the words of the page alone: see [`maybe_upside_down`].
    fn maybe_upside_down(&self) -> bool {
        self.line_ratio >= WEAK_LINE_RATIO
            && self.asymmetry <= -UPSIDE_DOWN_ASYMMETRY
            && self.score() <= -MAYBE_UPSIDE_DOWN_SCORE
            && self.orientation() != Some(Orientation::UpsideDown)
    }

    /// The orientation that puts the text upright, or `None` when the evidence is too weak.
    pub fn orientation(&self) -> Option<Orientation> {
        if self.lines == 0 {
            return None;
        }
        let score = self.score();
        // How clearly the lines run across the image (a ratio above 1) or down it sets the
        // score needed.
        let across = self.line_ratio >= 1.0;
        let clarity = if across {
            self.line_ratio
        } else {
            1.0 / self.line_ratio
        };
        let min_score = if clarity >= MIN_LINE_RATIO {
            MIN_SCORE
        } else if clarity >= WEAK_LINE_RATIO {
            WEAK_LINES_SCORE
        } else {
            return None;
        };
        if across {
            if score >= min_score {
                Some(Orientation::None)
            } else if score <= -UPSIDE_DOWN_SCORE && self.asymmetry <= -UPSIDE_DOWN_ASYMMETRY {
                Some(Orientation::UpsideDown)
            } else {
                None
            }
        } else if score >= min_score {
            // Tops pointing left: the page was turned counter-clockwise.
            Some(Orientation::Right)
        } else if score <= -min_score {
            Some(Orientation::Left)
        } else {
            None
        }
    }
}

/// The orientation that puts the text of `gray` (an image at `dpi`, as scanned) upright, if the
/// text tells; `threshold` separates ink from paper.
pub fn detect_orientation(gray: &GrayImage, dpi: u32, threshold: u8) -> Option<Orientation> {
    evidence(gray, dpi, threshold).orientation()
}

/// [`measure`], logged.
pub fn evidence(gray: &GrayImage, dpi: u32, threshold: u8) -> OrientationEvidence {
    let e = measure(gray, dpi, threshold);
    log::debug!("orientation evidence: {e:?}");
    e
}

/// Whether the text of `gray` looks upside down without being clear enough to turn the page;
/// `evidence` is what [`evidence`] gave for it. The parts of a drawing and its labels, which may
/// stand in any direction, look like lines of text too: so the words alone have to say the same.
pub fn maybe_upside_down(
    gray: &GrayImage,
    dpi: u32,
    threshold: u8,
    evidence: &OrientationEvidence,
) -> bool {
    if !evidence.maybe_upside_down() {
        return false;
    }
    let words = measure_in(gray, dpi, threshold, true);
    log::debug!("orientation evidence of the words: {words:?}");
    words.line_ratio >= WEAK_LINE_RATIO
        && words.asymmetry <= -WORDS_UPSIDE_DOWN_ASYMMETRY
        && words.score() <= -WORDS_UPSIDE_DOWN_SCORE
}

pub fn measure(gray: &GrayImage, dpi: u32, threshold: u8) -> OrientationEvidence {
    measure_in(gray, dpi, threshold, false)
}

/// [`measure`], of the letters that stand in words across the image only if `words`.
fn measure_in(gray: &GrayImage, dpi: u32, threshold: u8, words: bool) -> OrientationEvidence {
    let mut bw = BinaryImage::from_gray(gray, threshold);
    let mut d = dpi;
    // Reduced with OR: thin strokes stay.
    while d as f64 >= 1.8 * DPI as f64 && bw.width() >= 2 && bw.height() >= 2 {
        bw = reduce_threshold(&bw, 1);
        d /= 2;
    }
    // Of a page with little text, the holes of a binding would be most of the letters.
    remove_hole_rows(&mut bw, d);
    let (map, comps) = find_components(&bw, Connectivity::Conn8);
    let mut letters = letter_sized(&comps, d);
    if words {
        letters = in_words(&letters, d);
    }
    let boxes: Vec<Rect> = letters.iter().map(|c| c.rect).collect();
    let (beside, over) = neighbor_directions(&boxes, d);
    if beside + over == 0 {
        return OrientationEvidence::default();
    }
    let line_ratio = (beside as f64 + 1.0) / (over as f64 + 1.0);
    let columns = line_ratio < 1.0;

    // Punctuation, accents and the dots of i and j are short across the lines: without them,
    // lines in capitals or digits have as little ink above as below their middle band.
    let mut across: Vec<i32> = boxes
        .iter()
        .map(|r| if columns { r.w } else { r.h })
        .collect();
    across.sort_unstable();
    let short = 6 * across[across.len() / 2] / 10;
    let mut keep = vec![false; map.count as usize + 1];
    for c in &letters {
        keep[c.label as usize] = (if columns { c.rect.w } else { c.rect.h }) >= short;
    }
    let mut letters = BinaryImage::new(bw.width(), bw.height());
    let w = bw.width() as usize;
    for (i, &label) in map.labels.iter().enumerate() {
        if keep[label as usize] {
            letters.set((i % w) as u32, (i / w) as u32, true);
        }
    }

    let (w, h) = (letters.width() as usize, letters.height() as usize);
    let tile = (TILE * d as usize / DPI as usize).max(16);
    let (mut above, mut below, mut lines) = (0.0, 0.0, 0);
    for ty in (0..h).step_by(tile) {
        for tx in (0..w).step_by(tile) {
            let pixels = black_pixels(&letters, tx, ty, tile.min(w - tx), tile.min(h - ty));
            if pixels.len() < MIN_TILE_INK as usize {
                continue;
            }
            for (a, b) in line_extents(&sharpest_profile(&pixels, tile, columns), d) {
                above += a;
                below += b;
                lines += 1;
            }
        }
    }
    let asymmetry = if above + below > 0.0 {
        (above - below) / (above + below)
    } else {
        0.0
    };
    OrientationEvidence {
        line_ratio,
        asymmetry,
        lines,
    }
}

/// The components the size of letters (at `dpi`): no pictures, rules, borders or specks.
fn letter_sized(comps: &[Component], dpi: u32) -> Vec<Component> {
    let scale = |v: i32| (v * dpi as i32 / DPI as i32).max(1);
    let (min, max) = (scale(MIN_LETTER), scale(MAX_LETTER));
    comps
        .iter()
        .filter(|c| {
            let (w, h) = (c.rect.w, c.rect.h);
            w <= max && h <= max && w.max(h) >= min && w.max(h) <= 8 * w.min(h).max(1)
        })
        .copied()
        .collect()
}

/// The letters that stand in a row of at least [`MIN_WORD`], close to each other and of about
/// the same height.
fn in_words(letters: &[Component], dpi: u32) -> Vec<Component> {
    let min_height = (MIN_WORD_LETTER * dpi as i32 / DPI as i32).max(1);
    let letters: Vec<Component> = letters
        .iter()
        .filter(|c| c.rect.h >= min_height)
        .copied()
        .collect();
    let mut order: Vec<usize> = (0..letters.len()).collect();
    order.sort_unstable_by_key(|&i| letters[i].rect.x);
    // The row each letter is in, as the letter it starts with.
    let mut row: Vec<usize> = (0..letters.len()).collect();
    for (k, &i) in order.iter().enumerate() {
        let a = letters[i].rect;
        let next = order[k + 1..]
            .iter()
            .take_while(|&&j| letters[j].rect.x <= a.right() + a.h)
            .filter(|&&j| {
                let b = letters[j].rect;
                let (low, high) = (a.h.min(b.h), a.h.max(b.h));
                let shared = a.bottom().min(b.bottom()) - a.y.max(b.y);
                b.x > a.x && 2 * shared >= low && high <= 2 * low
            })
            .min_by_key(|&&j| letters[j].rect.x);
        if let Some(&j) = next {
            row[j] = row[i];
        }
    }
    let mut size = vec![0usize; letters.len()];
    for &r in &row {
        size[r] += 1;
    }
    let stands = |i: &usize| size[row[*i]] >= MIN_WORD;
    (0..letters.len())
        .filter(stands)
        .map(|i| letters[i])
        .collect()
}

/// Counts the boxes whose nearest neighbor (by the gap between the boxes, at most [`MAX_GAP`])
/// is beside them, and the ones whose nearest neighbor is above or below them. Neighbors on a
/// diagonal count for neither.
fn neighbor_directions(boxes: &[Rect], dpi: u32) -> (usize, usize) {
    let max_gap = (MAX_GAP * dpi as i32 / DPI as i32).max(2);
    let cell = max_gap.max(8);
    let (mut gw, mut gh) = (0, 0);
    for b in boxes {
        gw = gw.max((b.x + b.w) / cell + 1);
        gh = gh.max((b.y + b.h) / cell + 1);
    }
    let mut grid: Vec<Vec<u32>> = vec![Vec::new(); (gw * gh) as usize];
    for (i, b) in boxes.iter().enumerate() {
        for cy in b.y / cell..=(b.y + b.h - 1) / cell {
            for cx in b.x / cell..=(b.x + b.w - 1) / cell {
                grid[(cy * gw + cx) as usize].push(i as u32);
            }
        }
    }
    // The gap between two boxes on each axis, 0 when their extents overlap.
    let gap = |a0: i32, a1: i32, b0: i32, b1: i32| (b0 - a1).max(a0 - b1).max(0);
    let (mut beside, mut over) = (0, 0);
    for (i, a) in boxes.iter().enumerate() {
        let (x1, y1) = (a.x + a.w, a.y + a.h);
        let mut best: Option<(i32, i32, i32)> = None;
        let cy0 = ((a.y - max_gap) / cell).max(0);
        let cy1 = ((y1 + max_gap) / cell).min(gh - 1);
        let cx0 = ((a.x - max_gap) / cell).max(0);
        let cx1 = ((x1 + max_gap) / cell).min(gw - 1);
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                for &j in &grid[(cy * gw + cx) as usize] {
                    if j as usize == i {
                        continue;
                    }
                    let b = &boxes[j as usize];
                    let dx = gap(a.x, x1, b.x, b.x + b.w);
                    let dy = gap(a.y, y1, b.y, b.y + b.h);
                    // Overlapping boxes are parts of one letter.
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let d = dx * dx + dy * dy;
                    if d <= max_gap * max_gap && best.is_none_or(|(bd, _, _)| d < bd) {
                        best = Some((d, dx, dy));
                    }
                }
            }
        }
        match best {
            Some((_, dx, 0)) if dx > 0 => beside += 1,
            Some((_, 0, dy)) if dy > 0 => over += 1,
            _ => {}
        }
    }
    (beside, over)
}

/// The black pixels of a tile, relative to it.
fn black_pixels(img: &BinaryImage, x0: usize, y0: usize, w: usize, h: usize) -> Vec<(u16, u16)> {
    let mut out = Vec::new();
    for y in 0..h {
        let line = img.line((y0 + y) as u32);
        for x in 0..w {
            let ax = x0 + x;
            if line[ax >> 5] & ((1u32 << 31) >> (ax & 31)) != 0 {
                out.push((x as u16, y as u16));
            }
        }
    }
    out
}

/// The profile of the pixels of a tile across rows (or across columns, `columns`) under the
/// shear that makes it sharpest (the largest sum of the squared differences of neighboring
/// counts).
fn sharpest_profile(pixels: &[(u16, u16)], tile: usize, columns: bool) -> Vec<u32> {
    let pad = (MAX_SHEAR * tile as f64).ceil() as usize + 1;
    let half = tile as f64 / 2.0;
    let mut best = (0.0, Vec::new());
    let steps = (MAX_SHEAR / SHEAR_STEP).round() as i32;
    for k in -steps..=steps {
        let t = k as f64 * SHEAR_STEP;
        let len = tile + 2 * pad;
        let mut p = vec![0u32; len];
        for &(x, y) in pixels {
            let (along, across) = if columns {
                (y as f64, x as f64)
            } else {
                (x as f64, y as f64)
            };
            let i = (across + t * (along - half)).round() as isize + pad as isize;
            p[i.clamp(0, len as isize - 1) as usize] += 1;
        }
        let s: f64 = p
            .windows(2)
            .map(|w| {
                let d = w[1] as f64 - w[0] as f64;
                d * d
            })
            .sum();
        if s > best.0 {
            best = (s, p);
        }
    }
    best.1
}

/// For each line of text in a profile (a run of non-empty entries) with ascenders or
/// descenders, the ink before its middle band and after it. The middle band holds the entries
/// with at least half the ink of the fullest one.
fn line_extents(p: &[u32], dpi: u32) -> Vec<(f64, f64)> {
    let scale = |v: usize| (v * dpi as usize / DPI as usize).max(1);
    let (min, max) = (scale(MIN_LINE), scale(MAX_LINE));
    let min_band = scale(MIN_BAND);
    let mut out = Vec::new();
    let mut i = 0;
    while i < p.len() {
        if p[i] == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < p.len() && p[i] != 0 {
            i += 1;
        }
        let run = &p[start..i];
        if run.len() < min || run.len() > max {
            continue;
        }
        let peak = *run.iter().max().unwrap_or(&0);
        let first = run.iter().position(|&v| 2 * v >= peak).unwrap_or(0);
        let last = run
            .iter()
            .rposition(|&v| 2 * v >= peak)
            .unwrap_or(run.len() - 1);
        let before: u32 = run[..first].iter().sum();
        let after: u32 = run[last + 1..].iter().sum();
        if last + 1 - first < min_band {
            continue;
        }
        if before + after > 0 {
            out.push((before as f64, after as f64));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_imageproc::transform::rotate_orthogonal_gray;

    /// A page at 150 DPI with lines of "letters": a middle band, with stems rising above it
    /// more often than hanging below it, like Latin text.
    fn latin_page() -> GrayImage {
        let (w, h) = (1200u32, 1600u32);
        let mut g = GrayImage::filled(w, h, 240);
        let mut put = |x0: u32, y0: u32, x1: u32, y1: u32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    g.set(x, y, 20);
                }
            }
        };
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % 100
        };
        for line in 0..45 {
            // Baseline, with a gap of 12 pixels between lines.
            let base = 120 + line * 30;
            let mut x = 100;
            while x + 8 < w - 100 {
                if next() < 15 {
                    x += 8; // a space between words
                    continue;
                }
                // The middle band: 8 pixels tall.
                put(x, base - 8, x + 6, base);
                match next() {
                    0..=34 => put(x, base - 14, x + 2, base - 8), // ascender
                    35..=44 => put(x + 4, base, x + 6, base + 5), // descender
                    _ => {}
                }
                x += 8;
            }
        }
        g
    }

    #[test]
    fn finds_which_way_is_up() {
        let page = latin_page();
        let cases = [
            (0, Orientation::None),
            // Turned clockwise: put back counter-clockwise.
            (1, Orientation::Left),
            (2, Orientation::UpsideDown),
            (3, Orientation::Right),
        ];
        for (turns, expected) in cases {
            let g = rotate_orthogonal_gray(&page, turns);
            let e = measure(&g, 150, 128);
            assert_eq!(
                e.orientation(),
                Some(expected),
                "{turns} quarter turns: {e:?}"
            );
        }
    }

    #[test]
    fn no_answer_without_text() {
        let blank = GrayImage::filled(1200, 1600, 240);
        assert_eq!(detect_orientation(&blank, 150, 128), None);
        // Lines without ascenders or descenders tell the direction but not which way is up.
        let mut g = GrayImage::filled(1200, 1600, 240);
        for line in 0..45 {
            let base = 120 + line * 30;
            for y in base - 8..base {
                for x in 100..1100 {
                    if x % 8 < 6 {
                        g.set(x, y, 20);
                    }
                }
            }
        }
        let e = measure(&g, 150, 128);
        assert!(e.line_ratio > MIN_LINE_RATIO, "{e:?}");
        assert_eq!(e.orientation(), None, "{e:?}");
    }

    #[test]
    fn lines_less_clear_need_a_clearer_asymmetry() {
        let evidence = |line_ratio, asymmetry| OrientationEvidence {
            line_ratio,
            asymmetry,
            lines: 270,
        };
        // A sideways typewritten page: the lines run down, less clearly than in print.
        assert_eq!(evidence(0.55, -0.32).orientation(), Some(Orientation::Left));
        assert_eq!(evidence(0.55, 0.25).orientation(), Some(Orientation::Right));
        // A score of 2.6 is enough with clear lines only.
        assert_eq!(evidence(0.45, -0.16).orientation(), Some(Orientation::Left));
        assert_eq!(evidence(0.55, -0.16).orientation(), None);
        assert_eq!(evidence(1.8, 0.16).orientation(), None);
        assert_eq!(evidence(1.8, 0.2).orientation(), Some(Orientation::None));
        // Lines without a direction.
        assert_eq!(evidence(0.8, -0.32).orientation(), None);
        assert_eq!(evidence(1.3, 0.32).orientation(), None);
        assert_eq!(OrientationEvidence::default().orientation(), None);
    }

    /// The labels of a drawing may stand on their heads: the words of its page, the other way up,
    /// do not say so.
    #[test]
    fn labels_upside_down_are_not_the_page() {
        // Two lines of words at the top, and labels of 4 letters on their heads in the rest.
        let latin = latin_page();
        let over = rotate_orthogonal_gray(&latin, 2);
        let mut g = GrayImage::filled(1200, 1600, 240);
        let mut copy = |from: &GrayImage, x: std::ops::Range<u32>, y: std::ops::Range<u32>| {
            for y in y {
                for x in x.clone() {
                    g.set(x, y, from.get(x, y));
                }
            }
        };
        copy(&latin, 0..1200, 0..157);
        for row in 0..18u32 {
            let y = 160 + row * 60;
            for i in 0..8 {
                let x = 110 + i * 130 + (row % 3) * 20;
                copy(&over, x..x + 32, y..y + 30);
            }
        }
        let doubtful = OrientationEvidence {
            line_ratio: 2.0,
            asymmetry: -0.34,
            lines: 36,
        };
        assert!(!maybe_upside_down(&g, 150, 128, &doubtful));
        // The same of a page whose words are on their heads too.
        let mut g = over.clone();
        for v in g.data_mut()[1200 * 500..].iter_mut() {
            *v = 240;
        }
        assert!(maybe_upside_down(&g, 150, 128, &doubtful));
        // What the whole page says comes first.
        let clear = OrientationEvidence {
            asymmetry: 0.34,
            ..doubtful
        };
        assert!(!maybe_upside_down(&g, 150, 128, &clear));
    }

    /// Enough lines that say the page is upside down, but not so clearly that it is turned.
    #[test]
    fn a_doubtful_page_may_be_upside_down() {
        let doubtful = OrientationEvidence {
            line_ratio: 2.0,
            asymmetry: -0.34,
            lines: 36,
        };
        assert!(doubtful.maybe_upside_down());
        for other in [
            OrientationEvidence {
                asymmetry: 0.34,
                ..doubtful
            },
            OrientationEvidence {
                asymmetry: -0.1,
                ..doubtful
            },
            OrientationEvidence {
                line_ratio: 1.0,
                ..doubtful
            },
            OrientationEvidence {
                lines: 9,
                ..doubtful
            },
        ] {
            assert!(!other.maybe_upside_down(), "{other:?}");
        }
    }
}

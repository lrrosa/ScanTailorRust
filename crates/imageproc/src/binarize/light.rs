//! The adjustment of the global threshold for light prints, such as a worn photocopy, whose
//! letters Otsu's threshold breaks into pieces. An addition of this port.
//!
//! What tells a light print is its strokes, which are broken by many narrow gaps, a little lighter
//! than the threshold. The number of marks then tells by how much to raise it: the pieces of the
//! letters join as it rises, and the marks get fewer, until letters touch each other or the noise
//! of the paper comes in, and they get more. The adjustment taken is the lowest one that joins
//! nearly all the pieces. On a clear print too some marks join (the strokes of a Japanese
//! character, the lines of a drawing), but these only get closer: its strokes have few gaps.

use rayon::prelude::*;

use super::{OTSU_BOUNDS, otsu_threshold};
use crate::geom::Rect;
use crate::gray::GrayImage;

/// A gap in a stroke is at most this long, and one the highest adjustment fills; its pixels
/// darker than this much above the threshold are counted.
const GAP_MM: f64 = 0.34;
const GAP_LEVELS: u8 = 20;
/// In the strokes of a light print, the gaps make at least this part of their length.
const MIN_GAPS: f64 = 0.04;
/// Half of the ink of a light print is at least this gray: where it is black, what is missing in
/// the letters is missing on the paper.
const MIN_INK: u8 = 30;
/// The adjustments tried: higher ones make the letters too heavy.
const STEP: i32 = 5;
pub const MAX_LIGHT_ADJUSTMENT: i32 = 60;
/// The highest threshold, the one of `adjustThreshold()`.
const MAX_THRESHOLD: i32 = OTSU_BOUNDS.1 as i32;
/// Marks at least this long or as large are counted: smaller ones are noise, and the despeckling
/// removes them. Longer ones than the last are lines and pictures.
const MIN_LONG_MM: f64 = 0.5;
const MIN_AREA_MM2: f64 = 0.004;
const MAX_LONG_MM: f64 = 10.0;
/// A shorter mark than this is less than a letter: a piece of one when it is this close to
/// another mark, otherwise most likely a speck, which counts less.
const LETTER_MM: f64 = 1.2;
const NEAR_MM: f64 = 0.5;
const SPECK: f64 = 0.25;
/// A mark as tall as a letter and wider than it is tall by this much is letters that touch, and
/// counts for more than the marks saved.
const MAX_LETTER_MM: f64 = 6.0;
const WIDE: f64 = 1.5;
const TOUCHING: f64 = 3.0;
/// More letters than this in a mark are most likely a line, a little slanted.
const MAX_TOUCHING: f64 = 8.0;
/// The marks are counted in cells of this size. One with more marks than this at Otsu's own
/// threshold is a screened picture, whose dots would join too; it is left out with the cells
/// around it.
const CELL_MM: f64 = 10.0;
const MAX_IN_CELL: usize = 120;
/// With fewer marks than this there are no letters to go by.
const MIN_MARKS: f64 = 40.0;
/// The threshold stays when the best one is not better by this much, and up to so much worse than
/// the best is as good.
const WORTH: f64 = 0.96;
const AS_GOOD: f64 = 1.025;

/// The adjustment of Otsu's threshold for the letters in the area `content` of `gray` (at `dpi`,
/// its illumination evened out): from 0, for a clear print, to [`MAX_LIGHT_ADJUSTMENT`].
pub fn light_print_adjustment(gray: &GrayImage, content: Rect, dpi: u32) -> i32 {
    choose(&costs(gray, content, dpi))
}

/// The lowest adjustment that is about as good as the best one.
fn choose(costs: &[f64]) -> i32 {
    let Some(best) = costs.iter().copied().reduce(f64::min) else {
        return 0;
    };
    if best < MIN_MARKS || best > WORTH * costs[0] {
        return 0;
    }
    let enough = |&c: &f64| c <= AS_GOOD * best;
    costs.iter().position(enough).unwrap_or(0) as i32 * STEP
}

/// How broken the letters are at Otsu's threshold and at each [`STEP`] above it: see the module.
fn costs(gray: &GrayImage, content: Rect, dpi: u32) -> Vec<f64> {
    let area = content.intersect(&gray.rect());
    if area.is_empty() || dpi == 0 {
        return Vec::new();
    }
    let mut histogram = [0u32; 256];
    for y in area.y..area.bottom() {
        for &v in &gray.row(y as u32)[area.x as usize..area.right() as usize] {
            histogram[v as usize] += 1;
        }
    }
    let otsu = otsu_threshold(&histogram) as i32;
    let cells = Cells::new(area, dpi);
    if middle_ink(&histogram, otsu as u8) < MIN_INK {
        return Vec::new();
    }
    let steps = (MAX_LIGHT_ADJUSTMENT.min(MAX_THRESHOLD - otsu).max(0) / STEP) as usize;
    let marks_at = |i: usize| {
        let mut marks = marks_of(gray, area, (otsu + i as i32 * STEP).clamp(0, 255) as u8);
        marks.retain(|m| cells.is_mark(m));
        marks
    };
    let first = marks_at(0);
    let screened = cells.screened(&first);
    if gaps_in_strokes(gray, area, otsu as u8, &cells, &screened) < MIN_GAPS {
        return Vec::new();
    }
    let cost = |marks: &[Mark]| cells.cost(marks, &screened);
    let mut costs = vec![cost(&first)];
    drop(first);
    let more: Vec<f64> = (1..=steps)
        .into_par_iter()
        .map(|i| cost(&marks_at(i)))
        .collect();
    costs.extend(more);
    costs
}

/// The gray level half of the ink, the pixels darker than `threshold`, is darker than.
fn middle_ink(histogram: &[u32; 256], threshold: u8) -> u8 {
    let ink = &histogram[..threshold as usize];
    let half = ink.iter().map(|&n| n as u64).sum::<u64>().div_ceil(2);
    let mut sum = 0;
    let middle = ink.iter().position(|&n| {
        sum += n as u64;
        sum >= half
    });
    middle.unwrap_or(0) as u8
}

/// The part of the length of the strokes that is gaps: the pixels a little lighter than
/// `threshold` in gaps along a row or a column, for each pixel of that length, which is half of
/// that of the edges of the ink.
fn gaps_in_strokes(
    gray: &GrayImage,
    area: Rect,
    threshold: u8,
    cells: &Cells,
    screened: &[bool],
) -> f64 {
    let longest = (GAP_MM * cells.px).round() as usize;
    let lightest = threshold.saturating_add(MAX_LIGHT_ADJUSTMENT as u8);
    let counted_to = threshold.saturating_add(GAP_LEVELS);
    // How many pixels of a gap there are before the ink.
    let to_ink = |pixels: &mut dyn Iterator<Item = u8>| {
        for (n, v) in pixels.take(longest).enumerate() {
            if v < threshold {
                return Some(n);
            }
            if v >= lightest {
                return None;
            }
        }
        None
    };
    let in_gap = |before: Option<usize>, after: &mut dyn Iterator<Item = u8>| {
        before.is_some_and(|b| to_ink(after).is_some_and(|a| b + 1 + a <= longest))
    };
    let (left, right) = (area.x as usize, area.right() as usize);
    let row = |y: i32| &gray.row((area.y + y) as u32)[left..right];
    let counted = |x: i32, y: i32| !screened[cells.cell(x, y)];
    let (gaps, edges) = (0..area.h)
        .into_par_iter()
        .map(|y| {
            let line = row(y);
            let reach = longest as i32;
            let above: Vec<&[u8]> = ((y - reach).max(0)..y).rev().map(row).collect();
            let below: Vec<&[u8]> = (y + 1..(y + 1 + reach).min(area.h)).map(row).collect();
            let (mut gaps, mut edges) = (0u64, 0u64);
            for (x, &v) in line.iter().enumerate() {
                let ink = v < threshold;
                let edge = |o: u8| u64::from((o < threshold) != ink);
                let sides = x.checked_sub(1).map_or(0, |x| edge(line[x]))
                    + above.first().map_or(0, |row| edge(row[x]));
                let gap = !ink
                    && v < counted_to
                    && (in_gap(
                        to_ink(&mut line[..x].iter().rev().copied()),
                        &mut line[x + 1..].iter().copied(),
                    ) || in_gap(
                        to_ink(&mut above.iter().map(|row| row[x])),
                        &mut below.iter().map(|row| row[x]),
                    ));
                if (gap || sides > 0) && counted(x as i32, y) {
                    gaps += u64::from(gap);
                    edges += sides;
                }
            }
            (gaps, edges)
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    2.0 * gaps as f64 / edges.max(1) as f64
}

/// The grid the marks are counted in.
struct Cells {
    /// Pixels per millimeter.
    px: f64,
    size: i32,
    across: i32,
    down: i32,
}

impl Cells {
    fn new(area: Rect, dpi: u32) -> Self {
        let px = dpi as f64 / 25.4;
        let size = (CELL_MM * px).round().max(1.0) as i32;
        Self {
            px,
            size,
            across: (area.w + size - 1) / size,
            down: (area.h + size - 1) / size,
        }
    }

    /// The width and height of a mark, millimeters.
    fn size_of(&self, m: &Mark) -> (f64, f64) {
        (
            (m.right - m.left) as f64 / self.px,
            (m.bottom - m.top) as f64 / self.px,
        )
    }

    fn is_mark(&self, m: &Mark) -> bool {
        let (w, h) = self.size_of(m);
        w.max(h) >= MIN_LONG_MM || m.pixels as f64 >= MIN_AREA_MM2 * self.px * self.px
    }

    /// The cell of the middle of a mark.
    fn at(&self, m: &Mark) -> usize {
        self.cell((m.left + m.right) / 2, (m.top + m.bottom) / 2)
    }

    /// The cell of a pixel.
    fn cell(&self, x: i32, y: i32) -> usize {
        (y / self.size * self.across + x / self.size) as usize
    }

    /// The cells of screened pictures and around them, where nothing is counted.
    fn screened(&self, marks: &[Mark]) -> Vec<bool> {
        let mut count = vec![0usize; (self.across * self.down) as usize];
        for m in marks {
            count[self.at(m)] += 1;
        }
        let is_screened = |x: i32, y: i32| {
            (0..self.across).contains(&x)
                && (0..self.down).contains(&y)
                && count[(y * self.across + x) as usize] > MAX_IN_CELL
        };
        (0..self.across * self.down)
            .map(|i| {
                let (x, y) = (i % self.across, i / self.across);
                (y - 1..=y + 1).any(|y| (x - 1..=x + 1).any(|x| is_screened(x, y)))
            })
            .collect()
    }

    fn cost(&self, marks: &[Mark], screened: &[bool]) -> f64 {
        // The marks that are more than a speck, by cell, to tell what is near them.
        let mut by_cell: Vec<Vec<u32>> = vec![Vec::new(); screened.len()];
        let long = |m: &Mark| {
            let (w, h) = self.size_of(m);
            w.max(h)
        };
        for (i, m) in marks.iter().enumerate() {
            if long(m) < MIN_LONG_MM {
                continue;
            }
            for y in m.top / self.size..=(m.bottom - 1) / self.size {
                for x in m.left / self.size..=(m.right - 1) / self.size {
                    by_cell[(y * self.across + x) as usize].push(i as u32);
                }
            }
        }
        let near = (NEAR_MM * self.px).round() as i32;
        let is_near = |i: usize, m: &Mark| {
            let rows = (m.top - near).max(0) / self.size
                ..=((m.bottom + near) / self.size).min(self.down - 1);
            rows.into_iter().any(|y| {
                let columns = (m.left - near).max(0) / self.size
                    ..=((m.right + near) / self.size).min(self.across - 1);
                columns.into_iter().any(|x| {
                    by_cell[(y * self.across + x) as usize].iter().any(|&j| {
                        let o = &marks[j as usize];
                        j as usize != i
                            && o.left <= m.right + near
                            && m.left <= o.right + near
                            && o.top <= m.bottom + near
                            && m.top <= o.bottom + near
                    })
                })
            })
        };
        let mut cost = 0.0;
        for (i, m) in marks.iter().enumerate() {
            if screened[self.at(m)] {
                continue;
            }
            let (w, h) = self.size_of(m);
            if w.max(h) < LETTER_MM {
                cost += if is_near(i, m) { 1.0 } else { SPECK };
                continue;
            }
            if w.max(h) <= MAX_LONG_MM {
                cost += 1.0;
            }
            if (LETTER_MM..=MAX_LETTER_MM).contains(&h) && w > WIDE * h {
                cost += TOUCHING * (w / h - 0.5).round().min(MAX_TOUCHING);
            }
        }
        cost
    }
}

/// A mark (a connected component): its box, and its number of pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mark {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    pixels: u32,
}

impl Mark {
    fn join(&mut self, o: &Mark) {
        self.left = self.left.min(o.left);
        self.top = self.top.min(o.top);
        self.right = self.right.max(o.right);
        self.bottom = self.bottom.max(o.bottom);
        self.pixels += o.pixels;
    }
}

/// The marks darker than `threshold` in `area`, relative to it. Only the runs of two rows are
/// kept, not a map of the image as in [`crate::conncomp`]: several of these run at once.
fn marks_of(gray: &GrayImage, area: Rect, threshold: u8) -> Vec<Mark> {
    fn root(joined: &mut [usize], mut i: usize) -> usize {
        while joined[i] != i {
            joined[i] = joined[joined[i]];
            i = joined[i];
        }
        i
    }
    let mut complete = Vec::new();
    // The marks that reach the last row, those that joined another one pointing to it; and the
    // runs of that row, with their ends and their mark.
    let mut marks: Vec<Mark> = Vec::new();
    let mut joined: Vec<usize> = Vec::new();
    let mut above: Vec<(i32, i32, usize)> = Vec::new();
    let mut runs: Vec<(i32, i32, usize)> = Vec::new();
    for y in 0..area.h {
        let row = &gray.row((area.y + y) as u32)[area.x as usize..area.right() as usize];
        runs.clear();
        let (mut x, mut first) = (0, 0);
        while x < row.len() {
            if row[x] >= threshold {
                x += 1;
                continue;
            }
            let start = x;
            while x < row.len() && row[x] < threshold {
                x += 1;
            }
            let (start, end) = (start as i32, x as i32);
            let run = Mark {
                left: start,
                top: y,
                right: end,
                bottom: y + 1,
                pixels: (end - start) as u32,
            };
            // The runs above that touch this one, corners included.
            while first < above.len() && above[first].1 < start {
                first += 1;
            }
            let mut own: Option<usize> = None;
            for &(_, _, i) in above[first..].iter().take_while(|a| a.0 <= end) {
                let i = root(&mut joined, i);
                match own {
                    None => own = Some(i),
                    Some(o) if o != i => {
                        let other = marks[i];
                        marks[o].join(&other);
                        joined[i] = o;
                    }
                    _ => {}
                }
            }
            let i = match own {
                Some(i) => {
                    marks[i].join(&run);
                    i
                }
                None => {
                    joined.push(marks.len());
                    marks.push(run);
                    marks.len() - 1
                }
            };
            runs.push((start, end, i));
        }
        // The marks no run of this row goes on with are complete; the others are numbered again,
        // so that the lists stay short.
        let mut number = vec![usize::MAX; marks.len()];
        let mut going_on = Vec::with_capacity(runs.len());
        for run in &mut runs {
            let i = root(&mut joined, run.2);
            if number[i] == usize::MAX {
                number[i] = going_on.len();
                going_on.push(marks[i]);
            }
            run.2 = number[i];
        }
        for (i, m) in marks.iter().enumerate() {
            if joined[i] == i && number[i] == usize::MAX {
                complete.push(*m);
            }
        }
        joined.clear();
        joined.extend(0..going_on.len());
        marks = going_on;
        std::mem::swap(&mut above, &mut runs);
    }
    complete.extend(marks);
    complete
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill(g: &mut GrayImage, x0: u32, y0: u32, w: u32, h: u32, v: u8) {
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                g.set(x, y, v);
            }
        }
    }

    /// Rows of letters like "H", 2.5 mm tall at 300 DPI, of an ink up to 100 levels lighter than
    /// `ink`, with as many gaps of the gray `gap` in the strokes of each letter as `gaps` tells,
    /// at most three, and with the gray `between` in the spaces of the letters of a word, on
    /// paper with some noise.
    fn print(ink: u8, gap: u8, gaps: fn(u32) -> usize, between: u8) -> GrayImage {
        let mut g = GrayImage::filled(1200, 900, 250);
        for row in 0..14 {
            for column in 0..30 {
                let (x, y) = (60 + column * 36, 50 + row * 58);
                fill(&mut g, x, y, 5, 30, ink);
                fill(&mut g, x + 17, y, 5, 30, ink);
                fill(&mut g, x + 5, y + 13, 12, 4, ink);
                let breaks = [(10, 13, 3, 4), (0, 6, 5, 3), (17, 22, 5, 3)];
                for &(dx, dy, w, h) in breaks.iter().take(gaps(row * 30 + column)) {
                    fill(&mut g, x + dx, y + dy, w, h, gap);
                }
                if column % 5 != 4 {
                    fill(&mut g, x + 22, y + 26, 14, 4, between);
                }
            }
        }
        let mut seed = 5u32;
        for v in g.data_mut() {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let noise = seed >> 16;
            if *v == 250 {
                *v -= (noise % 12) as u8;
            } else if *v == ink {
                *v += (noise % 100) as u8;
            }
        }
        g
    }

    #[test]
    fn a_light_print_gets_a_higher_threshold() {
        let adjustment = |g: &GrayImage| light_print_adjustment(g, g.rect(), 300);
        assert_eq!(adjustment(&print(40, 172, |_| 0, 250)), 0);
        // The gaps came out lighter than Otsu's threshold, between the ink and the paper.
        let light = print(40, 172, |_| 3, 250);
        let otsu = super::super::otsu_threshold_of(&light) as i32;
        let found = adjustment(&light);
        assert!(otsu <= 172 && otsu + found > 172, "{otsu} + {found}");
        assert!(found <= MAX_LIGHT_ADJUSTMENT);
        // A few letters are broken in a clear print too.
        let few = print(40, 172, |n| usize::from(n % 5 == 0), 250);
        assert_eq!(adjustment(&few), 0);
        // And where the ink is black, what is missing is missing.
        let mut black = light.clone();
        for v in black.data_mut() {
            if *v < 140 {
                *v /= 16;
            }
        }
        assert_eq!(adjustment(&black), 0);
        // Nothing to go by.
        let blank = GrayImage::filled(600, 600, 250);
        assert_eq!(light_print_adjustment(&blank, blank.rect(), 300), 0);
        assert_eq!(
            light_print_adjustment(&light, Rect::new(0, 0, 0, 0), 300),
            0
        );
    }

    #[test]
    fn letters_that_would_touch_keep_the_threshold() {
        let close = print(40, 172, |_| 1, 170);
        assert!(!costs(&close, close.rect(), 300).is_empty(), "it is light");
        assert_eq!(light_print_adjustment(&close, close.rect(), 300), 0);
    }

    /// Only what is narrow, and a little lighter than the threshold, is a gap in a stroke.
    #[test]
    fn gaps_are_narrow() {
        let share = |gap: (u32, u8)| {
            let mut g = GrayImage::filled(300, 100, 250);
            fill(&mut g, 20, 40, 100, 4, 60);
            fill(&mut g, 120 + gap.0, 40, 100, 4, 60);
            fill(&mut g, 120, 40, gap.0, 4, gap.1);
            let cells = Cells::new(g.rect(), 300);
            let screened = vec![false; (cells.across * cells.down) as usize];
            gaps_in_strokes(&g, g.rect(), 150, &cells, &screened)
        };
        // 4 x 4 pixels of a gap in two strokes of 100 x 4 pixels, or one of 204 when filled.
        assert!((share((4, 155)) - 2.0 * 16.0 / (4.0 * 104.0)).abs() < 1e-9);
        assert_eq!(share((5, 155)), 0.0, "too wide");
        assert_eq!(share((4, 149)), 0.0, "ink");
        assert_eq!(share((4, 175)), 0.0, "much lighter");
        assert_eq!(share((4, 250)), 0.0, "paper");
    }

    #[test]
    fn every_mark_is_found_once() {
        let mut g = GrayImage::filled(300, 200, 255);
        // A "U", whose two stems join at the bottom, and a ring.
        fill(&mut g, 20, 20, 4, 30, 0);
        fill(&mut g, 40, 20, 4, 30, 0);
        fill(&mut g, 20, 46, 24, 4, 0);
        fill(&mut g, 150, 20, 30, 30, 0);
        fill(&mut g, 155, 25, 20, 20, 255);
        // Two squares that touch by a corner only.
        fill(&mut g, 150, 130, 10, 10, 0);
        fill(&mut g, 160, 140, 10, 10, 0);
        let marks = marks_of(&g, Rect::new(10, 10, 280, 180), 128);
        let found: Vec<[i32; 5]> = marks
            .iter()
            .map(|m| [m.left, m.top, m.right, m.bottom, m.pixels as i32])
            .collect();
        assert_eq!(
            found,
            [
                [10, 10, 34, 40, 2 * 4 * 26 + 24 * 4],
                [140, 10, 170, 40, 900 - 400],
                [140, 120, 160, 140, 200]
            ]
        );
    }
}

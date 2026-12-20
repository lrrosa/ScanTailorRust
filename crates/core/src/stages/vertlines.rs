//! ScanTailor's detection of the folding line of a spread: `VertLineFinder::findLines()`, its
//! `HoughLineDetector`, and `PageLayoutEstimator::tryCutAtFoldingLine()`, which upstream runs
//! before it looks for whitespace to cut at. This port cuts at whitespace and then looks for the
//! fold itself ([`super::spine`]); the original is here to compare with, as the split detection
//! `lines` ([`crate::params::SplitDetection::Lines`]).
//!
//! At 100 DPI, a thin vertical line darker than its sides (narrower than 11 pixels, longer than
//! 19) is found by subtracting a vertical maximum filter from a horizontal one, and its pixels
//! vote, weighted by their contrast, in a Hough transform over lines up to 7 degrees from the
//! vertical. The peaks of the transform strong enough for a line along 1.8 times the height
//! are lines; overlapping ones are grouped, the strongest of each group taken.
use scantailor_imageproc::GrayImage;
use scantailor_imageproc::morphology::{close_gray, erode_gray};
use scantailor_imageproc::scale::scale_to_gray;

use super::split::{CutLine, SplitLayout};
use crate::params::LayoutType;

/// The resolution the analysis gives, and the one the lines are looked for at.
const INPUT_DPI: f64 = 300.0;
const DPI: f64 = 100.0;
/// The lines `tryCutAtFoldingLine()` asks for.
const MAX_LINES: usize = 8;
const LINE_THICKNESS: f64 = 5.0;
const MAX_ANGLE: f64 = 7.0;
const ANGLE_STEP: f64 = 0.25;
/// Areas this close to the left and right edges are left out, in millimeters.
const MARGIN_MM: f64 = 3.5;

/// A line found, as the x of its ends at the top and the bottom of the image, in fractions of
/// the width, and the strength of its peak in the Hough transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoundLine {
    pub line: CutLine,
    pub quality: u32,
}

impl FoundLine {
    fn center(&self) -> f64 {
        0.5 * (self.line.top + self.line.bottom)
    }
}

/// `tryCutAtFoldingLine()`: the layout of `gray300` (the oriented image at about 300 DPI) cut at
/// the vertical lines found on it, or `None` when they give none (then upstream cuts at
/// whitespace). `layout_type` is not [`LayoutType::SinglePageUncut`].
pub fn cut_at_folding_line(gray300: &GrayImage, layout_type: LayoutType) -> Option<SplitLayout> {
    let (w, h) = gray300.size();
    let num_pages = match layout_type {
        LayoutType::Auto => super::split::advise_num_pages(w as f64, h as f64),
        LayoutType::SinglePageUncut | LayoutType::PagePlusOffcut => 1,
        LayoutType::TwoPages => 2,
    };
    let mut lines = find_lines(gray300, MAX_LINES);
    lines.sort_by(|a, b| a.center().total_cmp(&b.center()));
    log::debug!(
        "vertical lines: {:?}",
        lines
            .iter()
            .map(|l| (l.line.top, l.line.bottom, l.quality))
            .collect::<Vec<_>>()
    );
    // In fractions of the width: the center of the image is at 0.5.
    let center = 0.5;
    if num_pages == 1 {
        // All lines close to one edge are no edges of a page: the one closest to the center.
        if lines.len() > 1 {
            let (first, last) = (lines[0], lines[lines.len() - 1]);
            let (l, r) = (center - first.center(), center - last.center());
            let threshold = 0.3 * center;
            if (l < 0.0) == (r < 0.0) && l.abs() >= threshold && r.abs() >= threshold {
                lines = vec![if l.abs() < r.abs() { first } else { last }];
            }
        }
        single_page(layout_type, &lines, center)
    } else {
        // Lines too close to the edges are not between two pages.
        lines.retain(|l| (l.center() - center).abs() <= 0.6 * center);
        let best = lines.iter().min_by(|a, b| {
            (a.center() - center)
                .abs()
                .total_cmp(&(b.center() - center).abs())
        })?;
        Some(SplitLayout::TwoPages { split: best.line })
    }
}

/// `autoDetectSinglePageLayout()`.
fn single_page(layout_type: LayoutType, lines: &[FoundLine], center: f64) -> Option<SplitLayout> {
    let near_edge = |l: &FoundLine| (center - l.center()).abs() > 0.65 * center;
    // No line close to an edge: one page, uncut (which an offcut is not).
    if layout_type != LayoutType::PagePlusOffcut
        && !lines.first().is_some_and(near_edge)
        && !(lines.len() > 1 && near_edge(&lines[lines.len() - 1]))
    {
        return Some(SplitLayout::SinglePageUncut);
    }
    match lines {
        [] => None,
        [line] if line.center() < center => Some(SplitLayout::SinglePageCut {
            left: line.line,
            right: CutLine::vertical(1.0),
        }),
        [line] => Some(SplitLayout::SinglePageCut {
            left: CutLine::vertical(0.0),
            right: line.line,
        }),
        [first, .., last] => Some(SplitLayout::SinglePageCut {
            left: first.line,
            right: last.line,
        }),
    }
}

/// `VertLineFinder::findLines()`: up to `max_lines` vertical lines of `gray300`, the strongest
/// of each group of overlapping ones, from the strongest.
pub fn find_lines(gray300: &GrayImage, max_lines: usize) -> Vec<FoundLine> {
    let scale = DPI / INPUT_DPI;
    let w = ((gray300.width() as f64 * scale).round() as u32).max(1);
    let h = ((gray300.height() as f64 * scale).round() as u32).max(1);
    let gray100 = scale_to_gray(gray300, w, h);
    // Light across a thin vertical dark line, dark along it: what is left is the line.
    let across = erode_gray(&gray100, (11, 1), 0x00);
    let along = erode_gray(&gray100, (1, 11), 0x00);
    let lines = GrayImage::from_raw(
        w,
        h,
        across
            .data()
            .iter()
            .zip(along.data())
            .map(|(&a, &b)| a.saturating_sub(b))
            .collect(),
    );
    drop((across, along));
    // Short segments removed.
    let raster = close_gray(&lines, (1, 19), 0x00);

    let steps = (MAX_ANGLE / ANGLE_STEP) as i32;
    let mut hough = Hough::new(
        (w, h),
        LINE_THICKNESS,
        -steps as f64 * ANGLE_STEP,
        ANGLE_STEP,
        (2 * steps + 1) as usize,
    );
    let weights = weight_table();
    let margin = (0.5 + MARGIN_MM / 25.4 * DPI).floor() as u32;
    for y in 0..h {
        let row = &raster.data()[(y * w) as usize..((y + 1) * w) as usize];
        for x in margin..w.saturating_sub(margin) {
            let v = row[x as usize];
            if v > 1 {
                hough.add(x, y, weights[v as usize]);
            }
        }
    }
    let min_quality = (h as f64 * LINE_THICKNESS * 1.8) as u32 + 1;

    // Lines that overlap across the height are one group; its strongest line is its leader.
    struct Group {
        leader: FoundLine,
        left: f64,
        right: f64,
    }
    let mut groups: Vec<Group> = Vec::new();
    for (uv, distance, quality) in hough.lines(min_quality) {
        let at = |y: f64| (distance - y * uv.1) / uv.0;
        let (top, bottom) = (at(0.0), at(h as f64));
        let (left, right) = (top.min(bottom), top.max(bottom));
        let line = FoundLine {
            line: CutLine {
                top: top / w as f64,
                bottom: bottom / w as f64,
            },
            quality,
        };
        let mut home: Option<usize> = None;
        let mut i = 0;
        while i < groups.len() {
            let g = &groups[i];
            if g.left <= right && g.right >= left {
                match home {
                    Some(k) => {
                        let other = groups.remove(i);
                        let g = &mut groups[k];
                        g.left = g.left.min(other.left);
                        g.right = g.right.max(other.right);
                        if other.leader.quality > g.leader.quality {
                            g.leader = other.leader;
                        }
                        continue;
                    }
                    None => {
                        let g = &mut groups[i];
                        g.left = g.left.min(left);
                        g.right = g.right.max(right);
                        if quality > g.leader.quality {
                            g.leader = line;
                        }
                        home = Some(i);
                    }
                }
            }
            i += 1;
        }
        if home.is_none() {
            groups.push(Group {
                leader: line,
                left,
                right,
            });
        }
    }
    groups
        .into_iter()
        .take(max_lines)
        .map(|g| g.leader)
        .collect()
}

/// `VertLineFinder::buildWeightTable()`: the vote of a pixel by its level, from 2 for the
/// faintest to 9, in segments that double.
fn weight_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let (mut level, mut weight, mut segment, mut prev) = (0usize, 2u32, 2usize, 1usize);
    while level < 256 {
        let limit = (level + segment).min(256);
        table[level..limit].fill(weight);
        level = limit;
        weight += 1;
        segment += prev;
        prev = segment;
    }
    table
}

/// `HoughLineDetector`: votes for lines by their angle and their distance from the origin.
struct Hough {
    resolution: f64,
    bias: f64,
    unit_vectors: Vec<(f64, f64)>,
    width: usize,
    histogram: Vec<u32>,
}

impl Hough {
    fn new(size: (u32, u32), resolution: f64, start: f64, step: f64, angles: usize) -> Self {
        let (max_x, max_y) = (size.0 as f64 - 1.0, size.1 as f64 - 1.0);
        let checkpoints = [(max_x, max_y), (max_x, 0.0), (0.0, max_y)];
        let (mut max_d, mut min_d) = (0.0f64, 0.0f64);
        let unit_vectors: Vec<(f64, f64)> = (0..angles)
            .map(|i| {
                let a = (start + step * i as f64).to_radians();
                let uv = (a.cos(), a.sin());
                for (x, y) in checkpoints {
                    let d = uv.0 * x + uv.1 * y;
                    max_d = max_d.max(d);
                    min_d = min_d.min(d);
                }
                uv
            })
            .collect();
        let bias = -min_d;
        let width = ((max_d + bias) / resolution + 0.5) as usize + 1;
        Self {
            resolution,
            bias,
            unit_vectors,
            width,
            histogram: vec![0; width * angles],
        }
    }

    fn add(&mut self, x: u32, y: u32, weight: u32) {
        let (x, y) = (x as f64, y as f64);
        for (i, uv) in self.unit_vectors.iter().enumerate() {
            let bin = ((uv.0 * x + uv.1 * y + self.bias) / self.resolution + 0.5) as usize;
            self.histogram[i * self.width + bin] += weight;
        }
    }

    /// `findLines()`: (normal unit vector, distance, quality) of the peaks of at least
    /// `min_quality`, the strongest first.
    fn lines(&self, min_quality: u32) -> Vec<((f64, f64), f64, u32)> {
        let (w, h) = (self.width, self.unit_vectors.len());
        let peaks = histogram_peaks(&self.histogram, w, h, min_quality);
        let mut seen = vec![false; peaks.len()];
        let mut out = Vec::new();
        for start in 0..peaks.len() {
            if !peaks[start] || seen[start] {
                continue;
            }
            // The component of peaks (8-connected); its seed is its first bin.
            let (mut l, mut t, mut r, mut b) = (start % w, start / w, start % w, start / w);
            let mut stack = vec![start];
            seen[start] = true;
            while let Some(i) = stack.pop() {
                let (x, y) = (i % w, i / w);
                (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
                for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                        let j = ny * w + nx;
                        if peaks[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            let (cx, cy) = ((l + r) / 2, (t + b) / 2);
            let distance = (cx as f64 + 0.5) * self.resolution - self.bias;
            out.push((self.unit_vectors[cy], distance, self.histogram[start]));
        }
        out.sort_by_key(|l| std::cmp::Reverse(l.2));
        out
    }
}

/// `findHistogramPeaks()`: the bins of `hist` (`w` x `h`) of at least `lower` with no greater
/// bin within 2, and none of the same value next to a greater one.
fn histogram_peaks(hist: &[u32], w: usize, h: usize, lower: u32) -> Vec<bool> {
    let candidates = peak_candidates(hist, w, h, lower);
    // The bins around the candidates, one more: a candidate that loses its place had a bin of
    // its value beside it with a greater one beyond.
    let mut raised = hist.to_vec();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if candidates[i] {
                continue;
            }
            let near = (y.saturating_sub(2)..=(y + 2).min(h - 1)).any(|ny| {
                (x.saturating_sub(2)..=(x + 2).min(w - 1)).any(|nx| candidates[ny * w + nx])
            });
            if near {
                raised[i] += 1;
            }
        }
    }
    let again = peak_candidates(&raised, w, h, lower);
    // The components of candidates with a bin that changed are not peaks.
    let mut peaks = candidates.clone();
    let mut seen = vec![false; peaks.len()];
    for start in 0..peaks.len() {
        if !candidates[start] || again[start] || seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        while let Some(i) = stack.pop() {
            peaks[i] = false;
            let (x, y) = (i % w, i / w);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let j = ny * w + nx;
                    if candidates[j] && !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
    }
    peaks
}

/// `findPeakCandidates()`: the bins of at least `lower` with no greater bin in their 5 x 5
/// neighborhood.
fn peak_candidates(hist: &[u32], w: usize, h: usize, lower: u32) -> Vec<bool> {
    let mut maxed = vec![0u32; hist.len()];
    for y in 0..h {
        for x in 0..w {
            let mut m = 0;
            for ny in y.saturating_sub(2)..=(y + 2).min(h - 1) {
                for nx in x.saturating_sub(2)..=(x + 2).min(w - 1) {
                    m = m.max(hist[ny * w + nx]);
                }
            }
            maxed[y * w + x] = m;
        }
    }
    hist.iter()
        .zip(&maxed)
        .map(|(&v, &m)| v >= lower && v == m)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A spread at 300 DPI: light paper, lines of text on both pages, and a thin dark line at
    /// `fold` (a fraction of the width) tilted by `tilt` pixels over the height.
    fn spread(w: u32, h: u32, fold: f64, tilt: f64) -> GrayImage {
        let mut g = GrayImage::filled(w, h, 225);
        for y in 0..h {
            let x0 = fold * w as f64 + tilt * y as f64 / h as f64;
            for dx in -2i32..=2 {
                let x = (x0 as i32 + dx).clamp(0, w as i32 - 1) as u32;
                g.set(x, y, if dx.abs() <= 1 { 90 } else { 150 });
            }
        }
        for line in 0..20 {
            let y0 = 150 + line * 60;
            for x in (150..w - 150).step_by(23) {
                if (x as f64 - fold * w as f64).abs() < 120.0 {
                    continue;
                }
                for y in y0..y0 + 25 {
                    for dx in 0..10 {
                        g.set(x + dx, y, 30);
                    }
                }
            }
        }
        g
    }

    #[test]
    fn the_weights_grow_by_doubling_segments() {
        let t = weight_table();
        assert_eq!(
            (t[0], t[1], t[2], t[4], t[5], t[10], t[11]),
            (2, 2, 3, 3, 4, 4, 5)
        );
        assert_eq!((t[190], t[191], t[255]), (8, 9, 9));
    }

    #[test]
    fn a_fold_line_is_found_and_cuts_the_spread() {
        let g = spread(2400, 1500, 0.47, 30.0);
        let lines = find_lines(&g, MAX_LINES);
        let fold = lines
            .iter()
            .find(|l| (l.center() - (0.47 + 15.0 / 2400.0)).abs() < 0.005)
            .unwrap_or_else(|| panic!("{lines:?}"));
        // Tilted as drawn, to within a step of the transform.
        let tilt = (fold.line.bottom - fold.line.top) * 2400.0;
        assert!((tilt - 30.0).abs() < 12.0, "{fold:?}");
        let Some(SplitLayout::TwoPages { split }) = cut_at_folding_line(&g, LayoutType::Auto)
        else {
            panic!("no split");
        };
        assert!((split.top - fold.line.top).abs() < 1e-9, "{split:?}");
    }

    #[test]
    fn without_lines_there_is_no_cut_but_on_a_single_page() {
        let mut g = GrayImage::filled(2400, 1500, 225);
        for y in (200..1300).step_by(60) {
            for x in 200..2200 {
                for dy in 0..20 {
                    if x % 23 < 10 {
                        g.set(x, y + dy, 30);
                    }
                }
            }
        }
        assert_eq!(cut_at_folding_line(&g, LayoutType::TwoPages), None);
        // One page with no line near an edge: uncut, as upstream has it.
        let page = GrayImage::filled(1500, 2400, 225);
        assert_eq!(
            cut_at_folding_line(&page, LayoutType::Auto),
            Some(SplitLayout::SinglePageUncut)
        );
        assert_eq!(cut_at_folding_line(&page, LayoutType::PagePlusOffcut), None);
    }
}

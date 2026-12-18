//! The fold between the two pages of a spread: an addition of this port, after the
//! `SpineDarknessFinder` of ScanTailor Spectre. The split stage cuts a spread in the middle of
//! the widest whitespace between the pages, which misses the fold when the inner margins differ
//! (a booklet whose pages shift in the scanner, a gutter shadow on one side) or picks another
//! gap when one page is mostly blank. The fold, where the scan shows it, is the real edge of the
//! two pages.
//!
//! A fold shows as a thin line darker than the paper on both sides of it: the crease of a
//! stapled booklet, the bottom of the gutter shadow of a bound book, the edge where two sheets
//! meet. The search runs at 100 DPI, along straight lines up to 2 degrees from the vertical,
//! between the whitespace split and the middle of the image and a little beyond them. On every
//! row a line is dark where its darkest pixel within 3 px is clearly darker than the brighter of
//! the two stripes of paper 8 to 12 px to its sides. A fold is dark along a long run of rows,
//! without breaks of more than a few rows: content crosses a fold only briefly. Thin lines that
//! are much darker than the paper, with a light pixel beside them (a rule, the side of a frame,
//! a stroke of a letter), neither count for it nor break it. Among the lines with the longest
//! runs and those beside them (which see the same fold), the fold is the deepest valley: there
//! the crease is darker than the pixels 3 to 5 px away, not merely the dark side of a shadow. It is taken only when its run covers a good part
//! of the height and it crosses content on few rows.

use rayon::prelude::*;
use scantailor_imageproc::conncomp::find_components;
use scantailor_imageproc::scale::scale_to_gray;
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage};

use super::split::CutLine;

/// Resolution of the image the split stage works on, and of the search, in DPI.
const INPUT_DPI: f64 = 300.0;
const DPI: f64 = 100.0;
/// The search reaches this fraction of the width beyond the whitespace split and the middle.
const WINDOW: f64 = 0.06;
/// The steepest line tried, and the step between lines, in degrees from the vertical.
const MAX_TILT: f64 = 2.0;
const TILT_STEP: f64 = 0.25;
/// Pixels from a line to the far sides of the stripes of paper beside it, and their width.
const PAPER_FAR: usize = 12;
const PAPER_WIDTH: usize = 5;
/// Pixels from a line to the far side of the pixels the depth of its valley is measured against.
const VALLEY_FAR: usize = 5;
/// Half width of the line, in pixels: its darkest pixel is taken within it.
const HALF_LINE: usize = 3;
/// A row is dark on a line when its darkest pixel is this much darker than the paper.
const MIN_DARKNESS: f32 = 20.0;
/// A thin line: this much darker than the paper, and this much darker than the lightest pixel
/// within the half width.
const THIN_DARKNESS: f32 = 60.0;
const THIN_RANGE: f32 = 50.0;
/// Rows of other things that do not break a fold.
const MAX_GAP: u32 = 4;
/// The depth of the valley a row adds at most, gray levels.
const MAX_VALLEY: f32 = 40.0;
/// Lines whose run is at least this fraction of the longest one compete on depth.
const NEAR_RUN: f64 = 0.9;
/// A fold is dark along at least this fraction of the image height, without breaks,
const MIN_RUN: f64 = 0.3;
/// and crosses content on at most this fraction of the rows.
const MAX_CONTENT: f64 = 0.1;
/// Ink of the content, and the content that is not: specks, and thin vertical lines.
const INK: u8 = 140;
const MIN_COMPONENT: i32 = 3;
const MAX_ELONGATION: f64 = 6.0;
/// Printed lines, at 300 DPI: the darkest pixel is looked for this far from the line, the paper
/// in stripes between these distances from it, and the edges of the line at most this far.
const SHARP_SEARCH: i64 = 6;
const SHARP_PAPER: (i64, i64) = (25, 36);
const SHARP_REACH: i64 = 60;
/// A row is dark on the line when it is this much darker than the paper, and sharp when it is
/// this much darker and at most this many pixels wide at half its depth (0.17 mm).
const SHARP_DARK_ROW: f32 = 15.0;
const SHARP_DARKNESS: f32 = 40.0;
const SHARP_WIDTH: i64 = 2;
/// A line sharp on this fraction of its dark rows is printed.
const MAX_SHARP: f64 = 0.5;

/// One line of the search, at the end of it.
#[derive(Clone, Copy, Debug)]
struct Line {
    /// Column at mid-height, at 100 DPI.
    x: usize,
    /// Horizontal shift per row.
    tan: f64,
    /// Longest run of dark rows, without breaks.
    run: u32,
    /// Sum of the depths of the valley over the dark rows.
    valley: f32,
    /// Rows where the line crosses content.
    content: u32,
}

/// Finds the fold of a spread in `gray300`, the oriented image at about 300 DPI. `split_x` is the
/// whitespace split at mid-height, in pixels of `gray300`. Returns the fold as a cutter line.
pub(crate) fn find_fold(gray300: &GrayImage, split_x: f64) -> Option<CutLine> {
    let (w300, h300) = gray300.size();
    let scale = DPI / INPUT_DPI;
    let w = (w300 as f64 * scale).round() as u32;
    let h = (h300 as f64 * scale).round() as u32;
    let margin = PAPER_FAR + HALF_LINE;
    if w < 2 * margin as u32 + 8 || h < 30 {
        return None;
    }
    let gray = scale_to_gray(gray300, w, h);
    let content = content_boxes(&gray);

    let split_x = split_x * w as f64 / w300 as f64;
    let middle = 0.5 * w as f64;
    let window = WINDOW * w as f64;
    let first = (split_x.min(middle) - window).max(margin as f64) as usize;
    let last = (split_x.max(middle) + window).min((w as usize - 1 - margin) as f64) as usize;
    if first > last {
        return None;
    }

    let steps = (MAX_TILT / TILT_STEP).round() as i32;
    let tilts: Vec<Vec<Line>> = (-steps..=steps)
        .into_par_iter()
        .map(|step| {
            let tan = (step as f64 * TILT_STEP).to_radians().tan();
            search(&gray, &content, first, last, tan)
        })
        .collect();

    // The lines beside one of the longest runs see the same fold, which may waver a little.
    let longest = tilts.iter().flatten().map(|l| l.run).max()?;
    let near = |l: &Line| l.run as f64 >= NEAR_RUN * longest as f64;
    let mut fold: Option<&Line> = None;
    for lines in &tilts {
        for (j, line) in lines.iter().enumerate() {
            let beside = &lines[j.saturating_sub(HALF_LINE)..=(j + HALF_LINE).min(lines.len() - 1)];
            if beside.iter().any(near) && fold.is_none_or(|f| line.valley > f.valley) {
                fold = Some(line);
            }
        }
    }
    let fold = fold?;
    let (run, crossed) = (longest as f64 / h as f64, fold.content as f64 / h as f64);
    log::debug!(
        "fold at x={} ({:+.2} deg): dark run {run:.2} of the height, crosses content on {crossed:.2}",
        fold.x,
        fold.tan.atan().to_degrees()
    );
    if run < MIN_RUN || crossed > MAX_CONTENT {
        return None;
    }
    let x = fold.x as f64 + 0.5;
    let half = 0.5 * h as f64 * fold.tan;
    let line = CutLine {
        top: ((x - half) / w as f64).clamp(0.0, 1.0),
        bottom: ((x + half) / w as f64).clamp(0.0, 1.0),
    };
    if is_printed(gray300, line) {
        log::debug!("the fold is a printed line");
        return None;
    }
    Some(line)
}

/// Whether `line`, in `gray300`, is printed rather than a fold: on most of the rows where it is
/// dark, it is as sharp as a rule (a fold is softer: wider for its depth). Faint and thin rules
/// (a colored frame, a hairline) are not dark enough at 100 DPI to be taken for thin lines in the
/// search.
fn is_printed(gray300: &GrayImage, line: CutLine) -> bool {
    let (w, h) = (gray300.width() as i64, gray300.height());
    let (mut dark_rows, mut sharp_rows) = (0u32, 0u32);
    for y in (0..h).step_by(3) {
        let f = (y as f64 + 0.5) / h as f64;
        let x = ((line.top + (line.bottom - line.top) * f) * w as f64) as i64;
        if x - SHARP_REACH < 0 || x + SHARP_REACH >= w {
            continue;
        }
        let row = gray300.row(y);
        let at = |i: i64| row[i as usize] as f32;
        let mean = |a: i64, b: i64| (a..=b).map(at).sum::<f32>() / (b - a + 1) as f32;
        let Some(k) = (x - SHARP_SEARCH..=x + SHARP_SEARCH).min_by_key(|&i| row[i as usize]) else {
            continue;
        };
        let (near, far) = SHARP_PAPER;
        let paper = mean(k - far, k - near).max(mean(k + near, k + far));
        let darkness = paper - at(k);
        if darkness < SHARP_DARK_ROW {
            continue;
        }
        dark_rows += 1;
        let half = paper - 0.5 * darkness;
        let (mut l, mut r) = (k, k);
        while l > x - SHARP_REACH && at(l - 1) < half {
            l -= 1;
        }
        while r < x + SHARP_REACH && at(r + 1) < half {
            r += 1;
        }
        if darkness >= SHARP_DARKNESS && r - l < SHARP_WIDTH {
            sharp_rows += 1;
        }
    }
    dark_rows > 0 && sharp_rows as f64 >= MAX_SHARP * dark_rows as f64
}

/// The content, as the boxes of the ink components, without specks and thin vertical lines.
fn content_boxes(gray: &GrayImage) -> BinaryImage {
    let ink = BinaryImage::from_gray(gray, INK);
    let mut boxes = BinaryImage::new(gray.width(), gray.height());
    let (_, components) = find_components(&ink, Connectivity::Conn8);
    for c in components {
        let r = c.rect;
        if r.w < MIN_COMPONENT || r.h < MIN_COMPONENT || r.h as f64 > MAX_ELONGATION * r.w as f64 {
            continue;
        }
        boxes.fill_rect(r, BWColor::Black);
    }
    boxes
}

/// The lines through the columns `first..=last` at mid-height, shifting `tan` px per row.
fn search(
    gray: &GrayImage,
    content: &BinaryImage,
    first: usize,
    last: usize,
    tan: f64,
) -> Vec<Line> {
    let (w, h) = (gray.width() as i64, gray.height());
    let margin = PAPER_FAR + HALF_LINE;
    let n = last - first + 1;
    let len = n + 2 * margin;
    let mut lines: Vec<Line> = (0..n)
        .map(|j| Line {
            x: first + j,
            tan,
            run: 0,
            valley: 0.0,
            content: 0,
        })
        .collect();
    let mut current = vec![0u32; n];
    let mut gap = vec![0u32; n];
    let mut samples = vec![0f32; len];
    let mut sums = vec![0f32; len + 1];
    for y in 0..h {
        let shift = ((y as f64 + 0.5 - 0.5 * h as f64) * tan).round() as i64;
        let row = gray.row(y);
        let start = first as i64 - margin as i64 + shift;
        for (i, s) in samples.iter_mut().enumerate() {
            *s = row[(start + i as i64).clamp(0, w - 1) as usize] as f32;
        }
        for i in 0..len {
            sums[i + 1] = sums[i] + samples[i];
        }
        let mean = |from: usize, to: usize| (sums[to + 1] - sums[from]) / (to + 1 - from) as f32;
        for j in 0..n {
            let i = j + margin;
            let near = &samples[i - HALF_LINE..=i + HALF_LINE];
            let darkest = near.iter().copied().fold(f32::MAX, f32::min);
            let lightest = near.iter().copied().fold(f32::MIN, f32::max);
            let left = mean(i - PAPER_FAR, i - PAPER_FAR + PAPER_WIDTH - 1);
            let right = mean(i + PAPER_FAR - PAPER_WIDTH + 1, i + PAPER_FAR);
            let darkness = left.max(right) - darkest;
            let thin = darkness >= THIN_DARKNESS && lightest - darkest >= THIN_RANGE;
            let dark = darkness >= MIN_DARKNESS && !thin;
            let line = &mut lines[j];
            if dark || thin {
                if gap[j] > MAX_GAP {
                    current[j] = 0;
                }
                gap[j] = 0;
            } else {
                gap[j] += 1;
            }
            if dark {
                current[j] += 1;
                line.run = line.run.max(current[j]);
                let beside =
                    mean(i - VALLEY_FAR, i - HALF_LINE).min(mean(i + HALF_LINE, i + VALLEY_FAR));
                line.valley += (beside - samples[i]).clamp(0.0, MAX_VALLEY);
            }
            let x = (first + j) as i64 + shift;
            if (0..w).contains(&x) && content.get(x as u32, y) {
                line.content += 1;
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A spread at 300 DPI on paper of 235, with a crease of `crease` gray at `fold_x` (at the
    /// top; it leans `lean` px to the right at the bottom) and a soft shadow right of it.
    fn spread_with_fold(w: u32, h: u32, fold_x: f64, lean: f64, crease: u8) -> GrayImage {
        let mut g = GrayImage::filled(w, h, 235);
        for y in 0..h {
            let x0 = fold_x + lean * y as f64 / h as f64;
            for x in 0..w {
                let d = x as f64 - x0;
                let mut v = 235.0;
                if (0.0..60.0).contains(&d) {
                    v -= 25.0 * (1.0 - d / 60.0);
                }
                if d.abs() < 3.0 {
                    v = v.min(crease as f64);
                }
                g.set(x, y, v.round() as u8);
            }
        }
        g
    }

    #[test]
    fn finds_a_faint_crease() {
        let (w, h) = (2400, 1500);
        let g = spread_with_fold(w, h, 1150.0, 30.0, 200);
        let fold = find_fold(&g, 1300.0).expect("a fold");
        let (top, bottom) = (fold.top * w as f64, fold.bottom * w as f64);
        assert!((top - 1150.0).abs() < 6.0, "top at {top}");
        assert!((bottom - 1180.0).abs() < 6.0, "bottom at {bottom}");
    }

    #[test]
    fn no_fold_on_plain_paper() {
        let g = GrayImage::filled(2400, 1500, 235);
        assert_eq!(find_fold(&g, 1200.0), None);
    }

    #[test]
    fn a_faint_rule_is_not_a_fold() {
        // The side of a frame printed in a light color: as dark as a crease at 100 DPI, but sharp.
        let mut g = GrayImage::filled(2400, 1500, 235);
        for y in 200..1300 {
            g.set(1200, y, 160);
            g.set(1201, y, 160);
        }
        assert_eq!(find_fold(&g, 1200.0), None);
    }

    #[test]
    fn a_black_rule_is_not_a_fold() {
        let mut g = GrayImage::filled(2400, 1500, 235);
        for y in 100..1400 {
            for x in 1200..1203 {
                g.set(x, y, 20);
            }
        }
        assert_eq!(find_fold(&g, 1200.0), None);
    }
}

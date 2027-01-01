//! Stage 2, "Split Pages". Port of the whitespace based detection of `PageLayoutEstimator`
//! (`cutAtWhitespace`), after which a spread is cut at its fold where the scan shows one
//! ([`super::spine`]). The folding line detection of the original (`VertLineFinder`), which it
//! runs before looking for whitespace, is the split detection `lines` ([`super::vertlines`]).
//!
//! Before it, an addition of this port: a page scanned on a dark background (an open scanner
//! lid) often makes the image wider than tall, which the original takes for two pages. When
//! dark bands along the left or right edge leave a sheet of paper taller than wide, the image is
//! one page, cut at the edges of the paper. What is printed dark along an edge (a gray column, the
//! side of a dark cover), unlike the flat black of a scanner background, is not taken for such a
//! band. Another addition: a row of punched holes along an edge ([`super::holes`]) is not taken for
//! content, nor for the edge of an offcut.
//!
//! And what the original takes for an offcut, a piece of the next page, is cut off only when it
//! looks like one ([`offcut_at`]): on a page of several columns, a picture or a rule that touches
//! the edge of the image makes the original cut the whole outer column off, and on a loose sheet
//! the ragged edge of the paper or a speck there makes it cut the margin, close to the text.

use std::cell::LazyCell;
use std::ops::Range;

use scantailor_imageproc::conncomp::find_components;
use scantailor_imageproc::morphology::{dilate_brick, open_brick};
use scantailor_imageproc::reduce::reduce_threshold;
use scantailor_imageproc::seedfill::seed_fill;
use scantailor_imageproc::skew::{Skew, SkewFinder};
use scantailor_imageproc::span::{ContentSpanFinder, Span};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, PointF, Rect};
use serde::{Deserialize, Serialize};

use crate::params::{LayoutDirection, LayoutType, SplitDetection};
use crate::stages::content::{is_background, printed_tabs};

/// A cutter line, given by its x positions at the top and at the bottom of the oriented image,
/// as fractions of the image width. Deserializes from `{"top": .., "bottom": ..}` or from one
/// number (a vertical line).
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CutLine {
    pub top: f64,
    pub bottom: f64,
}

impl<'de> Deserialize<'de> for CutLine {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            untagged,
            expecting = "a cutter line: {\"top\": .., \"bottom\": ..} as fractions of the width, or one number"
        )]
        enum Repr {
            Vertical(f64),
            Line { top: f64, bottom: f64 },
        }
        Ok(match Repr::deserialize(d)? {
            Repr::Vertical(x) => CutLine::vertical(x),
            Repr::Line { top, bottom } => CutLine { top, bottom },
        })
    }
}

impl CutLine {
    pub fn vertical(x: f64) -> Self {
        Self { top: x, bottom: x }
    }

    fn clamped(self) -> Self {
        Self {
            top: self.top.clamp(0.0, 1.0),
            bottom: self.bottom.clamp(0.0, 1.0),
        }
    }
}

/// Result of the split stage (`PageLayout`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SplitLayout {
    /// The whole image is one page.
    SinglePageUncut,
    /// One page between two cutter lines; what lies outside them is an offcut.
    SinglePageCut { left: CutLine, right: CutLine },
    /// Two pages, on either side of the line.
    TwoPages { split: CutLine },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubPage {
    Single,
    Left,
    Right,
}

impl SubPage {
    /// Suffix of output file names (`OutputFileNameGenerator`).
    pub fn file_suffix(self) -> &'static str {
        match self {
            SubPage::Single => "",
            SubPage::Left => "_1L",
            SubPage::Right => "_2R",
        }
    }

    pub fn letter(self) -> &'static str {
        match self {
            SubPage::Single => "",
            SubPage::Left => "L",
            SubPage::Right => "R",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "" | "single" | "s" => Some(Self::Single),
            "left" | "l" => Some(Self::Left),
            "right" | "r" => Some(Self::Right),
            _ => None,
        }
    }
}

impl SplitLayout {
    /// The cutter lines, from left to right.
    pub fn lines(&self) -> Vec<CutLine> {
        match *self {
            SplitLayout::SinglePageUncut => Vec::new(),
            SplitLayout::SinglePageCut { left, right } => vec![left, right],
            SplitLayout::TwoPages { split } => vec![split],
        }
    }

    /// Checks a manual split, so that it gives no empty or crossed page (the cuts that
    /// `PageLayoutAdapter::correctPageLayoutType` of Universal's PR #167 rejects): cutter lines
    /// within the image, a split line that is not on an edge, and the left cutter of an offcut
    /// layout left of the right one at the top and at the bottom (they may meet at one end).
    pub fn check(&self) -> Result<(), String> {
        if !self
            .lines()
            .iter()
            .all(|l| (0.0..=1.0).contains(&l.top) && (0.0..=1.0).contains(&l.bottom))
        {
            return Err("cutter lines are fractions of the image width, within 0..1".into());
        }
        match *self {
            SplitLayout::SinglePageUncut => Ok(()),
            SplitLayout::TwoPages { split } => {
                if split.top.max(split.bottom) <= 0.0 || split.top.min(split.bottom) >= 1.0 {
                    Err(
                        "the split line lies on an edge of the image, so one page would be \
                         empty; use single_page_uncut for one page"
                            .into(),
                    )
                } else {
                    Ok(())
                }
            }
            SplitLayout::SinglePageCut { left, right } => {
                let (top, bottom) = (right.top - left.top, right.bottom - left.bottom);
                if top < 0.0 || bottom < 0.0 {
                    Err(
                        "the left cutter must be left of the right one at the top and at the \
                         bottom (they cross or are swapped)"
                            .into(),
                    )
                } else if top == 0.0 && bottom == 0.0 {
                    Err("the two cutters are the same line, so the page would be empty".into())
                } else {
                    Ok(())
                }
            }
        }
    }

    pub fn layout_type(&self) -> LayoutType {
        match self {
            SplitLayout::SinglePageUncut => LayoutType::SinglePageUncut,
            SplitLayout::SinglePageCut { .. } => LayoutType::PagePlusOffcut,
            SplitLayout::TwoPages { .. } => LayoutType::TwoPages,
        }
    }

    /// Page outlines in pixels of an oriented image of `w x h`, in reading order.
    pub fn pages(&self, w: f64, h: f64, direction: LayoutDirection) -> Vec<(SubPage, Vec<PointF>)> {
        let at = |line: CutLine| {
            let l = line.clamped();
            (PointF::new(l.top * w, 0.0), PointF::new(l.bottom * w, h))
        };
        match *self {
            SplitLayout::SinglePageUncut => vec![(
                SubPage::Single,
                vec![
                    PointF::new(0.0, 0.0),
                    PointF::new(w, 0.0),
                    PointF::new(w, h),
                    PointF::new(0.0, h),
                ],
            )],
            SplitLayout::SinglePageCut { left, right } => {
                let (lt, lb) = at(left);
                let (rt, rb) = at(right);
                vec![(SubPage::Single, vec![lt, rt, rb, lb])]
            }
            SplitLayout::TwoPages { split } => {
                let (t, b) = at(split);
                let left = vec![PointF::new(0.0, 0.0), t, b, PointF::new(0.0, h)];
                let right = vec![t, PointF::new(w, 0.0), PointF::new(w, h), b];
                match direction {
                    LayoutDirection::Lr => vec![(SubPage::Left, left), (SubPage::Right, right)],
                    LayoutDirection::Rl => vec![(SubPage::Right, right), (SubPage::Left, left)],
                }
            }
        }
    }
}

/// `ProjectPages::adviseNumberOfLogicalPages`: two pages when the oriented image is wider than
/// tall (in physical units; W has a symmetric resolution).
pub fn advise_num_pages(w: f64, h: f64) -> usize {
    if w > h { 2 } else { 1 }
}

/// Detects the page layout of `gray300`, the oriented image at about 300 DPI
/// (`PageLayoutEstimator::cutAtWhitespace`). `threshold` is the global binarization threshold.
pub fn detect_split(gray300: &GrayImage, threshold: u8, layout_type: LayoutType) -> SplitLayout {
    detect_split_by(gray300, threshold, layout_type, SplitDetection::Whitespace).layout
}

/// What [`detect_split_by`] finds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Detected {
    pub layout: SplitLayout,
    /// On a single page that is not cut: the lines its text is between. What is beyond them, at
    /// the edges of the image, is no piece of another page, but no text either: the shadows of a
    /// spiral, the ragged edge of the paper, specks.
    pub look_between: Option<[CutLine; 2]>,
}

impl From<SplitLayout> for Detected {
    fn from(layout: SplitLayout) -> Self {
        Self {
            layout,
            look_between: None,
        }
    }
}

/// [`detect_split`] by the method `detection`: with [`SplitDetection::Lines`], at the vertical
/// lines of the image first, as ScanTailor does (`tryCutAtFoldingLine`).
pub fn detect_split_by(
    gray300: &GrayImage,
    threshold: u8,
    layout_type: LayoutType,
    detection: SplitDetection,
) -> Detected {
    let (w, h) = gray300.size();
    if layout_type == LayoutType::SinglePageUncut || w < 8 || h < 8 {
        return SplitLayout::SinglePageUncut.into();
    }
    if detection == SplitDetection::Lines
        && let Some(cut) = super::vertlines::cut_at_folding_line(gray300, layout_type)
    {
        return cut.into();
    }
    if matches!(layout_type, LayoutType::Auto | LayoutType::PagePlusOffcut)
        && let Some(cut) = paper_between_dark_bands(gray300, threshold)
    {
        return cut.into();
    }
    let num_pages = match layout_type {
        LayoutType::Auto => advise_num_pages(w as f64, h as f64),
        LayoutType::SinglePageUncut | LayoutType::PagePlusOffcut => 1,
        LayoutType::TwoPages => 2,
    };

    let reduced = reduce_threshold(&BinaryImage::from_gray(gray300, threshold), 2);
    let mut img = remove_garbage(&reduced);
    super::holes::remove_hole_rows(&mut img, 150);
    let (bw, bh) = img.size();
    let left_offcut = check_for_offcut(&img, true);
    let right_offcut = check_for_offcut(&img, false);

    // Deskew with a horizontal shear, so that vertical whitespace becomes straight.
    let finder = SkewFinder {
        coarse_reduction: 0,
        fine_reduction: 0,
        accuracy: 0.5,
        ..Default::default()
    };
    let skew = finder.find_skew(&img);
    let (mut tg, mut margin) = (0.0, 0i64);
    if skew.angle != 0.0 && skew.confidence >= Skew::GOOD_CONFIDENCE {
        let t = skew.angle.to_radians().tan();
        let m = (0.5 * bh as f64 * t).abs().ceil() as i64;
        let new_w = bw as i64 - 2 * m;
        if new_w > 0 {
            img = hshear_cropped(&img, t, 0.5 * bh as f64, m, new_w as u32);
            tg = t;
            margin = m;
        }
    }

    let sheared_w = img.width() as f64;
    let to_line = |x: f64| -> CutLine {
        if x <= 0.0 {
            CutLine::vertical(0.0)
        } else if x >= sheared_w {
            CutLine::vertical(1.0)
        } else {
            let x0 = x + margin as f64;
            let half = 0.5 * bh as f64 * tg;
            CutLine {
                top: (x0 + half) / bw as f64,
                bottom: (x0 - half) / bw as f64,
            }
            .clamped()
        }
    };
    let boxes = content_boxes(&img);
    let cut =
        cut_at_whitespace_deskewed150(layout_type, num_pages, &boxes, left_offcut, right_offcut);
    let layout = match cut {
        Cut::Uncut => SplitLayout::SinglePageUncut,
        // An offcut found where there is none to cut (a blank page with ink along an edge).
        Cut::Single(l, r) if layout_type == LayoutType::Auto && l <= 0.0 && r >= sheared_w => {
            SplitLayout::SinglePageUncut
        }
        Cut::Single(l, r) => {
            let lines = [to_line(l), to_line(r)];
            let offcut = if layout_type == LayoutType::Auto {
                offcut_at(&boxes, l, r, (&reduced, gray300), lines)
            } else {
                Offcut::Piece
            };
            match (offcut, with_tabs(&reduced, lines[0], lines[1])) {
                (Offcut::Piece, layout) => layout,
                (Offcut::Dirt, SplitLayout::SinglePageCut { left, right }) => {
                    return Detected {
                        layout: SplitLayout::SinglePageUncut,
                        look_between: Some([left, right]),
                    };
                }
                _ => SplitLayout::SinglePageUncut,
            }
        }
        // The fold, where the scan shows one, is the real edge of the pages.
        Cut::Two(x) => {
            let split = to_line(x);
            let middle = 0.5 * (split.top + split.bottom) * w as f64;
            SplitLayout::TwoPages {
                split: super::spine::find_fold(gray300, middle).unwrap_or(split),
            }
        }
    };
    layout.into()
}

/// The page between the cuts `left` and `right`, without the one that leaves an index tab of the
/// page out: a black block with a number at the edge of the paper, away from the text.
fn with_tabs(reduced: &BinaryImage, mut left: CutLine, mut right: CutLine) -> SplitLayout {
    let (w, h) = reduced.size();
    for tab in printed_tabs(reduced) {
        let x = (tab.x as f64 + 0.5 * tab.w as f64) / w as f64;
        let y = (tab.y as f64 + 0.5 * tab.h as f64) / h as f64;
        let at = |line: CutLine| line.top + (line.bottom - line.top) * y;
        if x < at(left) {
            left = CutLine::vertical(0.0);
        } else if x > at(right) {
            right = CutLine::vertical(1.0);
        }
    }
    if (left, right) == (CutLine::vertical(0.0), CutLine::vertical(1.0)) {
        return SplitLayout::SinglePageUncut;
    }
    SplitLayout::SinglePageCut { left, right }
}

/// A column is part of a dark band when at least this fraction of its pixels is dark.
const DARK_COLUMN: f64 = 0.9;
/// A dark band ends after this many columns that are not dark, as a fraction of the height.
const DARK_GAP: f64 = 0.004;
/// Narrower dark bands, as a fraction of the width, are ignored.
const MIN_DARK_BAND: f64 = 0.03;
/// Less of the paper than this fraction is lighter than the threshold: a dark page, whose own black
/// may reach its edge. The edge of its paper must be seen then: a step of `MIN_STEP` levels in at
/// least `MIN_EDGE_ROWS` of the rows.
const MIN_LIGHT_PAPER: f64 = 0.5;
const MIN_STEP: i32 = 40;
const MIN_EDGE_ROWS: f64 = 0.5;

/// One page, between the dark bands (scanner background) along the left and right edges of
/// `gray300`, when there are such bands and the paper between them is taller than wide.
fn paper_between_dark_bands(gray300: &GrayImage, threshold: u8) -> Option<SplitLayout> {
    let (w, h) = gray300.size();
    let (wf, hf) = (w as f64, h as f64);
    // The dark columns of the whole height, of its top quarter and of its bottom quarter.
    let profiles = |level: u8| {
        [(0, h), (0, h / 4), (h - h / 4, h)]
            .map(|(y0, y1)| dark_column_fractions(gray300, level, y0, y1))
    };
    let gap = ((DARK_GAP * hf).round() as usize).max(2);
    let min_band = (MIN_DARK_BAND * wf) as i32;
    // The edge of the paper may slant: where it is at the top and at the bottom of the image,
    // from where it is in the top and bottom quarters.
    let line = |profiles: &[Vec<f64>; 3], full: usize, from_right: bool| -> CutLine {
        let at = |p: &[f64]| dark_edge(p, gap, from_right).map_or(full as f64, |x| x as f64);
        let (top_q, bottom_q) = (at(&profiles[1]), at(&profiles[2]));
        // At 1/8 and 7/8 of the height; extended to the top and the bottom.
        let slope = (bottom_q - top_q) / 0.75;
        let (mut top, mut bottom) = (top_q - slope / 8.0, bottom_q + slope / 8.0);
        // A paper edge slants little: otherwise one of the quarters was not dark there.
        if (top - bottom).abs() > 0.05 * hf {
            (top, bottom) = (full as f64, full as f64);
        }
        CutLine {
            top: top / wf,
            bottom: bottom / wf,
        }
        .clamped()
    };
    let edge_of_band = |profiles: &[Vec<f64>; 3], from_right: bool| {
        let x = dark_edge(&profiles[0], gap, from_right)?;
        let (x0, x1) = if from_right { (x, w as usize) } else { (0, x) };
        let band = Rect::from_ltrb(x0 as i32, 0, x1 as i32, h as i32);
        (band.w >= min_band && is_background(gray300, threshold, band))
            .then(|| (x as f64, line(profiles, x, from_right)))
    };
    // What is printed dark along an edge (a gray column, a frame) belongs to the page: the
    // background is only what is black beside it, if anything is.
    let dark = profiles(threshold);
    let black = LazyCell::new(|| profiles(threshold.div_ceil(2)));
    let edge =
        |from_right| edge_of_band(&dark, from_right).or_else(|| edge_of_band(&black, from_right));
    let (left, right) = (edge(false), edge(true));
    log::debug!("dark bands: paper from {left:?} to {right:?} of {w} x {h}");
    if left.is_none() && right.is_none() {
        return None;
    }
    let paper_left = left.map_or(0.0, |(x, _)| x);
    let paper_right = right.map_or(wf, |(x, _)| x);
    if paper_right - paper_left > hf || paper_right - paper_left < 0.2 * wf {
        return None;
    }
    // Where the paper is dark too, a cut needs its edge.
    let light = light_fraction(gray300, threshold, paper_left as u32, paper_right as u32);
    let edge_seen = |line: CutLine, side: i32| {
        if light >= MIN_LIGHT_PAPER {
            return true;
        }
        let seen = edge_rows(gray300, line, side);
        log::debug!("dark page ({light:.2} of it light), its edge seen in {seen:.2} of the rows");
        seen >= MIN_EDGE_ROWS
    };
    let left = left.map(|(_, l)| l).filter(|&l| edge_seen(l, 1));
    let right = right.map(|(_, l)| l).filter(|&l| edge_seen(l, -1));
    if left.is_none() && right.is_none() {
        return None;
    }
    Some(SplitLayout::SinglePageCut {
        left: left.unwrap_or(CutLine::vertical(0.0)),
        right: right.unwrap_or(CutLine::vertical(1.0)),
    })
}

/// The fraction of the rows of `gray300` (every fourth one) that get lighter by [`MIN_STEP`] or more
/// across `line`, towards the right (`side` 1) or the left (-1).
fn edge_rows(gray300: &GrayImage, line: CutLine, side: i32) -> f64 {
    let (w, h) = gray300.size();
    let mean = |y: u32, x0: i32, x1: i32| {
        let row = &gray300.row(y)[x0.clamp(0, w as i32) as usize..x1.clamp(0, w as i32) as usize];
        let sum: i32 = row.iter().map(|&v| i32::from(v)).sum();
        sum / (row.len() as i32).max(1)
    };
    let (mut seen, mut rows) = (0, 0);
    for y in (0..h).step_by(4) {
        let f = (y as f64 + 0.5) / h as f64;
        let x = ((line.top + (line.bottom - line.top) * f) * w as f64) as i32;
        // 1.4 mm on each side, leaving out 0.7 mm at the line.
        let step = side * (mean(y, x + 8, x + 24) - mean(y, x - 24, x - 8));
        rows += 1;
        seen += i32::from(step >= MIN_STEP);
    }
    f64::from(seen) / f64::from(rows.max(1))
}

/// The fraction of the pixels of columns `x0..x1` of `gray` (every other one, of every other row)
/// that are not darker than `level`.
fn light_fraction(gray: &GrayImage, level: u8, x0: u32, x1: u32) -> f64 {
    let (mut light, mut all) = (0u64, 0u64);
    for y in (0..gray.height()).step_by(2) {
        let row = gray.row(y);
        for x in (x0..x1.min(gray.width())).step_by(2) {
            all += 1;
            light += u64::from(row[x as usize] >= level);
        }
    }
    light as f64 / all.max(1) as f64
}

/// For each column of `gray` (every other one, rows `y0..y1`, every other one), the fraction
/// of its pixels darker than `threshold`; indexed by x / 2.
fn dark_column_fractions(gray: &GrayImage, threshold: u8, y0: u32, y1: u32) -> Vec<f64> {
    let w = gray.width();
    let mut dark = vec![0u32; w.div_ceil(2) as usize];
    let mut rows = 0;
    for y in (y0..y1).step_by(2) {
        rows += 1;
        for (i, x) in (0..w).step_by(2).enumerate() {
            if gray.get(x, y) < threshold {
                dark[i] += 1;
            }
        }
    }
    dark.iter()
        .map(|&d| {
            if rows == 0 {
                0.0
            } else {
                d as f64 / rows as f64
            }
        })
        .collect()
}

/// Where the paper begins after the dark band along the left edge (or ends before the one
/// along the right edge, `from_right`), in pixels of the full image; `None` without a band
/// (`PageFinder::detectEdge`).
fn dark_edge(fractions: &[f64], gap: usize, from_right: bool) -> Option<usize> {
    let n = fractions.len();
    let gap = gap.div_ceil(2);
    let mut edge = None;
    let mut light = 0;
    for i in 0..n {
        let col = if from_right { n - 1 - i } else { i };
        if fractions[col] >= DARK_COLUMN {
            light = 0;
            edge = Some(col);
        } else {
            light += 1;
            if light > gap {
                break;
            }
        }
    }
    // Columns are every other one of the image.
    edge.map(|c| if from_right { 2 * c } else { 2 * c + 2 })
}

/// Cutter lines found in the deskewed 150 DPI image (x coordinates).
#[derive(Debug, PartialEq)]
enum Cut {
    Uncut,
    Single(f64, f64),
    Two(f64),
}

/// The part of `cutAtWhitespaceDeskewed150` before the search: the boxes of the components of
/// `input` that may be content, which leaves out specks and vertical lines.
fn content_boxes(input: &BinaryImage) -> BinaryImage {
    let mut boxes = BinaryImage::new(input.width(), input.height());
    let (_, comps) = find_components(input, Connectivity::Conn8);
    for cc in comps {
        if cc.rect.w < 5 || cc.rect.h < 5 {
            continue;
        }
        if cc.rect.h as f64 / cc.rect.w as f64 > 6.0 {
            continue;
        }
        boxes.fill_rect(cc.rect, BWColor::Black);
    }
    boxes
}

/// `cutAtWhitespaceDeskewed150`, from the boxes of the content ([`content_boxes`]).
fn cut_at_whitespace_deskewed150(
    layout_type: LayoutType,
    num_pages: usize,
    boxes: &BinaryImage,
    left_offcut: bool,
    right_offcut: bool,
) -> Cut {
    let width = boxes.width() as i32;
    let finder = ContentSpanFinder {
        min_content_width: 2,
        min_whitespace_width: 8,
    };
    let spans = finder.find(&boxes.column_counts());
    if num_pages == 1 {
        single_page(layout_type, &spans, width, left_offcut, right_offcut)
    } else {
        Cut::Two(two_pages(remove_insignificant_edge_spans(&spans), width))
    }
}

/// `processContentSpansSinglePage`.
fn single_page(
    layout_type: LayoutType,
    spans: &[Span],
    width: i32,
    left_offcut: bool,
    right_offcut: bool,
) -> Cut {
    let w = width as f64;
    if left_offcut && !right_offcut && layout_type == LayoutType::Auto {
        let x = match spans {
            [] => Some(0.0),
            [first, ..] if first.begin > 0 => Some(0.5 * first.begin as f64),
            // Probably the content span; maybe we should cut from the other side.
            [first, ..] if first.width() > width / 2 => None,
            [first, second, ..] => Some(Span::between(first, second).center()),
            [first] => Some((first.end + 20).min(width) as f64),
        };
        if let Some(x) = x {
            return Cut::Single(x, w);
        }
    }
    if right_offcut && !left_offcut && layout_type == LayoutType::Auto {
        let x = match spans {
            [] => Some(w),
            [.., last] if last.end < width => Some(Span::new(last.end, width).center()),
            [.., last] if last.width() > width / 2 => None,
            [.., prev, last] => Some(Span::between(prev, last).center()),
            [last] => Some((last.begin - 20).max(0) as f64),
        };
        if let Some(x) = x {
            return Cut::Single(0.0, x);
        }
    }
    if layout_type == LayoutType::PagePlusOffcut {
        Cut::Single(0.0, w)
    } else {
        Cut::Uncut
    }
}

/// What is no wider than this fraction of the width is a margin.
const MARGIN: f64 = 0.05;
/// The lines of a piece of the next page are cut by the edge of the image: at least this
/// fraction of the rows with ink in the piece have ink along the edge. In the cuts of the
/// original looked at, the pieces of pages had 0.57 or more of them, the columns 0.49 or less.
const MIN_ROWS_AT_EDGE: f64 = 0.5;
/// The width of the strip along the edge looked at for it, pixels at 150 DPI (1 mm).
const EDGE_STRIP: i32 = 6;
/// A taller run of ink along the edge, for gaps of up to `MAX_GAP` rows, is no line of text, but
/// a picture that bleeds off the page or a tab: its rows do not count (pixels at 150 DPI, 15 mm;
/// the tallest at the edge of the pieces of pages was of 9 mm).
const MAX_LINE: usize = 90;
const MAX_GAP: usize = 3;
/// With ink in fewer rows than this fraction there is no piece of a page, but a speck or a
/// shadow at the edge, which says nothing about where the page begins (the pieces of pages had
/// ink in 0.046 or more of the rows, the specks in 0.008 or less).
const MIN_ROWS_OF_PIECE: f64 = 0.03;
/// The paper between two pages is white, or as dark as the shadow of the spine, which is narrow:
/// a cut that goes through longer dark runs than this (pixels at 150 DPI, 5 mm) in more than this
/// fraction of the rows goes through a picture, a dark panel or large letters.
const MAX_SHADOW: usize = 30;
const MAX_ROWS_IN_DARK: f64 = 0.15;

/// What a cut at whitespace leaves out of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Offcut {
    /// A piece of the next page.
    Piece,
    /// What is at the edge of the page itself, in its margin.
    Dirt,
    /// A part of the page.
    Page,
}

/// What a cut at whitespace leaves out of `boxes` ([`content_boxes`] of the cleaned and sheared
/// image at 150 DPI), outside the columns `left..right`. `lines` are the cutters in `reduced`,
/// the image before the cleaning, which takes large dark areas out, and in `gray300`.
fn offcut_at(
    boxes: &BinaryImage,
    left: f64,
    right: f64,
    (reduced, gray300): (&BinaryImage, &GrayImage),
    lines: [CutLine; 2],
) -> Offcut {
    let (w, h) = (boxes.width() as i32, boxes.height() as i32);
    let rows_with_ink = |x: &Range<i32>| -> Vec<bool> {
        (0..h)
            .map(|y| boxes.count_black_in(Rect::new(x.start, y, x.end - x.start, 1)) != 0)
            .collect()
    };
    let (left, right) = (left as i32, right as i32);
    let sides = [
        (0..left, 0..EDGE_STRIP, lines[0]),
        (right..w, w - EDGE_STRIP..w, lines[1]),
    ];
    let cut_off = sides.into_iter().filter(|(part, ..)| !part.is_empty());
    let of_side = |(part, edge, line): (Range<i32>, Range<i32>, CutLine)| {
        let width = part.len() as f64 / w as f64;
        let (mut inside, mut at_edge) = (rows_with_ink(&part), rows_with_ink(&edge));
        for run in runs(&at_edge, MAX_GAP) {
            if run.len() >= MAX_LINE {
                inside[run.clone()].fill(false);
                at_edge[run].fill(false);
            }
        }
        let fraction = |rows: Vec<bool>| rows.iter().filter(|&&r| r).count() as f64 / h as f64;
        let (inside, at_edge) = (fraction(inside), fraction(at_edge));
        let dark = rows_in_dark(reduced, line);
        log::debug!(
            "offcut of {width:.3} of the width: ink in {inside:.3} of the rows, {at_edge:.3} at \
             the edge; {dark:.2} of the cut in the dark"
        );
        let piece = inside >= MIN_ROWS_OF_PIECE && at_edge >= MIN_ROWS_AT_EDGE * inside;
        // A frame printed around the page tells that it is a loose sheet: what is in the margin
        // beside it, the shadows of a spiral most likely, is no other page.
        let framed = || {
            let page = Rect::of_size(reduced.width(), reduced.height());
            let outline = page.to_f().corners();
            super::frame::find_frame(reduced, gray300, &outline, 150).is_some()
        };
        if dark > MAX_ROWS_IN_DARK {
            Offcut::Page
        } else if piece && !(width <= MARGIN && framed()) {
            Offcut::Piece
        } else if width <= MARGIN {
            Offcut::Dirt
        } else {
            Offcut::Page
        }
    };
    // One side in practice; none when the cut is less than a pixel from the edge.
    cut_off.map(of_side).next().unwrap_or(Offcut::Page)
}

/// The runs of the rows set in `rows`, for gaps of up to `gap` rows.
fn runs(rows: &[bool], gap: usize) -> Vec<Range<usize>> {
    let mut runs: Vec<Range<usize>> = Vec::new();
    for y in (0..rows.len()).filter(|&y| rows[y]) {
        match runs.last_mut() {
            Some(run) if y - run.end <= gap => run.end = y + 1,
            _ => runs.push(y..y + 1),
        }
    }
    runs
}

/// The fraction of the rows of `img` where `line` goes through a black run longer than
/// [`MAX_SHADOW`].
fn rows_in_dark(img: &BinaryImage, line: CutLine) -> f64 {
    let (w, h) = img.size();
    let dark = (0..h)
        .filter(|&y| {
            let f = (y as f64 + 0.5) / h as f64;
            let x = (line.top + (line.bottom - line.top) * f) * w as f64;
            let x = (x as u32).min(w - 1);
            if !img.get(x, y) {
                return false;
            }
            let before = (0..x).rev().take_while(|&i| img.get(i, y)).count();
            let after = (x + 1..w).take_while(|&i| img.get(i, y)).count();
            before + after >= MAX_SHADOW
        })
        .count();
    dark as f64 / h.max(1) as f64
}

/// `removeInsignificantEdgeSpans`: drops thin content spans at the edges, up to 1/15 of all content.
fn remove_insignificant_edge_spans(spans: &[Span]) -> &[Span] {
    let total: i32 = spans.iter().map(Span::width).sum();
    let mut may_be_removed = total / 15;
    let (mut lo, mut hi) = (0usize, spans.len());
    while hi - lo >= 2 {
        let (first, last) = (spans[lo].width(), spans[hi - 1].width());
        if first < last {
            if first > may_be_removed {
                break;
            }
            may_be_removed -= first;
            lo += 1;
        } else {
            if last > may_be_removed {
                break;
            }
            may_be_removed -= last;
            hi -= 1;
        }
    }
    &spans[lo..hi]
}

/// `processContentSpansTwoPages`: the x of the split line.
fn two_pages(spans: &[Span], width: i32) -> f64 {
    match spans {
        [] => return 0.5 * width as f64,
        [only] => return two_pages_with_single_span(*only, width),
        _ => {}
    }
    let content_begin = spans[0].begin;
    let content_end = spans[spans.len() - 1].end;
    // Amount of content before and after each gap.
    let gaps: Vec<(i32, i32)> = (0..spans.len() - 1)
        .map(|i| {
            (
                spans[i].end - content_begin,
                content_end - spans[i + 1].begin,
            )
        })
        .collect();
    let ratio = |g: (i32, i32)| {
        let (lo, hi) = (g.0.min(g.1) as f64, g.0.max(g.1) as f64);
        if hi > 0.0 { lo / hi } else { 0.0 }
    };
    let (mut best_gap, mut best_ratio) = (0usize, 0.0f64);
    for (i, &g) in gaps.iter().enumerate() {
        let r = ratio(g);
        if r > best_ratio {
            best_ratio = r;
            best_gap = i;
        }
    }
    if best_ratio < 0.25 {
        // Probably one of the pages is just empty.
        return two_pages_with_single_span(Span::new(content_begin, content_end), width);
    }
    let acceptable = best_ratio * 0.90;
    let gap_width = |i: usize| Span::between(&spans[i], &spans[i + 1]).width();
    let (mut widest, mut max_width) = (best_gap, gap_width(best_gap));
    for i in (0..best_gap).rev() {
        if ratio(gaps[i]) < acceptable {
            break;
        }
        if gap_width(i) > max_width {
            max_width = gap_width(i);
            widest = i;
        }
    }
    for (i, &g) in gaps.iter().enumerate().skip(best_gap + 1) {
        if ratio(g) < acceptable {
            break;
        }
        if gap_width(i) > max_width {
            max_width = gap_width(i);
            widest = i;
        }
    }
    Span::between(&spans[widest], &spans[widest + 1]).center()
}

/// `processTwoPagesWithSingleSpan`.
fn two_pages_with_single_span(span: Span, width: i32) -> f64 {
    let page_center = 0.5 * width as f64;
    let distance_to_page_center = (page_center - span.center()).abs() - 0.5 * span.width() as f64;
    if distance_to_page_center > 15.0 {
        page_center
    } else if Span::new(0, span.begin).width() > Span::new(span.end, width).width() {
        (span.begin - 15).max(0) as f64
    } else {
        (span.end + 15).min(width) as f64
    }
}

/// `removeGarbageAnd2xDownscale`, after its reduction to 150 DPI: `reduced` without specks and
/// shadows.
fn remove_garbage(reduced: &BinaryImage) -> BinaryImage {
    if reduced.is_empty() {
        return reduced.clone();
    }
    let mut seed = open_brick(reduced, (4, 1), BWColor::White);
    seed.or_assign(&open_brick(reduced, (1, 4), BWColor::White));
    let reduced = seed_fill(&seed, reduced, Connectivity::Conn8);

    let mut shadow_seed = open_brick(&reduced, (200, 14), BWColor::Black);
    shadow_seed.or_assign(&open_brick(&reduced, (14, 300), BWColor::Black));
    let dilated = dilate_brick(&reduced, (3, 3), BWColor::White);
    let shadows = seed_fill(&shadow_seed, &dilated, Connectivity::Conn8);
    let mut out = reduced;
    out.subtract_assign(&shadows);
    out
}

/// `checkForLeftOffcut` / `checkForRightOffcut`: anything black in a thin strip near the edge.
fn check_for_offcut(image: &BinaryImage, left: bool) -> bool {
    const MARGIN: i32 = 2; // Some scanners leave garbage near page borders.
    const WIDTH: i32 = 3;
    let (w, h) = (image.width() as i32, image.height() as i32);
    let x = if left { MARGIN } else { w - MARGIN - WIDTH };
    let rect = Rect::new(x, MARGIN, WIDTH, h - 2 * MARGIN);
    if rect.is_empty() || x < 0 {
        return false;
    }
    image.count_black_in(rect) != 0
}

/// Horizontal shear (`hShearInPlace`): row `y` moves right by `(y + 0.5 - y_origin) * shear`,
/// then `margin` columns are cut from the left and the result is `new_w` wide.
fn hshear_cropped(
    src: &BinaryImage,
    shear: f64,
    y_origin: f64,
    margin: i64,
    new_w: u32,
) -> BinaryImage {
    let (w, h) = src.size();
    let mut dst = BinaryImage::new(new_w, h);
    for y in 0..h {
        let shift = ((y as f64 + 0.5 - y_origin) * shear).round() as i64 - margin;
        for xd in 0..new_w {
            let xs = xd as i64 - shift;
            if xs >= 0 && xs < w as i64 && src.get(xs as u32, y) {
                dst.set(xd, y, true);
            }
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 30 lines of text from `x0` to `x1`; what lies outside the image is left out.
    fn put_text(g: &mut GrayImage, x0: i32, x1: i32) {
        let w = g.width() as i32;
        for line in 0..30 {
            let y0 = 150 + line * 40;
            for y in y0..y0 + 18 {
                let mut x = x0;
                while x + 14 < x1 {
                    for xx in x.max(0)..(x + 14).min(w) {
                        g.set(xx as u32, y, 20);
                    }
                    x += 22;
                }
            }
        }
    }

    fn fill(g: &mut GrayImage, x: Range<u32>, y: Range<u32>, v: u8) {
        for yy in y {
            for xx in x.clone() {
                g.set(xx, yy, v);
            }
        }
    }

    /// A spread at 300 DPI: two text blocks with a white gutter at `gutter_x`.
    fn spread(w: u32, h: u32, gutter_x: u32) -> GrayImage {
        let mut g = GrayImage::filled(w, h, 235);
        put_text(&mut g, 120, gutter_x as i32 - 100);
        put_text(&mut g, gutter_x as i32 + 100, w as i32 - 120);
        g
    }

    #[test]
    fn finds_the_gutter_of_a_spread() {
        let g = spread(2400, 1500, 1300);
        let layout = detect_split(&g, 128, LayoutType::Auto);
        let SplitLayout::TwoPages { split } = layout else {
            panic!("expected two pages, got {layout:?}")
        };
        let x = 0.5 * (split.top + split.bottom) * 2400.0;
        assert!((x - 1300.0).abs() < 40.0, "split at {x}");
    }

    #[test]
    fn a_spread_is_cut_at_its_fold() {
        // A faint crease left of the middle of the gutter, as in a stapled booklet.
        let mut g = spread(2400, 1500, 1300);
        for y in 0..1500 {
            for x in 1245..1251 {
                g.set(x, y, 200);
            }
        }
        let layout = detect_split(&g, 128, LayoutType::Auto);
        let SplitLayout::TwoPages { split } = layout else {
            panic!("expected two pages, got {layout:?}")
        };
        for x in [split.top * 2400.0, split.bottom * 2400.0] {
            assert!((x - 1248.0).abs() < 6.0, "split at {x}");
        }
    }

    #[test]
    fn portrait_page_stays_single() {
        let g = spread(1400, 2000, 700);
        assert_eq!(
            detect_split(&g, 128, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
    }

    /// A page of three columns, where something touches an edge of the image.
    fn three_columns() -> GrayImage {
        let mut g = GrayImage::filled(1800, 2500, 235);
        for x0 in [120, 660, 1200] {
            put_text(&mut g, x0, x0 + 480);
        }
        g
    }

    #[test]
    fn an_outer_column_is_not_an_offcut() {
        // At the foot of the last column, or of the first one, a rule runs off the page, or a
        // picture does, or one that takes most of the column.
        for x in [1200..1800, 0..600] {
            let mut rule = three_columns();
            fill(&mut rule, x.clone(), 1500..1512, 20);
            let picture = |rows: Range<u32>| {
                let mut g = three_columns();
                for y in rows {
                    for x in x.clone().filter(|x| (x / 9 + y / 7).is_multiple_of(2)) {
                        g.set(x, y, 40);
                    }
                }
                g
            };
            let (picture, tall) = (picture(1500..1900), picture(700..2300));
            for (g, what) in [(rule, "rule"), (picture, "picture"), (tall, "tall picture")] {
                assert_eq!(
                    detect_split(&g, 128, LayoutType::Auto),
                    SplitLayout::SinglePageUncut,
                    "{what} at {x:?}"
                );
            }
        }
    }

    #[test]
    fn a_dark_panel_is_not_the_space_between_pages() {
        // A dark panel along the left of the page, taken for a shadow, and under it, on the edge,
        // marks that could be the ends of lines of another page.
        let mut g = GrayImage::filled(1800, 2500, 235);
        put_text(&mut g, 900, 1680);
        fill(&mut g, 60..800, 100..2300, 25);
        for y in [2320, 2352, 2384, 2416, 2448] {
            fill(&mut g, 0..14, y..y + 18, 20);
        }
        assert_eq!(
            detect_split(&g, 128, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
    }

    /// The dirt at the edge of a sheet is not cut off, but the text is looked for without it.
    #[test]
    fn the_text_is_between_the_dirt_at_the_edges() {
        let mut g = GrayImage::filled(1800, 2500, 235);
        put_text(&mut g, 120, 1680);
        let detect =
            |g: &GrayImage| detect_split_by(g, 128, LayoutType::Auto, SplitDetection::Whitespace);
        assert_eq!(detect(&g), SplitLayout::SinglePageUncut.into());
        fill(&mut g, 0..14, 1200..1216, 20);
        let found = detect(&g);
        assert_eq!(found.layout, SplitLayout::SinglePageUncut);
        let [left, right] = found.look_between.expect("lines around the text");
        // In fractions of the width: the dirt ends at 14 of 1800 pixels, the text begins at 120.
        assert!(
            left.top > 14.0 / 1800.0 && left.top < 120.0 / 1800.0,
            "{left:?}"
        );
        assert!(right.top > 1680.0 / 1800.0, "{right:?}");
    }

    #[test]
    fn ink_on_the_edge_of_a_loose_sheet_is_no_offcut() {
        // Far from the text or close to it, a speck does not tell where the page begins.
        for x0 in [400, 120] {
            let mut g = GrayImage::filled(1800, 2500, 235);
            put_text(&mut g, x0, 1680);
            fill(&mut g, 0..14, 1200..1216, 20);
            assert_eq!(
                detect_split(&g, 128, LayoutType::Auto),
                SplitLayout::SinglePageUncut,
                "text from {x0}"
            );
        }
        // Nor does the ragged edge of the paper, in short bits.
        let mut g = GrayImage::filled(1800, 2500, 235);
        put_text(&mut g, 120, 1680);
        for y in (100..2400).step_by(90) {
            fill(&mut g, 2..8, y..y + 6, 20);
        }
        assert_eq!(
            detect_split(&g, 128, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
    }

    #[test]
    fn a_piece_of_the_next_page_is_cut_off() {
        // The lines of the page on the left end within the image; those of the page on the
        // right begin within it.
        let page = |x0: i32| {
            let mut g = GrayImage::filled(1800, 2500, 235);
            put_text(&mut g, x0, x0 + 1200);
            g
        };
        let mut left = page(500);
        put_text(&mut left, -994, 180);
        let mut right = page(100);
        put_text(&mut right, 1614, 2800);
        for (g, cut) in [(left, 340.0), (right, 1450.0)] {
            let layout = detect_split(&g, 128, LayoutType::Auto);
            let SplitLayout::SinglePageCut { left, right } = layout else {
                panic!("expected an offcut at {cut}, got {layout:?}")
            };
            let (l, r) = (left.top * 1800.0, right.top * 1800.0);
            let at = if cut < 900.0 { l } else { r };
            assert!((at - cut).abs() < 30.0, "{l}..{r}, expected {cut}");
            assert!(l == 0.0 || r == 1800.0, "{l}..{r}");
        }
        // With the shadow of the spine between them, at the cut.
        let mut g = page(500);
        put_text(&mut g, -994, 180);
        fill(&mut g, 325..350, 0..2500, 60);
        let layout = detect_split(&g, 128, LayoutType::Auto);
        assert!(
            matches!(layout, SplitLayout::SinglePageCut { left, .. } if left.top > 0.1),
            "{layout:?}"
        );
    }

    #[test]
    fn a_page_on_a_dark_background_is_cut_at_the_paper() {
        // A portrait page, 1400 px wide, on a scanner background that makes the image wider
        // than tall: dark on the left (slanting a little) and on the right.
        let page = spread(1400, 2000, 700);
        let (w, h) = (2600, 2000);
        let mut g = GrayImage::filled(w, h, 15);
        for y in 0..h {
            let left = 600 + y / 100;
            for x in 0..1400 {
                g.set(left + x, y, page.get(x, y));
            }
        }
        let layout = detect_split(&g, 128, LayoutType::Auto);
        let SplitLayout::SinglePageCut { left, right } = layout else {
            panic!("expected one page cut at the paper, got {layout:?}")
        };
        let at = |l: CutLine, f: f64| (l.top + (l.bottom - l.top) * f) * w as f64;
        assert!((at(left, 0.0) - 600.0).abs() < 8.0, "{left:?}");
        assert!((at(left, 1.0) - 620.0).abs() < 8.0, "{left:?}");
        assert!((at(right, 0.5) - 2010.0).abs() < 8.0, "{right:?}");
        // The printed dark sides of a dark cover are not a background: the paper between them
        // is dark too.
        let mut cover = GrayImage::filled(1400, 2000, 20);
        for y in 0..2000 {
            for x in 0..1400 {
                if (450..950).contains(&x) && (300..900).contains(&y) {
                    cover.set(x, y, 200);
                } else if (x + y) % 3 == 0 {
                    cover.set(x, y, 80);
                }
            }
        }
        assert_eq!(
            detect_split(&cover, 100, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
        // A dark cover on a flat dark background is still cut at its edges.
        let mut g = GrayImage::filled(w, h, 5);
        for y in 0..h {
            let shade = if (y / 100) % 5 < 2 { 220 } else { 60 };
            for x in 600..2000 {
                g.set(x, y, shade);
            }
        }
        let layout = detect_split(&g, 100, LayoutType::Auto);
        let SplitLayout::SinglePageCut { left, right } = layout else {
            panic!("expected a dark cover cut at its edges, got {layout:?}")
        };
        assert!((at(left, 0.5) - 600.0).abs() < 8.0, "{left:?}");
        assert!((at(right, 0.5) - 2000.0).abs() < 8.0, "{right:?}");
        // Without dark bands, a wide image is still two pages.
        assert!(matches!(
            detect_split(&spread(2400, 1500, 1300), 128, LayoutType::Auto),
            SplitLayout::TwoPages { .. }
        ));
    }

    #[test]
    fn what_is_printed_dark_belongs_to_the_page() {
        // A gray column along the left of the page, darker than the threshold, with its own text.
        let mut page = GrayImage::filled(1800, 2500, 235);
        fill(&mut page, 0..420, 0..2500, 110);
        put_text(&mut page, 80, 380);
        put_text(&mut page, 500, 1680);
        assert_eq!(
            detect_split(&page, 160, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
        // The same page with the black background of the scanner on its right: only that is cut.
        let mut g = GrayImage::filled(2300, 2500, 8);
        for y in 0..2500 {
            for x in 0..1800 {
                g.set(x, y, page.get(x, y));
            }
        }
        let layout = detect_split(&g, 160, LayoutType::Auto);
        let SplitLayout::SinglePageCut { left, right } = layout else {
            panic!("expected a cut at the right edge of the paper, got {layout:?}")
        };
        assert_eq!((left.top, left.bottom), (0.0, 0.0));
        assert!((right.top * 2300.0 - 1800.0).abs() < 8.0, "{right:?}");
        // On its left as well: the black beside the gray column.
        let mut g = GrayImage::filled(2300, 2500, 8);
        for y in 0..2500 {
            for x in 0..1800 {
                g.set(x + 300, y, page.get(x, y));
            }
        }
        let layout = detect_split(&g, 160, LayoutType::Auto);
        let SplitLayout::SinglePageCut { left, right } = layout else {
            panic!("expected cuts at both edges of the paper, got {layout:?}")
        };
        assert!((left.bottom * 2300.0 - 300.0).abs() < 8.0, "{left:?}");
        assert!((right.bottom * 2300.0 - 2100.0).abs() < 8.0, "{right:?}");
        // A dark cover whose picture fades to black: there is no edge of a paper.
        let mut cover = GrayImage::filled(1800, 2500, 5);
        for y in (0..2500).filter(|y| y / 100 % 5 < 2) {
            for x in 0..1300u32 {
                cover.set(x, y, (1300 - x).min(150) as u8);
            }
        }
        assert_eq!(
            detect_split(&cover, 60, LayoutType::Auto),
            SplitLayout::SinglePageUncut
        );
    }

    #[test]
    fn page_outlines() {
        let l = SplitLayout::TwoPages {
            split: CutLine::vertical(0.5),
        };
        let pages = l.pages(200.0, 100.0, LayoutDirection::Rl);
        assert_eq!(pages[0].0, SubPage::Right);
        assert_eq!(pages[0].1[0], PointF::new(100.0, 0.0));
        assert_eq!(pages[1].1[2], PointF::new(100.0, 100.0));
    }

    #[test]
    fn manual_cuts_that_leave_no_page_are_rejected() {
        let line = |top, bottom| CutLine { top, bottom };
        let two = |top, bottom| SplitLayout::TwoPages {
            split: line(top, bottom),
        };
        let cut = |left, right| SplitLayout::SinglePageCut { left, right };
        let ok = [
            SplitLayout::SinglePageUncut,
            two(0.5, 0.5),
            two(0.0, 0.3), // a slanted line from a corner still leaves two pages
            two(1.0, 0.7),
            cut(line(0.1, 0.2), line(0.8, 0.9)),
            cut(line(0.4, 0.2), line(0.4, 0.9)), // the cutters meet at the top
            cut(CutLine::vertical(0.0), CutLine::vertical(1.0)),
        ];
        for l in ok {
            assert_eq!(l.check(), Ok(()), "{l:?}");
        }
        let bad = [
            (two(0.0, 0.0), "edge"),
            (two(1.0, 1.0), "edge"),
            (two(-0.1, 0.5), "within 0..1"),
            (two(0.5, 1.2), "within 0..1"),
            (cut(line(0.7, 0.7), line(0.3, 0.3)), "cross or are swapped"),
            (cut(line(0.2, 0.6), line(0.4, 0.4)), "cross or are swapped"),
            (
                cut(CutLine::vertical(0.5), CutLine::vertical(0.5)),
                "same line",
            ),
        ];
        for (l, why) in bad {
            let e = l.check().expect_err(&format!("{l:?} accepted"));
            assert!(e.contains(why), "{l:?}: {e}");
        }
    }

    /// A cut that leaves a black index tab of the page out is not made.
    #[test]
    fn index_tabs_stay_with_the_page() {
        // 150 DPI: a tab with a white bar at the right edge.
        let mut page = BinaryImage::new(1200, 1700);
        page.fill_rect(Rect::new(1130, 500, 70, 80), BWColor::Black);
        let (left, right) = (CutLine::vertical(0.1), CutLine::vertical(0.9));
        let cut = SplitLayout::SinglePageCut { left, right };
        assert_eq!(with_tabs(&page, left, right), cut, "no number: a shadow");
        page.fill_rect(Rect::new(1155, 520, 12, 40), BWColor::White);
        assert_eq!(
            with_tabs(&page, left, right),
            SplitLayout::SinglePageCut {
                left,
                right: CutLine::vertical(1.0)
            }
        );
        assert_eq!(
            with_tabs(&page, CutLine::vertical(0.0), right),
            SplitLayout::SinglePageUncut
        );
        let wide = CutLine::vertical(0.99);
        assert_eq!(
            with_tabs(&page, left, wide),
            SplitLayout::SinglePageCut { left, right: wide }
        );
    }
}

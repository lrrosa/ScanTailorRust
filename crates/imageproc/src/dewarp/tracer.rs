//! `TextLineTracer`: finds the lines of text of a page at 200 DPI, and tells from them whether the
//! page is curved (then the lines go to the [`super::builder`]) or flat (then they make a
//! trapezoid, whose top and bottom line take the bend all lines share).
//!
//! Lengths are in pixels at the 200 DPI the tracing works at.

use super::bounds::detect_vert_content_bounds;
use super::geom::{
    GridLineTraverser, Line, LineProjector, V2, avg_unit_vector, line_bounded_by_rect,
    sides_of_line,
};
use super::grid::{Grid, directional_derivative};
use super::model::{Curve, DistortionModel};
use super::refiner::refine;
use crate::binarize::binarize_wolf;
use crate::binary::{BWColor, BinaryImage, Connectivity};
use crate::geom::Rect;
use crate::gray::GrayImage;
use crate::morphology::{close_brick, open_brick};
use crate::sedm::{Borders, DistType, Sedm};
use crate::seedfill::seed_fill;

/// How far a line end may be from a straight edge and still agree with it.
const LINE_END_TOLERANCE: f64 = 3.0;
/// Two line ends closer than this say nothing about the slope of an edge.
const MIN_HEIGHT_FOR_EDGE_SLOPE: f64 = 30.0;
/// The page is already deskewed, so a steeper edge is not an edge of the text.
const MAX_EDGE_SLOPE_DEGREES: f64 = 4.0;
/// A text line is traced from its middle towards each bound in steps of this length.
const TRACING_STEP: f32 = 10.0;
/// How far beyond a bound a traced line can end.
const LINE_END_BEYOND_BOUND: f64 = 10.0;
// The model is extrapolated beyond the traced lines, and errors grow with the distance. So it
// needs at least:
const MIN_TEXT_LINES: usize = 3;
/// Of the height of the page content, which includes page numbers.
const MIN_SHARE_OF_CONTENT_HEIGHT: f64 = 0.25;
/// Of the height of the rows of text, traced or not.
const MIN_SHARE_OF_TEXT_HEIGHT: f64 = 0.5;
/// A row counts as text if its ink spans this share of the width of the text.
const MIN_TEXT_ROW_WIDTH_SHARE: f64 = 0.4;

// The trapezoid method: straight lines of text, on a page that may be distorted as a whole.
const MIN_LINES_FOR_TRAPEZOID: usize = 8;
/// A shorter block can't tell how lines and edges converge; the model keeps them parallel.
const MIN_SHARE_OF_CONTENT_HEIGHT_TO_CONVERGE: f64 = 0.4;
/// A line whose slope is this far from the general trend was traced wrongly.
const MAX_LINE_SLOPE_OFF_TREND_DEGREES: f64 = 0.25;
/// An edge this close to a right angle with the lines belongs to a page turned as a whole.
const MAX_EDGE_OFF_RIGHT_ANGLE_DEGREES: f64 = 0.25;
/// The automatic method bends a page only if the middle bow of its lines is above this.
const MAX_BOW_OF_FLAT_PAGE: f64 = 2.5;

// A flat page whose lines all bend at one place (towards the spine of a thick book).
const BEND_PLACES: usize = 40;
const MIN_SHARE_OF_WIDTH_TO_TELL_A_BEND: f64 = 0.85;
const MIN_LINES_TO_TELL_A_BEND: usize = 8;
const UNCERTAINTIES_TAKEN_OFF_A_BEND: f64 = 3.0;
const MIN_BEND_WORTH_BENDING: f64 = 1.0;

type Polyline = Vec<V2>;

/// `bound` moved by `distance` at right angles to itself, to the left for a negative `x_sign`.
fn moved_sideways(bound: &Line, x_sign: f64, distance: f64) -> Line {
    let v = bound.vector();
    let normal = V2::new(v.y, -v.x).unit();
    let mut shift = normal * distance;
    if shift.x * x_sign < 0.0 {
        shift = -shift;
    }
    Line::new(bound.p1 + shift, bound.p2 + shift)
}

struct LineEnds {
    left: Vec<V2>,
    right: Vec<V2>,
}

fn line_ends_of(polylines: &[Polyline]) -> LineEnds {
    let mut ends = LineEnds {
        left: Vec::new(),
        right: Vec::new(),
    };
    for p in polylines {
        let (f, b) = (p[0], *p.last().unwrap());
        let ltr = f.x < b.x;
        ends.left.push(if ltr { f } else { b });
        ends.right.push(if ltr { b } else { f });
    }
    ends
}

struct EdgeDirection {
    /// dx / dy
    slope: f64,
    agreeing: Vec<V2>,
}

fn most_agreed_edge_direction(ends: &[V2]) -> EdgeDirection {
    let max_slope = MAX_EDGE_SLOPE_DEGREES.to_radians().tan();
    let agrees = |pt: V2, anchor: V2, slope: f64| {
        (pt.x - (anchor.x + slope * (pt.y - anchor.y))).abs() <= LINE_END_TOLERANCE
    };
    let mut best_slope = 0.0f64;
    let mut best_anchor = V2::ZERO;
    let mut most = 0;
    for i in 0..ends.len() {
        for j in i + 1..ends.len() {
            let dy = ends[j].y - ends[i].y;
            if dy.abs() < MIN_HEIGHT_FOR_EDGE_SLOPE {
                continue;
            }
            let slope = (ends[j].x - ends[i].x) / dy;
            if slope.abs() > max_slope {
                continue;
            }
            let agreeing = ends.iter().filter(|&&p| agrees(p, ends[i], slope)).count();
            let same_but_straighter = agreeing == most && slope.abs() < best_slope.abs();
            if agreeing > most || same_but_straighter {
                best_slope = slope;
                best_anchor = ends[i];
                most = agreeing;
            }
        }
    }
    let agreeing = if most > 0 {
        ends.iter()
            .copied()
            .filter(|&p| agrees(p, best_anchor, best_slope))
            .collect()
    } else {
        Vec::new()
    };
    EdgeDirection {
        slope: best_slope,
        agreeing,
    }
}

/// As [`most_agreed_edge_direction`], but a tilt that may just be measuring noise counts as none.
fn dominant_edge_direction(ends: &[V2]) -> EdgeDirection {
    let mut best = most_agreed_edge_direction(ends);
    let top = ends.iter().map(|p| p.y).fold(f64::MAX, f64::min);
    let bottom = ends.iter().map(|p| p.y).fold(f64::MIN, f64::max);
    let height = bottom - top;
    if height > 0.0 && best.slope.abs() < 2.0 * LINE_END_TOLERANCE / height {
        best.slope = 0.0;
    }
    best
}

fn enough_ends_agree(direction: &EdgeDirection, num_ends: usize) -> bool {
    direction.agreeing.len() >= 4.max(num_ends / 2)
}

/// A line with the given slope through the outermost line end, as long as the image is high.
/// `outwards` is -1 for the left edge and 1 for the right one.
fn edge_through_outermost_end(ends: &[V2], slope: f64, outwards: f64, image_height: f64) -> Line {
    let outermost = ends
        .iter()
        .map(|e| outwards * (e.x - slope * e.y))
        .fold(f64::MIN, f64::max);
    let x_at_top = outwards * outermost + outwards;
    Line::new(
        V2::new(x_at_top, 0.0),
        V2::new(x_at_top + slope * image_height, image_height),
    )
}

/// The first and the last row whose ink spans at least `min_width` pixels.
fn vertical_range_of_wide_rows(image: &BinaryImage, min_width: f64) -> Option<(i64, i64)> {
    let (w, h) = image.size();
    let mut range: Option<(i64, i64)> = None;
    for y in 0..h {
        let (mut first, mut last) = (-1i64, -1i64);
        for x in 0..w {
            if image.get(x, y) {
                if first < 0 {
                    first = x as i64;
                }
                last = x as i64;
            }
        }
        if first >= 0 && (last - first) as f64 >= min_width {
            range = Some((range.map_or(y as i64, |r| r.0), y as i64));
        }
    }
    range
}

fn bounds_from_text_lines(polylines: &[Polyline], image_height: f64) -> Option<(Line, Line)> {
    if polylines.is_empty() {
        return None;
    }
    let ends = line_ends_of(polylines);
    let left = dominant_edge_direction(&ends.left);
    let right = dominant_edge_direction(&ends.right);
    let left_ok = enough_ends_agree(&left, ends.left.len());
    let right_ok = enough_ends_agree(&right, ends.right.len());
    let fallback = if left_ok {
        left.slope
    } else if right_ok {
        right.slope
    } else {
        0.0
    };
    Some((
        edge_through_outermost_end(
            &ends.left,
            if left_ok { left.slope } else { fallback },
            -1.0,
            image_height,
        ),
        edge_through_outermost_end(
            &ends.right,
            if right_ok { right.slope } else { fallback },
            1.0,
            image_height,
        ),
    ))
}

/// Edges through the ends of the text lines, so that page numbers and indented blocks don't
/// tilt them; `None` if the lines are too few to build a dewarping model on.
fn fit_bounds_to_text_lines(
    polylines: &[Polyline],
    binarized: &BinaryImage,
    content: &Rect,
) -> Option<(Line, Line)> {
    if polylines.len() < MIN_TEXT_LINES {
        return None;
    }
    let mut first_y = f64::MAX;
    let mut last_y = f64::MIN;
    for p in polylines {
        let y = p.iter().map(|q| q.y).sum::<f64>() / p.len() as f64;
        first_y = first_y.min(y);
        last_y = last_y.max(y);
    }
    let line_span = last_y - first_y;
    if line_span < MIN_SHARE_OF_CONTENT_HEIGHT * content.h as f64 {
        return None;
    }
    let (left, right) = bounds_from_text_lines(polylines, binarized.height() as f64)?;
    let text_width = 0.5 * ((right.p1.x - left.p1.x) + (right.p2.x - left.p2.x));
    let (top, bottom) =
        vertical_range_of_wide_rows(binarized, MIN_TEXT_ROW_WIDTH_SHARE * text_width)?;
    let text_height = (bottom - top) as f64;
    if text_height <= 0.0 || line_span < MIN_SHARE_OF_TEXT_HEIGHT * text_height {
        return None;
    }
    Some((left, right))
}

#[derive(Clone, Copy, Debug, Default)]
struct FittedLine {
    /// dy / dx
    slope: f64,
    centroid: V2,
}

impl FittedLine {
    fn y_at(&self, x: f64) -> f64 {
        self.centroid.y + self.slope * (x - self.centroid.x)
    }
}

fn fit_straight_line(points: &[V2]) -> FittedLine {
    let mut c = V2::ZERO;
    for &p in points {
        c += p;
    }
    c = c / points.len() as f64;
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for &p in points {
        sxx += (p.x - c.x) * (p.x - c.x);
        sxy += (p.x - c.x) * (p.y - c.y);
    }
    FittedLine {
        slope: if sxx > 0.0 { sxy / sxx } else { 0.0 },
        centroid: c,
    }
}

/// The slope (dx / dy) of an edge from the line ends that agree on it, NaN if too few do.
fn trapezoid_edge_slope(ends: &[V2]) -> f64 {
    let direction = most_agreed_edge_direction(ends);
    if !enough_ends_agree(&direction, ends.len()) {
        return f64::NAN;
    }
    let swapped: Vec<V2> = direction
        .agreeing
        .iter()
        .map(|e| V2::new(e.y, e.x))
        .collect();
    fit_straight_line(&swapped).slope
}

fn fit_line_slope_trend(heights_and_slopes: &[V2]) -> FittedLine {
    let trend = fit_straight_line(heights_and_slopes);
    let max_off = MAX_LINE_SLOPE_OFF_TREND_DEGREES.to_radians().tan();
    let on_trend: Vec<V2> = heights_and_slopes
        .iter()
        .copied()
        .filter(|p| (p.y - trend.y_at(p.x)).abs() <= max_off)
        .collect();
    if on_trend.len() >= MIN_LINES_FOR_TRAPEZOID {
        fit_straight_line(&on_trend)
    } else {
        trend
    }
}

fn median_of(mut values: Vec<f64>) -> f64 {
    let mid = values.len() / 2;
    let (_, m, _) = values.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    *m
}

struct Trapezoid {
    bounds: (Line, Line),
    top: Vec<V2>,
    bottom: Vec<V2>,
}

/// The straight top and bottom lines of a trapezoid fit to the traced lines (the two ends of each,
/// left first), and its edges; `None` if the lines are too few.
fn fit_trapezoid(polylines: &[Polyline], content: &Rect, image_height: f64) -> Option<Trapezoid> {
    let n = polylines.len();
    if n < MIN_LINES_FOR_TRAPEZOID {
        return None;
    }
    let lines: Vec<FittedLine> = polylines.iter().map(|p| fit_straight_line(p)).collect();
    let middle_x = lines.iter().map(|l| l.centroid.x).sum::<f64>() / n as f64;
    let mut heights_and_slopes = Vec::with_capacity(n);
    let mut slopes = Vec::with_capacity(n);
    let mut top_y = f64::MAX;
    let mut bottom_y = f64::MIN;
    for l in &lines {
        let y = l.y_at(middle_x);
        heights_and_slopes.push(V2::new(y, l.slope));
        slopes.push(l.slope);
        top_y = top_y.min(y);
        bottom_y = bottom_y.max(y);
    }
    let median_slope = median_of(slopes);
    let (mut top_slope, mut bottom_slope) = (median_slope, median_slope);
    let (mut left_slope, mut right_slope) = (0.0, 0.0);
    let ends = line_ends_of(polylines);
    if bottom_y - top_y >= MIN_SHARE_OF_CONTENT_HEIGHT_TO_CONVERGE * content.h as f64 {
        let trend = fit_line_slope_trend(&heights_and_slopes);
        top_slope = trend.y_at(top_y);
        bottom_slope = trend.y_at(bottom_y);
        left_slope = trapezoid_edge_slope(&ends.left);
        right_slope = trapezoid_edge_slope(&ends.right);
        if left_slope.is_nan() || right_slope.is_nan() {
            let known = if left_slope.is_nan() {
                right_slope
            } else {
                left_slope
            };
            let max_off = MAX_EDGE_OFF_RIGHT_ANGLE_DEGREES.to_radians().tan();
            let turned = !known.is_nan() && (known + median_slope).abs() <= max_off;
            left_slope = if turned { known } else { 0.0 };
            right_slope = left_slope;
        }
    }
    let left = edge_through_outermost_end(&ends.left, left_slope, -1.0, image_height);
    let right = edge_through_outermost_end(&ends.right, right_slope, 1.0, image_height);
    let line_ends = |y: f64, slope: f64| {
        let lx = left.p1.x + left_slope * y;
        let rx = right.p1.x + right_slope * y;
        vec![
            V2::new(lx, y + slope * (lx - middle_x)),
            V2::new(rx, y + slope * (rx - middle_x)),
        ]
    };
    Some(Trapezoid {
        bounds: (left, right),
        top: line_ends(top_y, top_slope),
        bottom: line_ends(bottom_y, bottom_slope),
    })
}

/// How many pixels the middle of the line lies off the straight line through its ends, by the
/// parabola that fits the line best.
fn bow_of(polyline: &[V2]) -> f64 {
    let (f, b) = (polyline[0], *polyline.last().unwrap());
    let middle_x = 0.5 * (f.x + b.x);
    let half = 0.5 * (b.x - f.x).abs();
    if polyline.len() < 3 || half <= 0.0 {
        return 0.0;
    }
    let count = polyline.len() as f64;
    let t_of = |p: &V2| (p.x - middle_x) / half;
    let (mut mean_t, mut mean_tt, mut mean_y) = (0.0, 0.0, 0.0);
    for p in polyline {
        mean_t += t_of(p) / count;
        mean_tt += t_of(p) * t_of(p) / count;
        mean_y += p.y / count;
    }
    let (mut sum_tt, mut sum_ttt) = (0.0, 0.0);
    for p in polyline {
        let t = t_of(p);
        sum_tt += (t - mean_t) * (t - mean_t);
        sum_ttt += (t * t - mean_tt) * (t - mean_t);
    }
    let share_of_t = if sum_tt > 0.0 { sum_ttt / sum_tt } else { 0.0 };
    let (mut sum_y_rest, mut sum_rest2) = (0.0, 0.0);
    for p in polyline {
        let t = t_of(p);
        let rest = (t * t - mean_tt) - share_of_t * (t - mean_t);
        sum_y_rest += (p.y - mean_y) * rest;
        sum_rest2 += rest * rest;
    }
    if sum_rest2 > 0.0 {
        sum_y_rest / sum_rest2
    } else {
        0.0
    }
}

/// Whether the traced lines tell of a flat page. No lines tell of no curve.
fn lines_are_straight(polylines: &[Polyline]) -> bool {
    if polylines.is_empty() {
        return true;
    }
    median_of(polylines.iter().map(|p| bow_of(p)).collect()).abs() <= MAX_BOW_OF_FLAT_PAGE
}

/// Fills the unknown bends from the nearest known place and smooths them over three places.
fn filled_and_smoothed(bends: &[f64]) -> Vec<f64> {
    let n = bends.len();
    let first = bends.iter().position(|b| !b.is_nan());
    let last = bends.iter().rposition(|b| !b.is_nan());
    let (Some(first), Some(last)) = (first, last) else {
        return vec![0.0; n];
    };
    let mut filled = bends.to_vec();
    for i in 0..n {
        if filled[i].is_nan() {
            filled[i] = if i < first {
                filled[first]
            } else if i > last {
                filled[last]
            } else {
                filled[i - 1]
            };
        }
    }
    (0..n)
        .map(|i| (filled[i.saturating_sub(1)] + filled[i] + filled[(i + 1).min(n - 1)]) / 3.0)
        .collect()
}

/// Gives the straight top and bottom lines of a trapezoid the bend that the text lines share, or
/// leaves them as they are if the lines share none worth it.
fn bend_like_the_text_lines(polylines: &[Polyline], top: &mut Vec<V2>, bottom: &mut Vec<V2>) {
    let top_line = Line::new(top[0], *top.last().unwrap());
    let bottom_line = Line::new(bottom[0], *bottom.last().unwrap());
    let dx = |l: &Line| l.p2.x - l.p1.x;
    if dx(&top_line) <= 0.0
        || dx(&bottom_line) <= 0.0
        || bottom_line.p1.y <= top_line.p1.y
        || bottom_line.p2.y <= top_line.p2.y
    {
        return;
    }
    let y_on = |l: &Line, x: f64| l.p1.y + (x - l.p1.x) * (l.p2.y - l.p1.y) / (l.p2.x - l.p1.x);
    let edge_x_at = |on_top: V2, on_bottom: V2, y: f64| {
        on_top.x + (y - on_top.y) * (on_bottom.x - on_top.x) / (on_bottom.y - on_top.y)
    };
    let mut height_and_off: Vec<Vec<V2>> = vec![Vec::new(); BEND_PLACES];
    let mut num_lines = 0;
    for polyline in polylines {
        if polyline.len() < 2 {
            continue;
        }
        let leftmost = polyline
            .iter()
            .copied()
            .fold(polyline[0], |a, b| if b.x < a.x { b } else { a });
        let rightmost = polyline
            .iter()
            .copied()
            .fold(polyline[0], |a, b| if b.x > a.x { b } else { a });
        let left_edge = edge_x_at(top_line.p1, bottom_line.p1, leftmost.y);
        let right_edge = edge_x_at(top_line.p2, bottom_line.p2, leftmost.y);
        if right_edge <= left_edge
            || rightmost.x - leftmost.x
                < MIN_SHARE_OF_WIDTH_TO_TELL_A_BEND * (right_edge - left_edge)
        {
            continue;
        }
        let straight = fit_straight_line(polyline);
        num_lines += 1;
        let mut sums = vec![V2::ZERO; BEND_PLACES];
        let mut counts = vec![0usize; BEND_PLACES];
        for p in polyline {
            let place = (BEND_PLACES as f64 * (p.x - left_edge) / (right_edge - left_edge)).floor();
            if place >= 0.0 && place < BEND_PLACES as f64 {
                let place = place as usize;
                let top_y = y_on(&top_line, p.x);
                let span = y_on(&bottom_line, p.x) - top_y;
                if span <= 1e-6 {
                    continue;
                }
                sums[place] += V2::new((p.y - top_y) / span, p.y - straight.y_at(p.x));
                counts[place] += 1;
            }
        }
        for place in 0..BEND_PLACES {
            if counts[place] > 0 {
                height_and_off[place].push(sums[place] / counts[place] as f64);
            }
        }
    }
    let mut top_bends = vec![f64::NAN; BEND_PLACES];
    let mut bottom_bends = vec![f64::NAN; BEND_PLACES];
    for place in 0..BEND_PLACES {
        let points = &height_and_off[place];
        let num = points.len();
        if num < MIN_LINES_TO_TELL_A_BEND || num * 2 < num_lines {
            continue;
        }
        let off_by_height = fit_straight_line(points);
        let (mut squared_heights, mut squared_rest) = (0.0, 0.0);
        for p in points {
            let from_mean = p.x - off_by_height.centroid.x;
            let rest = p.y - off_by_height.y_at(p.x);
            squared_heights += from_mean * from_mean;
            squared_rest += rest * rest;
        }
        if squared_heights <= 0.0 {
            continue;
        }
        let scatter = (squared_rest / (num - 2) as f64).sqrt();
        let sure_part_at = |height: f64| {
            let bend = off_by_height.y_at(height);
            let from_mean = height - off_by_height.centroid.x;
            let uncertainty =
                scatter * (1.0 / num as f64 + from_mean * from_mean / squared_heights).sqrt();
            let sure = (bend.abs() - UNCERTAINTIES_TAKEN_OFF_A_BEND * uncertainty).max(0.0);
            if bend < 0.0 { -sure } else { sure }
        };
        top_bends[place] = sure_part_at(0.0);
        bottom_bends[place] = sure_part_at(1.0);
    }
    let top_bends = filled_and_smoothed(&top_bends);
    let bottom_bends = filled_and_smoothed(&bottom_bends);
    let largest = top_bends
        .iter()
        .chain(&bottom_bends)
        .fold(0.0f64, |m, b| m.max(b.abs()));
    if largest < MIN_BEND_WORTH_BENDING {
        return;
    }
    let bent = |straight: &Line, bends: &[f64]| {
        (0..=BEND_PLACES)
            .map(|i| {
                let here = 0.5 * (bends[i.saturating_sub(1)] + bends[i.min(BEND_PLACES - 1)]);
                straight.point_at(i as f64 / BEND_PLACES as f64) + V2::new(0.0, here)
            })
            .collect::<Vec<_>>()
    };
    *top = bent(&top_line, &top_bends);
    *bottom = bent(&bottom_line, &bottom_bends);
}

/// Whether the curve has both significant convexities and concavities.
fn is_curvature_consistent(polyline: &[V2]) -> bool {
    let n = polyline.len();
    if n <= 1 {
        return false;
    } else if n == 2 {
        return true;
    }
    let cos_threshold = ((90.0f32 - 6.0) as f64).to_radians().cos() as f32;
    let cos_sq_threshold = cos_threshold * cos_threshold;
    let (mut positive, mut negative) = (false, false);
    let seg = |i: usize| {
        let v = polyline[i + 1] - polyline[i];
        (v.x as f32, v.y as f32)
    };
    let (sx, sy) = seg(0);
    let mut prev_normal = (-sy, sx);
    let mut prev_normal_sq = sx * sx + sy * sy;
    for i in 1..n - 1 {
        let next = seg(i);
        let next_sq = next.0 * next.0 + next.1 * next.1;
        let mut cos_sq = 0.0f32;
        let mult = prev_normal_sq * next_sq;
        if mult > f32::EPSILON {
            let dot = prev_normal.0 * next.0 + prev_normal.1 * next.1;
            cos_sq = dot.abs() * dot / mult;
        }
        if cos_sq.abs() >= cos_sq_threshold {
            if cos_sq > 0.0 {
                positive = true;
            } else {
                negative = true;
            }
        }
        prev_normal = (-next.1, next.0);
        prev_normal_sq = next_sq;
    }
    !(positive && negative)
}

fn is_inside_bounds(pt: V2, left: &Line, right: &Line) -> bool {
    let normal = |l: &Line| {
        let v = l.vector();
        V2::new(v.y, -v.x)
    };
    let mut left_in = normal(left);
    if left_in.x < 0.0 {
        left_in = -left_in;
    }
    if left_in.dot(pt - left.p1) < 0.0 {
        return false;
    }
    let mut right_in = normal(right);
    if right_in.x > 0.0 {
        right_in = -right_in;
    }
    right_in.dot(pt - right.p1) >= 0.0
}

fn filter_short_curves(polylines: &mut Vec<Polyline>, left: &Line, right: &Line) {
    let p1 = LineProjector::new(left);
    let p2 = LineProjector::new(right);
    polylines.retain(|p| {
        let (f, b) = (p[0], *p.last().unwrap());
        p1.projection_dist(f) + p2.projection_dist(b) <= 0.3 * (b - f).norm()
    });
}

fn filter_out_of_bounds_curves(polylines: &mut Vec<Polyline>, left: &Line, right: &Line) {
    let outer_left = moved_sideways(left, -1.0, LINE_END_BEYOND_BOUND);
    let outer_right = moved_sideways(right, 1.0, LINE_END_BEYOND_BOUND);
    polylines.retain(|p| {
        is_inside_bounds(p[0], &outer_left, &outer_right)
            || is_inside_bounds(*p.last().unwrap(), &outer_left, &outer_right)
    });
}

/// `TowardsLineTracer`: walks from a point towards a line along the ridge of the distance map,
/// preferring the steps where the second derivative across the lines is largest.
struct TowardsLineTracer<'a> {
    dm: &'a Sedm,
    pm: &'a Grid,
    w: i64,
    h: i64,
    line: Line,
    last: (i64, i64),
    steps: Vec<(i64, i64)>,
    finished: bool,
}

impl<'a> TowardsLineTracer<'a> {
    fn new(dm: &'a Sedm, pm: &'a Grid, line: Line, initial: (i64, i64)) -> Self {
        let (w, h) = (dm.width() as i64, dm.height() as i64);
        let inside = initial.0 >= 0 && initial.1 >= 0 && initial.0 < w && initial.1 < h;
        let mut t = Self {
            dm,
            pm,
            w,
            h,
            line,
            last: initial,
            steps: Vec::new(),
            finished: !inside,
        };
        if !inside {
            return t;
        }
        let v = line.vector();
        let mut normal = V2::new(v.y, -v.x);
        let init = V2::new(initial.0 as f64, initial.1 as f64);
        if sides_of_line(&line, init, line.p1 + normal) > 0.0 {
            normal = -normal;
        }
        let dirs = [
            (-1, -1),
            (0, -1),
            (1, -1),
            (1, 0),
            (1, 1),
            (0, 1),
            (-1, 1),
            (-1, 0),
        ];
        let mut steps: Vec<(i64, i64)> = dirs
            .into_iter()
            .filter(|&(dx, dy)| normal.dot(V2::new(dx as f64, dy as f64)) > 0.0)
            .collect();
        let score = |d: &(i64, i64)| normal.dot(V2::new(d.0 as f64, d.1 as f64).unit());
        steps.sort_by(|a, b| score(b).total_cmp(&score(a)));
        t.steps = steps;
        t
    }

    fn dm_at(&self, p: (i64, i64)) -> u32 {
        self.dm.get(p.0 as u32, p.1 as u32)
    }

    fn trace(&mut self, max_dist: f32) -> Option<(i64, i64)> {
        if self.finished {
            return None;
        }
        let max_sqdist = (max_dist * max_dist).round() as i64;
        let mut cur = self.last;
        loop {
            let mut best_dm: Option<usize> = None;
            let mut best_pm: Option<usize> = None;
            let mut best_sq = 0u32;
            let mut best_prob = f32::MIN;
            for (i, &(dx, dy)) in self.steps.iter().enumerate() {
                let np = (cur.0 + dx, cur.1 + dy);
                if np.0 < 0 || np.1 < 0 || np.0 >= self.w || np.1 >= self.h {
                    continue;
                }
                let sqd = self.dm_at(np);
                if sqd > best_sq {
                    best_sq = sqd;
                    best_dm = Some(i);
                }
                let prob = self.pm.get(np.0 as usize, np.1 as usize);
                if prob > best_prob {
                    best_prob = prob;
                    best_pm = Some(i);
                }
            }
            let Some(best_dm) = best_dm else {
                self.finished = true;
                break;
            };
            let mut best = best_pm.unwrap_or(best_dm);
            let dm_step = self.steps[best_dm];
            if self.dm_at((cur.0 + dm_step.0, cur.1 + dm_step.1)) > self.dm_at(cur) {
                best = best_dm;
            }
            let step = self.steps[best];
            let next = (cur.0 + step.0, cur.1 + step.1);
            let as_v = |p: (i64, i64)| V2::new(p.0 as f64, p.1 as f64);
            if sides_of_line(&self.line, as_v(next), as_v(self.last)) < 0.0 {
                self.finished = true;
                break;
            }
            cur = next;
            let (vx, vy) = (cur.0 - self.last.0, cur.1 - self.last.1);
            if vx * vx + vy * vy > max_sqdist {
                self.last = cur;
                return Some(cur);
            }
        }
        if self.last != cur {
            self.last = cur;
            Some(cur)
        } else {
            None
        }
    }
}

/// The line half way between two lines: through their crossing, in the direction between them,
/// or between them when they are parallel.
fn calc_mid_line(l1: &Line, l2: &Line) -> Line {
    match l1.intersection(l2) {
        None => {
            let p1 = l2.p1;
            let p2 = if l1.length() > 1e-12 {
                LineProjector::new(l1).projection_point(p1)
            } else {
                l1.p1
            };
            let origin = (p1 + p2) * 0.5;
            let v = if l2.length() > 1e-12 {
                l2.vector()
            } else if l1.length() > 1e-12 {
                l1.vector()
            } else {
                V2::new(0.0, 1.0)
            };
            Line::new(origin, origin + v)
        }
        Some(x) => Line::new(x, x + avg_unit_vector(l1, l2)),
    }
}

/// The local maxima of the distance map along the middle line: one seed per line of text.
fn find_mid_line_seeds(sedm: &Sedm, mid_line: &Line) -> Vec<(i64, i64)> {
    let (w, h) = (sedm.width() as f64, sedm.height() as f64);
    let Some(line) = line_bounded_by_rect(mid_line, 0.0, 0.0, w - 1.0, h - 1.0) else {
        return Vec::new();
    };
    let mut seeds = Vec::new();
    let mut prev_pt = (0, 0);
    let mut prev_level = 0i64;
    let mut dir = 1i64;
    for pt in GridLineTraverser::new(&line) {
        let level = sedm.get(pt.0 as u32, pt.1 as u32) as i64;
        if (level - prev_level) * dir < 0 {
            if dir > 0 {
                seeds.push(prev_pt);
            }
            dir = -dir;
        }
        prev_pt = pt;
        prev_level = level;
    }
    seeds
}

/// `stretchGrayRange()` without clipping: the darkest level to 0, the lightest to 255.
fn stretch_gray_range(src: &GrayImage) -> GrayImage {
    let mut hist = [0u64; 256];
    for &v in src.data() {
        hist[v as usize] += 1;
    }
    let min = hist.iter().position(|&c| c > 0).unwrap_or(0) as i32;
    let max = hist.iter().rposition(|&c| c > 0).unwrap_or(255) as i32;
    let mut map = [0u8; 256];
    if min >= max {
        let avg = (min + max) / 2;
        for (i, m) in map.iter_mut().enumerate() {
            *m = if i as i32 <= avg { 0 } else { 255 };
        }
    } else {
        for (i, m) in map.iter_mut().enumerate() {
            let level = (i as i32).clamp(min, max);
            let num = 255 * (level - min);
            let denom = max - min;
            *m = ((num + denom / 2) / denom) as u8;
        }
    }
    GrayImage::from_raw(
        src.width(),
        src.height(),
        src.data().iter().map(|&v| map[v as usize]).collect(),
    )
}

/// Removes what touches the borders of the image, the specks, and everything outside the content.
fn sanitize_binary_image(image: &mut BinaryImage, content: &Rect) {
    let (w, h) = image.size();
    let mut seed = BinaryImage::filled(w, h, BWColor::Black);
    if w > 2 && h > 2 {
        seed.fill_rect(Rect::new(1, 1, w as i32 - 2, h as i32 - 2), BWColor::White);
    }
    let touching = seed_fill(&seed, image, Connectivity::Conn8);
    image.subtract_assign(&touching);
    let mut content_seeds = open_brick(image, (2, 3), BWColor::White);
    content_seeds.or_assign(&open_brick(image, (3, 2), BWColor::White));
    *image = seed_fill(&content_seeds, image, Connectivity::Conn8);
    let keep = content.intersect(&Rect::of_size(w, h));
    let mut cleared = BinaryImage::filled(w, h, BWColor::White);
    if !keep.is_empty() {
        for y in keep.y..keep.bottom() {
            for x in keep.x..keep.right() {
                if image.get(x as u32, y as u32) {
                    cleared.set(x as u32, y as u32, true);
                }
            }
        }
    }
    *image = cleared;
}

fn close_with_obstacles(
    image: &BinaryImage,
    obstacles: &BinaryImage,
    brick: (u32, u32),
) -> BinaryImage {
    let mut mask = close_brick(image, brick, BWColor::White);
    mask.subtract_assign(obstacles);
    seed_fill(image, &mask, Connectivity::Conn4)
}

fn threshold_image(grid: &Grid, pred: impl Fn(f32) -> bool) -> BinaryImage {
    let mut img = BinaryImage::filled(grid.w as u32, grid.h as u32, BWColor::White);
    for y in 0..grid.h {
        for x in 0..grid.w {
            if pred(grid.get(x, y)) {
                img.set(x as u32, y as u32, true);
            }
        }
    }
    img
}

/// Traces the lines of text between `bounds` on the (stretched) gray image.
fn extract_text_lines(image: &GrayImage, bounds: &(Line, Line)) -> Vec<Polyline> {
    let direction = avg_unit_vector(&bounds.0, &bounds.1);
    let src = Grid::from_gray(image, 1.0 / (255.0 * 8.0));
    let first = directional_derivative(&src, direction).blurred(6.0, 6.0);
    let main = directional_derivative(&first, direction);
    drop(first);
    let max = main.data.iter().copied().fold(0.0f32, f32::max);
    let threshold = max * 15.0 / 255.0;
    let initial = threshold_image(&main, |v| v > threshold);
    let abs = Grid {
        w: main.w,
        h: main.h,
        data: main.data.iter().map(|v| v.abs()).collect(),
    };
    let mut aux = abs.blurred(12.0, 12.0);
    for (a, &v) in aux.data.iter_mut().zip(&main.data) {
        *a += v - v.abs();
    }
    let mut post = threshold_image(&aux, |v| v > threshold);
    let obstacles = threshold_image(&aux, |v| v < -threshold);
    drop(aux);
    let initial = close_with_obstacles(&initial, &obstacles, (21, 21));
    post.and_assign(&initial);
    let sedm = Sedm::new(&post, DistType::ToWhite, Borders::ALL);
    let mid_line = calc_mid_line(&bounds.0, &bounds.1);
    let seeds = find_mid_line_seeds(&sedm, &mid_line);
    use rayon::prelude::*;
    seeds
        .par_iter()
        .map(|&seed| {
            let mut polyline = Vec::new();
            let mut tracer = TowardsLineTracer::new(&sedm, &main, bounds.0, seed);
            while let Some(p) = tracer.trace(TRACING_STEP) {
                polyline.push(V2::new(p.0 as f64, p.1 as f64));
            }
            polyline.reverse();
            polyline.push(V2::new(seed.0 as f64, seed.1 as f64));
            let mut tracer = TowardsLineTracer::new(&sedm, &main, bounds.1, seed);
            while let Some(p) = tracer.trace(TRACING_STEP) {
                polyline.push(V2::new(p.0 as f64, p.1 as f64));
            }
            polyline
        })
        .collect()
}

/// The lines of a page and what they were traced in, all at 200 DPI.
pub struct TracedPage {
    pub polylines: Vec<Polyline>,
    pub vert_bounds: (Line, Line),
    binarized: BinaryImage,
    content: Rect,
}

/// Everything up to the traced lines of `page`, a gray image at 200 DPI whose content box is
/// `content`.
pub fn trace_text_lines(page: &GrayImage, content: Rect) -> Option<TracedPage> {
    let (w, h) = page.size();
    if w < 2 || h < 2 {
        return None;
    }
    let mut binarized = binarize_wolf(page, (31, 31), 1, 254, 0.3, 0);
    sanitize_binary_image(&mut binarized, &content);
    let vert_bounds = detect_vert_content_bounds(&binarized);
    let mut polylines = extract_text_lines(&stretch_gray_range(page), &vert_bounds);
    polylines.retain(|p| !p.is_empty());
    let mut filter_bounds = vert_bounds;
    if polylines.len() >= MIN_TEXT_LINES
        && let Some(text_bounds) = bounds_from_text_lines(&polylines, h as f64)
    {
        let text_width = 0.5
            * ((text_bounds.1.p1.x - text_bounds.0.p1.x)
                + (text_bounds.1.p2.x - text_bounds.0.p2.x));
        if text_width > 2.0 * LINE_END_TOLERANCE {
            filter_bounds = text_bounds;
        }
    }
    filter_short_curves(&mut polylines, &filter_bounds.0, &filter_bounds.1);
    filter_out_of_bounds_curves(&mut polylines, &vert_bounds.0, &vert_bounds.1);
    let mut down = avg_unit_vector(&vert_bounds.0, &vert_bounds.1);
    if down.y < 0.0 {
        down = -down;
    }
    refine(page, down, &mut polylines, 100);
    polylines.retain(|p| is_curvature_consistent(p));
    Some(TracedPage {
        polylines,
        vert_bounds,
        binarized,
        content,
    })
}

/// What the automatic method makes of a traced page.
pub enum Traced {
    /// A flat page: the trapezoid of its lines (invalid when they are too few).
    Flat(DistortionModel),
    /// A curved page: its lines and the bounds of its text, for the model builder; `None` when
    /// the lines are too few or cover too little of the page.
    Curved(Option<(Vec<Polyline>, (Line, Line))>),
}

impl TracedPage {
    fn trapezoid(&self, bent: bool) -> DistortionModel {
        let Some(mut t) = fit_trapezoid(
            &self.polylines,
            &self.content,
            self.binarized.height() as f64,
        ) else {
            return DistortionModel::default();
        };
        if bent {
            bend_like_the_text_lines(&self.polylines, &mut t.top, &mut t.bottom);
        }
        let _ = t.bounds;
        DistortionModel::new(Curve::new(t.top), Curve::new(t.bottom))
    }

    /// `TextLineTracer::trace()`.
    pub fn auto(self) -> Traced {
        if lines_are_straight(&self.polylines) {
            return Traced::Flat(self.trapezoid(true));
        }
        let bounds = fit_bounds_to_text_lines(&self.polylines, &self.binarized, &self.content);
        Traced::Curved(bounds.map(|b| (self.polylines, b)))
    }

    /// `TextLineTracer::traceTrapezoid()`: the lines taken as straight.
    pub fn trapezoid_model(&self) -> DistortionModel {
        self.trapezoid(false)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn bows_of_lines() {
        let straight: Vec<V2> = (0..=10)
            .map(|i| V2::new(i as f64 * 10.0, 50.0 + i as f64))
            .collect();
        assert!(bow_of(&straight).abs() < 1e-9);
        // y = 50 + 6 t^2 for t from -1 to 1: the bow is the coefficient of t^2.
        let bent: Vec<V2> = (0..=20)
            .map(|i| {
                let t = i as f64 / 10.0 - 1.0;
                V2::new(100.0 + 100.0 * t, 50.0 + 6.0 * t * t)
            })
            .collect();
        assert!((bow_of(&bent) - 6.0).abs() < 1e-9);
        assert!(!lines_are_straight(&[
            bent.clone(),
            bent.clone(),
            straight.clone()
        ]));
        assert!(lines_are_straight(&[bent, straight.clone(), straight]));
    }

    #[test]
    fn curvature_consistency() {
        let arc: Vec<V2> = (0..=10)
            .map(|i| V2::new(i as f64 * 10.0, (i as f64 - 5.0).powi(2)))
            .collect();
        assert!(is_curvature_consistent(&arc));
        let zigzag: Vec<V2> = (0..=10)
            .map(|i| V2::new(i as f64 * 10.0, if i % 2 == 0 { 0.0 } else { 8.0 }))
            .collect();
        assert!(!is_curvature_consistent(&zigzag));
    }

    #[test]
    fn edges_from_line_ends() {
        let ends: Vec<V2> = (0..10)
            .map(|i| V2::new(100.0 + i as f64 * 2.0, 50.0 + i as f64 * 40.0))
            .collect();
        let d = most_agreed_edge_direction(&ends);
        assert!((d.slope - 0.05).abs() < 1e-12);
        assert_eq!(d.agreeing.len(), 10);
        let edge = edge_through_outermost_end(&ends, d.slope, -1.0, 500.0);
        assert!((edge.p1.x - 96.5).abs() < 1e-9, "{edge:?}");
    }

    #[test]
    fn bends_fill_and_smooth() {
        let b = filled_and_smoothed(&[f64::NAN, 3.0, f64::NAN, 6.0, f64::NAN]);
        assert_eq!(b, vec![3.0, 3.0, 4.0, 5.0, 6.0]);
        assert_eq!(filled_and_smoothed(&[f64::NAN; 3]), vec![0.0; 3]);
    }

    /// A page of `n` lines of "text" (bars of dashes), each bent by `bend(x)` pixels.
    pub(crate) fn drawn_page(n: u32, bend: impl Fn(f64) -> f64) -> GrayImage {
        let (w, h) = (1200u32, 1600u32);
        let mut img = GrayImage::filled(w, h, 255);
        for i in 0..n {
            let base = 150.0 + i as f64 * 1300.0 / n as f64;
            for x in 150..1050u32 {
                // Words of 40 pixels with gaps of 12.
                if x % 52 >= 40 {
                    continue;
                }
                let y0 = (base + bend(x as f64)).round() as i64;
                for y in y0..y0 + 14 {
                    // Letters: 6 pixels of ink, 2 of paper.
                    if x % 8 < 6 && y >= 0 && y < h as i64 {
                        img.set(x, y as u32, 30);
                    }
                }
            }
        }
        img
    }

    #[test]
    fn traces_the_lines_of_a_drawn_page() {
        let page = drawn_page(20, |_| 0.0);
        let traced = trace_text_lines(&page, Rect::new(100, 100, 1000, 1400)).unwrap();
        assert!(
            traced.polylines.len() >= 18,
            "{} lines",
            traced.polylines.len()
        );
        for p in &traced.polylines {
            let ys: Vec<f64> = p.iter().map(|q| q.y).collect();
            let spread = ys.iter().cloned().fold(f64::MIN, f64::max)
                - ys.iter().cloned().fold(f64::MAX, f64::min);
            assert!(spread < 4.0, "{p:?}");
            assert!(
                p[0].x < 200.0 && p.last().unwrap().x > 1000.0,
                "{:?} {:?}",
                p[0],
                p.last()
            );
        }
        assert!(lines_are_straight(&traced.polylines));
        match traced.auto() {
            Traced::Flat(model) => assert!(model.is_valid()),
            Traced::Curved(_) => panic!("a flat page taken for a curved one"),
        }
    }

    #[test]
    fn a_curved_page_gives_curves() {
        // The lines sag towards the right edge, as near the spine of a book.
        let page = drawn_page(20, |x| {
            let t = ((x - 150.0) / 900.0).clamp(0.0, 1.0);
            25.0 * t.powi(3)
        });
        let traced = trace_text_lines(&page, Rect::new(100, 100, 1000, 1450)).unwrap();
        assert!(
            traced.polylines.len() >= 15,
            "{} lines",
            traced.polylines.len()
        );
        match traced.auto() {
            Traced::Curved(Some((lines, _))) => assert!(lines.len() >= 15),
            Traced::Curved(None) => panic!("no bounds"),
            Traced::Flat(_) => panic!("a curved page taken for a flat one"),
        }
    }
}

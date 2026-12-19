//! `detectVertContentBounds()`: the left and the right edges of the content of a binarized page,
//! as lines: the convex envelope of the ink seen from each side, whose most agreed direction
//! (RANSAC over its segments) goes through its outermost point.

use super::geom::{Line, Prng, V2};
use crate::binary::BinaryImage;

#[derive(Clone, Copy)]
struct VertRange {
    top: i32,
    bottom: i32,
}

#[derive(Clone, Copy)]
struct Segment {
    p1: (i32, i32),
    p2: (i32, i32),
    unit: V2,
    vert_dist: i32,
}

impl Segment {
    fn dist_to_vert_line(&self, x: i32) -> i32 {
        (self.p1.0 - x).abs().min((self.p2.0 - x).abs())
    }
}

struct ColumnProcessor {
    leading_top: (i32, i32),
    path: std::collections::VecDeque<(i32, i32)>,
    max_segment_sq_len: i64,
    /// -1 for the left side, 1 for the right one.
    side: i32,
}

impl ColumnProcessor {
    fn new(w: u32, h: u32, side: i32) -> Self {
        let (w, h) = (w as i64, h as i64);
        Self {
            leading_top: (0, 0),
            path: Default::default(),
            max_segment_sq_len: (w * w + h * h) / 3,
            side,
        }
    }

    fn concave(&self, top: (i32, i32), mid: (i32, i32), bottom: (i32, i32)) -> bool {
        let v1 = (mid.0 - top.0, mid.1 - top.1);
        let v2 = (bottom.0 - mid.0, bottom.1 - mid.1);
        let cross_z = v1.0 as i64 * v2.1 as i64 - v2.0 as i64 * v1.1 as i64;
        cross_z * (self.side as i64) < 0
    }

    fn too_long(&self, p1: (i32, i32), p2: (i32, i32)) -> bool {
        let (dx, dy) = ((p2.0 - p1.0) as i64, (p2.1 - p1.1) as i64);
        dx * dx + dy * dy > self.max_segment_sq_len
    }

    fn process(&mut self, x: i32, range: Option<VertRange>) {
        let Some(range) = range else {
            return;
        };
        if self.path.is_empty() {
            self.leading_top = (x, range.top);
            self.path.push_front(self.leading_top);
            if range.top != range.bottom {
                self.path.push_back((x, range.bottom));
            }
            return;
        }
        if range.top < self.path.front().unwrap().1 {
            let top = (x, range.top);
            let mut mid = 0;
            while mid + 1 < self.path.len() && self.concave(top, self.path[mid], self.path[mid + 1])
            {
                mid += 1;
            }
            if !self.too_long(top, self.path[mid]) {
                self.path.drain(..mid);
            }
            self.path.push_front(top);
        }
        if range.bottom > self.path.back().unwrap().1 {
            let bottom = (x, range.bottom);
            let mut mid = self.path.len() - 1;
            while mid >= 1 && self.concave(self.path[mid - 1], self.path[mid], bottom) {
                mid -= 1;
            }
            if !self.too_long(bottom, self.path[mid]) {
                self.path.truncate(mid + 1);
            }
            self.path.push_back(bottom);
        }
    }

    fn approximate_with_line(&self) -> Line {
        let mut segments: Vec<Segment> = Vec::new();
        for i in 1..self.path.len() {
            let (p1, p2) = (self.path[i - 1], self.path[i]);
            let v = V2::new((p2.0 - p1.0) as f64, (p2.1 - p1.1) as f64);
            if v.x.abs() > v.y.abs() {
                continue;
            }
            segments.push(Segment {
                p1,
                p2,
                unit: v.unit(),
                vert_dist: p2.1 - p1.1,
            });
        }
        let cos_threshold = 4.0f64.to_radians().cos();
        let mut best: (Vec<Segment>, i64) = (Vec::new(), 0);
        let mut assess = |seed: &Segment, all: &[Segment]| {
            let model: Vec<Segment> = all
                .iter()
                .filter(|s| s.unit.dot(seed.unit) > cos_threshold)
                .copied()
                .collect();
            let total: i64 = model.iter().map(|s| s.vert_dist as i64).sum();
            if total > best.1 {
                best = (model, total);
            }
        };
        let num_best = segments.len().min(6);
        let leading_x = self.leading_top.0;
        segments.sort_by_key(|s| s.dist_to_vert_line(leading_x));
        for i in 0..num_best {
            assess(&segments[i], &segments);
        }
        if !segments.is_empty() {
            let mut prng = Prng::new(0);
            for _ in 0..200 {
                let i = prng.next_u32() as usize % segments.len();
                assess(&segments[i], &segments);
            }
        }
        if best.0.is_empty() {
            let p = V2::new(self.leading_top.0 as f64, self.leading_top.1 as f64);
            return Line::new(p, p + V2::new(0.0, 1.0));
        }
        self.interpolate_segments(&best.0)
    }

    fn interpolate_segments(&self, segments: &[Segment]) -> Line {
        let mut accum = V2::ZERO;
        let mut weight_sum = 0.0;
        for s in segments {
            let weight = (s.vert_dist as f64).sqrt();
            accum += s.unit * weight;
            weight_sum += weight;
        }
        accum = accum / weight_sum;
        let front = self.path[0];
        let mut origin = V2::new(front.0 as f64, front.1 as f64);
        let mut normal = V2::new(-accum.y, accum.x);
        if (self.side > 0) != (normal.x < 0.0) {
            normal = -normal;
        }
        for &(x, y) in &self.path {
            let p = V2::new(x as f64, y as f64);
            if normal.dot(p - origin) < 0.0 {
                origin = p;
            }
        }
        Line::new(origin, origin + accum)
    }
}

/// The column ranges of the black pixels: the first and the last row with ink.
fn vert_ranges(image: &BinaryImage) -> Vec<Option<VertRange>> {
    let (w, h) = image.size();
    let mut tops = vec![None; w as usize];
    let mut bottoms = vec![0i32; w as usize];
    for y in 0..h {
        for x in 0..w {
            if image.get(x, y) {
                if tops[x as usize].is_none() {
                    tops[x as usize] = Some(y as i32);
                }
                bottoms[x as usize] = y as i32;
            }
        }
    }
    tops.into_iter()
        .zip(bottoms)
        .map(|(t, b)| t.map(|top| VertRange { top, bottom: b }))
        .collect()
}

/// The line from where `line` crosses the top of the image to where it crosses `y = height`.
fn extend_line(line: &Line, height: f64) -> Line {
    let top = Line::new(V2::ZERO, V2::new(1.0, 0.0));
    let bottom = Line::new(V2::new(0.0, height), V2::new(1.0, height));
    Line::new(
        line.intersection(&top).unwrap_or(V2::ZERO),
        line.intersection(&bottom).unwrap_or(V2::ZERO),
    )
}

/// The left and the right bound of the content of `image`, each from the top of the image to its
/// bottom, one pixel outside the ink.
pub fn detect_vert_content_bounds(image: &BinaryImage) -> (Line, Line) {
    let (w, h) = image.size();
    let cols = vert_ranges(image);
    let mut left = ColumnProcessor::new(w, h, -1);
    for (x, range) in cols.iter().enumerate() {
        left.process(x as i32, *range);
    }
    let mut right = ColumnProcessor::new(w, h, 1);
    for (x, range) in cols.iter().enumerate().rev() {
        right.process(x as i32, *range);
    }
    let shift = |l: Line, dx: f64| Line::new(l.p1 + V2::new(dx, 0.0), l.p2 + V2::new(dx, 0.0));
    (
        extend_line(&shift(left.approximate_with_line(), -1.0), h as f64),
        extend_line(&shift(right.approximate_with_line(), 1.0), h as f64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BWColor;
    use crate::geom::Rect;

    #[test]
    fn bounds_of_a_block_of_lines() {
        // Lines of text from x = 40 to x = 160, the third one shorter.
        let mut img = BinaryImage::filled(200, 300, BWColor::White);
        for i in 0..10 {
            let right = if i == 2 { 110 } else { 160 };
            img.fill_rect(Rect::new(40, 30 + i * 25, right - 40, 8), BWColor::Black);
        }
        let (l, r) = detect_vert_content_bounds(&img);
        assert!(
            (l.p1.x - 39.0).abs() < 1e-9 && (l.p2.x - 39.0).abs() < 1e-9,
            "{l:?}"
        );
        assert!(
            (r.p1.x - 160.0).abs() < 1e-9 && (r.p2.x - 160.0).abs() < 1e-9,
            "{r:?}"
        );
        assert_eq!((l.p1.y, l.p2.y), (0.0, 300.0));
    }

    #[test]
    fn slanted_bounds() {
        // A parallelogram: each row shifted by one pixel every 10 rows.
        let mut img = BinaryImage::filled(300, 400, BWColor::White);
        for y in 50..350u32 {
            let x0 = 60 + y / 10;
            for x in x0..x0 + 150 {
                img.set(x, y, true);
            }
        }
        let (l, r) = detect_vert_content_bounds(&img);
        let slope = |line: &Line| (line.p2.x - line.p1.x) / (line.p2.y - line.p1.y);
        assert!((slope(&l) - 0.1).abs() < 0.01, "{l:?}");
        assert!((slope(&r) - 0.1).abs() < 0.01, "{r:?}");
        // At y = 200 the ink spans x = 80 to 229.
        let x_at = |line: &Line, y: f64| line.p1.x + slope(line) * (y - line.p1.y);
        assert!((x_at(&l, 200.0) - 79.0).abs() < 1.5, "{}", x_at(&l, 200.0));
        assert!((x_at(&r, 200.0) - 230.0).abs() < 1.5, "{}", x_at(&r, 200.0));
    }
}

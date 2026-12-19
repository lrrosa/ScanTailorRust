//! Small geometry for the dewarping: a 2D vector with arithmetic, lines, the projection on a
//! line (`ToLineProjector`), dense linear systems (`LinearSolver`, `MatrixCalc`) and homographies
//! (`HomographicTransform`).

use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

use crate::geom::PointF;

/// A point or vector in the plane.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V2 {
    pub x: f64,
    pub y: f64,
}

impl V2 {
    pub const ZERO: V2 = V2 { x: 0.0, y: 0.0 };

    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }

    pub fn dot(self, o: V2) -> f64 {
        self.x * o.x + self.y * o.y
    }

    /// The z of the cross product: positive when `o` turns counterclockwise from `self` (with y
    /// up).
    pub fn cross(self, o: V2) -> f64 {
        self.x * o.y - self.y * o.x
    }

    pub fn squared_norm(self) -> f64 {
        self.dot(self)
    }

    pub fn norm(self) -> f64 {
        self.x.hypot(self.y)
    }

    /// The vector turned a quarter turn: `(-y, x)`.
    pub fn normal(self) -> V2 {
        V2::new(-self.y, self.x)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }

    /// The vector of length 1 in the same direction, or zero.
    pub fn unit(self) -> V2 {
        let n = self.norm();
        if n > f64::EPSILON { self / n } else { V2::ZERO }
    }
}

impl From<PointF> for V2 {
    fn from(p: PointF) -> Self {
        V2::new(p.x, p.y)
    }
}

impl From<V2> for PointF {
    fn from(v: V2) -> Self {
        PointF::new(v.x, v.y)
    }
}

impl Add for V2 {
    type Output = V2;
    fn add(self, o: V2) -> V2 {
        V2::new(self.x + o.x, self.y + o.y)
    }
}

impl AddAssign for V2 {
    fn add_assign(&mut self, o: V2) {
        *self = *self + o;
    }
}

impl Sub for V2 {
    type Output = V2;
    fn sub(self, o: V2) -> V2 {
        V2::new(self.x - o.x, self.y - o.y)
    }
}

impl SubAssign for V2 {
    fn sub_assign(&mut self, o: V2) {
        *self = *self - o;
    }
}

impl Mul<f64> for V2 {
    type Output = V2;
    fn mul(self, k: f64) -> V2 {
        V2::new(self.x * k, self.y * k)
    }
}

impl Mul<V2> for f64 {
    type Output = V2;
    fn mul(self, v: V2) -> V2 {
        v * self
    }
}

impl Div<f64> for V2 {
    type Output = V2;
    fn div(self, k: f64) -> V2 {
        V2::new(self.x / k, self.y / k)
    }
}

impl Neg for V2 {
    type Output = V2;
    fn neg(self) -> V2 {
        V2::new(-self.x, -self.y)
    }
}

/// A line through two points (`QLineF`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Line {
    pub p1: V2,
    pub p2: V2,
}

impl Line {
    pub const fn new(p1: V2, p2: V2) -> Self {
        Self { p1, p2 }
    }

    pub fn vector(&self) -> V2 {
        self.p2 - self.p1
    }

    pub fn length(&self) -> f64 {
        self.vector().norm()
    }

    /// The point at `t` along the line: `p1` at 0, `p2` at 1.
    pub fn point_at(&self, t: f64) -> V2 {
        self.p1 + self.vector() * t
    }

    /// `QLineF::normalVector()`: the line from `p1` a quarter turn from this one, as long.
    pub fn normal_vector(&self) -> Line {
        let v = self.vector();
        Line::new(self.p1, self.p1 + V2::new(v.y, -v.x))
    }

    /// Where the two infinite lines cross, `None` when they are parallel
    /// (`QLineF::intersects()` returning `NoIntersection`).
    pub fn intersection(&self, o: &Line) -> Option<V2> {
        let a = self.vector();
        let b = o.vector();
        let denom = a.cross(b);
        if denom == 0.0 || !denom.is_finite() {
            return None;
        }
        let t = (o.p1 - self.p1).cross(b) / denom;
        Some(self.point_at(t))
    }
}

/// `ToLineProjector`: projects points on a line.
#[derive(Clone, Copy, Debug)]
pub struct LineProjector {
    origin: V2,
    vec: V2,
    mat: V2,
}

impl LineProjector {
    pub fn new(line: &Line) -> Self {
        let vec = line.vector();
        let ata = vec.dot(vec);
        let mat = if ata.abs() > f64::EPSILON {
            vec / ata
        } else {
            V2::ZERO
        };
        Self {
            origin: line.p1,
            vec,
            mat,
        }
    }

    /// Where the projection of `pt` lies along the line: 0 at its first point, 1 at the second.
    pub fn projection_scalar(&self, pt: V2) -> f64 {
        self.mat.dot(pt - self.origin)
    }

    pub fn projection_point(&self, pt: V2) -> V2 {
        self.origin + self.vec * self.projection_scalar(pt)
    }

    pub fn projection_sq_dist(&self, pt: V2) -> f64 {
        (self.projection_point(pt) - pt).squared_norm()
    }

    pub fn projection_dist(&self, pt: V2) -> f64 {
        self.projection_sq_dist(pt).sqrt()
    }
}

/// A system of equations that cannot be solved, or a model it comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unsolvable;

impl std::fmt::Display for Unsolvable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the equations of the dewarping cannot be solved")
    }
}

impl std::error::Error for Unsolvable {}

/// Solves `a x = b` for a square `n` x `n` matrix `a` (row-major), by Gaussian elimination with
/// partial pivoting. As the fork's `LinearSolver`, a pivot below `min(sqrt(eps), eps * n *
/// max |a|)` makes the matrix singular, as does an entry that is not finite.
pub fn solve(mut a: Vec<f64>, mut b: Vec<f64>, n: usize) -> Result<Vec<f64>, Unsolvable> {
    debug_assert_eq!(a.len(), n * n);
    debug_assert_eq!(b.len(), n);
    if a.iter().chain(&b).any(|v| !v.is_finite()) {
        return Err(Unsolvable);
    }
    let largest = a.iter().fold(0.0f64, |m, v| m.max(v.abs()));
    let threshold = f64::EPSILON.sqrt().min(f64::EPSILON * n as f64 * largest);
    for col in 0..n {
        let pivot = (col..n)
            .max_by(|&i, &j| a[i * n + col].abs().total_cmp(&a[j * n + col].abs()))
            .unwrap_or(col);
        if !(a[pivot * n + col].abs() > threshold) {
            return Err(Unsolvable);
        }
        if pivot != col {
            for c in 0..n {
                a.swap(pivot * n + c, col * n + c);
            }
            b.swap(pivot, col);
        }
        let p = a[col * n + col];
        for r in col + 1..n {
            let f = a[r * n + col] / p;
            if f != 0.0 {
                for c in col..n {
                    a[r * n + c] -= f * a[col * n + c];
                }
                b[r] -= f * b[col];
            }
        }
    }
    let mut x = vec![0.0; n];
    for r in (0..n).rev() {
        let mut s = b[r];
        for c in r + 1..n {
            s -= a[r * n + c] * x[c];
        }
        x[r] = s / a[r * n + r];
    }
    if x.iter().all(|v| v.is_finite()) {
        Ok(x)
    } else {
        Err(Unsolvable)
    }
}

/// A homography of the plane (`HomographicTransform<2, double>`): a 3 x 3 matrix, row-major.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography2 {
    pub m: [f64; 9],
}

impl Homography2 {
    pub fn map(&self, p: V2) -> V2 {
        let m = &self.m;
        let w = m[6] * p.x + m[7] * p.y + m[8];
        V2::new(
            (m[0] * p.x + m[1] * p.y + m[2]) / w,
            (m[3] * p.x + m[4] * p.y + m[5]) / w,
        )
    }

    /// The inverse, by the adjugate.
    pub fn inverse(&self) -> Result<Homography2, Unsolvable> {
        let m = &self.m;
        let c = [
            m[4] * m[8] - m[5] * m[7],
            m[2] * m[7] - m[1] * m[8],
            m[1] * m[5] - m[2] * m[4],
            m[5] * m[6] - m[3] * m[8],
            m[0] * m[8] - m[2] * m[6],
            m[2] * m[3] - m[0] * m[5],
            m[3] * m[7] - m[4] * m[6],
            m[1] * m[6] - m[0] * m[7],
            m[0] * m[4] - m[1] * m[3],
        ];
        let det = m[0] * c[0] + m[1] * c[3] + m[2] * c[6];
        if det == 0.0 || !det.is_finite() {
            return Err(Unsolvable);
        }
        Ok(Homography2 {
            m: c.map(|v| v / det),
        })
    }

    /// `fourPoint2DHomography()`: the homography that takes each `from` to its `to`.
    pub fn from_four_points(pairs: &[(V2, V2); 4]) -> Result<Homography2, Unsolvable> {
        let mut a = vec![0.0; 64];
        let mut b = vec![0.0; 8];
        for (i, (from, to)) in pairs.iter().enumerate() {
            let r = 2 * i;
            a[r * 8..r * 8 + 8].copy_from_slice(&[
                -from.x,
                -from.y,
                -1.0,
                0.0,
                0.0,
                0.0,
                to.x * from.x,
                to.x * from.y,
            ]);
            b[r] = -to.x;
            let r = r + 1;
            a[r * 8..r * 8 + 8].copy_from_slice(&[
                0.0,
                0.0,
                0.0,
                -from.x,
                -from.y,
                -1.0,
                to.y * from.x,
                to.y * from.y,
            ]);
            b[r] = -to.y;
        }
        let h = solve(a, b, 8)?;
        Ok(Homography2 {
            m: [h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0],
        })
    }
}

/// A homography of the line (`HomographicTransform<1, double>`): `(a x + b) / (c x + d)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Homography1 {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
}

impl Homography1 {
    pub const NAN: Homography1 = Homography1 {
        a: f64::NAN,
        b: f64::NAN,
        c: f64::NAN,
        d: f64::NAN,
    };

    pub fn map(&self, x: f64) -> f64 {
        (x * self.a + self.b) / (x * self.c + self.d)
    }

    /// `threePoint1DHomography()`: the homography that takes each `from` to its `to`; all NaN
    /// when a value is not finite.
    pub fn from_three_points(pairs: &[(f64, f64); 3]) -> Result<Homography1, Unsolvable> {
        if pairs.iter().any(|(f, t)| !f.is_finite() || !t.is_finite()) {
            return Ok(Homography1::NAN);
        }
        let mut a = vec![0.0; 9];
        let mut b = vec![0.0; 3];
        for (r, &(from, to)) in pairs.iter().enumerate() {
            a[r * 3..r * 3 + 3].copy_from_slice(&[-from, -1.0, from * to]);
            b[r] = -to;
        }
        let h = solve(a, b, 3)?;
        Ok(Homography1 {
            a: h[0],
            b: h[1],
            c: h[2],
            d: 1.0,
        })
    }
}

/// `SegmentHint`: the segment found last and the direction of travel, which the next search
/// probes first.
#[derive(Clone, Copy, Debug)]
pub struct SegmentHint {
    last: isize,
    direction: isize,
}

impl Default for SegmentHint {
    fn default() -> Self {
        Self {
            last: 0,
            direction: 1,
        }
    }
}

impl SegmentHint {
    fn update(&mut self, segment: isize) {
        if segment != self.last {
            self.direction = if segment < self.last { -1 } else { 1 };
        }
        self.last = segment;
    }
}

/// `findSegmentBinary()`: the first point of the segment `[i, i + 1]` whose ends lie on both
/// sides of the value searched for (`signed(i)` is the signed difference from it).
fn find_segment_binary(num_points: usize, signed: impl Fn(usize) -> f64) -> usize {
    let mut left = 0;
    let mut right = num_points - 1;
    let mut left_value = signed(left);
    while left + 1 < right {
        let mid = (left + right) >> 1;
        let mid_value = signed(mid);
        if mid_value * left_value <= 0.0 {
            right = mid;
        } else {
            left = mid;
            left_value = mid_value;
        }
    }
    left
}

/// `ArcLengthMapper`: maps `x` to the arc length of the polyline through samples `(x, f(x))`
/// and back.
#[derive(Clone, Debug, Default)]
pub struct ArcLengthMapper {
    /// `(x, arc length)`.
    samples: Vec<(f64, f64)>,
    prev_fx: f64,
}

impl ArcLengthMapper {
    /// Adds a sample; one not to the right of the last is ignored.
    pub fn add_sample(&mut self, x: f64, fx: f64) {
        let mut arc_len = 0.0;
        if let Some(&(last_x, last_arc)) = self.samples.last() {
            let dx = x - last_x;
            let dy = fx - self.prev_fx;
            if !(dx > 0.0) {
                return;
            }
            arc_len = last_arc + dx.hypot(dy);
        }
        self.samples.push((x, arc_len));
        self.prev_fx = fx;
    }

    pub fn total_arc_length(&self) -> f64 {
        if self.samples.len() < 2 {
            0.0
        } else {
            self.samples.last().unwrap().1
        }
    }

    /// Scales the arc lengths so that the total is `total`.
    pub fn normalize_range(&mut self, total: f64) {
        if self.samples.len() <= 1 {
            return;
        }
        let current = self.samples.last().unwrap().1;
        if current == 0.0 {
            return;
        }
        let scale = total / current;
        for s in &mut self.samples {
            s.1 *= scale;
        }
    }

    fn check_segment(&self, v: f64, segment: isize, key: impl Fn(&(f64, f64)) -> f64) -> bool {
        if segment < 0 || segment >= self.samples.len() as isize - 1 {
            return false;
        }
        let s = segment as usize;
        (v - key(&self.samples[s])) * (v - key(&self.samples[s + 1])) <= 0.0
    }

    fn interpolate_arc_len(&self, arc_len: f64, segment: usize) -> f64 {
        let (x0, a0) = self.samples[segment];
        let (x1, a1) = self.samples[segment + 1];
        let da = a1 - a0;
        if !(da > 0.0) || !da.is_finite() {
            return if (arc_len - a0).abs() <= (arc_len - a1).abs() {
                x0
            } else {
                x1
            };
        }
        x0 + (arc_len - a0) * (x1 - x0) / da
    }

    fn interpolate_x(&self, x: f64, segment: usize) -> f64 {
        let (x0, a0) = self.samples[segment];
        let (x1, a1) = self.samples[segment + 1];
        let dx = x1 - x0;
        if !(dx > 0.0) || !dx.is_finite() {
            return if (x - x0).abs() <= (x - x1).abs() {
                a0
            } else {
                a1
            };
        }
        a0 + (a1 - a0) * (x - x0) / dx
    }

    fn lookup(
        &self,
        v: f64,
        hint: &mut SegmentHint,
        key: impl Fn(&(f64, f64)) -> f64 + Copy,
        interpolate: impl Fn(&Self, f64, usize) -> f64,
    ) -> f64 {
        let n = self.samples.len();
        if v < key(&self.samples[0]) {
            hint.update(0);
            return interpolate(self, v, 0);
        } else if v > key(&self.samples[n - 1]) {
            hint.update(n as isize - 2);
            return interpolate(self, v, hint.last as usize);
        }
        for candidate in [
            hint.last,
            hint.last + hint.direction,
            hint.last - hint.direction,
        ] {
            if self.check_segment(v, candidate, key) {
                hint.update(candidate);
                return interpolate(self, v, candidate as usize);
            }
        }
        let left = find_segment_binary(n, |i| v - key(&self.samples[i]));
        hint.update(left as isize);
        interpolate(self, v, left)
    }

    /// The `x` at an arc length, also beyond the samples.
    pub fn arc_len_to_x(&self, arc_len: f64, hint: &mut SegmentHint) -> f64 {
        match self.samples.len() {
            0 => 0.0,
            1 => self.samples[0].0,
            _ => self.lookup(arc_len, hint, |s| s.1, Self::interpolate_arc_len),
        }
    }

    /// The arc length at an `x`, also beyond the samples.
    pub fn x_to_arc_len(&self, x: f64, hint: &mut SegmentHint) -> f64 {
        match self.samples.len() {
            0 => 0.0,
            1 => self.samples[0].1,
            _ => self.lookup(x, hint, |s| s.0, Self::interpolate_x),
        }
    }
}

/// `PolylineIntersector`: where a line crosses a polyline (extended at its ends).
#[derive(Clone, Debug)]
pub struct PolylineIntersector {
    polyline: Vec<V2>,
}

impl PolylineIntersector {
    /// `None` for a polyline of fewer than 2 points.
    pub fn new(polyline: &[V2]) -> Option<Self> {
        (polyline.len() >= 2).then(|| Self {
            polyline: polyline.to_vec(),
        })
    }

    fn num_segments(&self) -> isize {
        self.polyline.len() as isize - 1
    }

    pub fn intersect(&self, line: &Line, hint: &mut SegmentHint) -> V2 {
        let normal = line.normal_vector();
        for candidate in [
            hint.last,
            hint.last + hint.direction,
            hint.last - hint.direction,
        ] {
            if self.intersects_segment(&normal, candidate) {
                hint.update(candidate);
                return self.intersect_with_segment(line, candidate as usize);
            }
        }
        if let Some(p) = self.try_intersecting_outside(line, hint) {
            return p;
        }
        let origin = normal.p1;
        let nv = normal.vector();
        let left = find_segment_binary(self.polyline.len(), |i| nv.dot(self.polyline[i] - origin));
        hint.update(left as isize);
        self.intersect_with_segment(line, left)
    }

    fn intersects_segment(&self, normal: &Line, segment: isize) -> bool {
        if segment < 0 || segment >= self.num_segments() {
            return false;
        }
        let s = segment as usize;
        let v1 = normal.vector();
        let v2 = self.polyline[s] - normal.p1;
        let v3 = self.polyline[s + 1] - normal.p1;
        v1.dot(v2) * v1.dot(v3) <= 0.0
    }

    fn intersect_with_segment(&self, line: &Line, segment: usize) -> V2 {
        let seg = Line::new(self.polyline[segment], self.polyline[segment + 1]);
        line.intersection(&seg).unwrap_or_else(|| seg.point_at(0.5))
    }

    fn try_intersecting_outside(&self, line: &Line, hint: &mut SegmentHint) -> Option<V2> {
        let normal = line.normal_vector();
        let origin = normal.p1;
        let nv = normal.vector();
        let front = *self.polyline.first().unwrap();
        let back = *self.polyline.last().unwrap();
        let front_dot = nv.dot(front - origin);
        let back_dot = nv.dot(back - origin);
        if front_dot * back_dot <= 0.0 {
            return None;
        }
        let proj = LineProjector::new(line);
        if front_dot.abs() < back_dot.abs() {
            hint.update(-1);
            Some(proj.projection_point(front))
        } else {
            hint.update(self.num_segments());
            Some(proj.projection_point(back))
        }
    }
}

/// `sidesOfLine()`: positive when both points lie on the same side of the line, negative on
/// opposite sides, zero when one is on it.
pub fn sides_of_line(line: &Line, p1: V2, p2: V2) -> f64 {
    let v = line.vector();
    let normal = V2::new(v.y, -v.x);
    normal.dot(p1 - line.p1) * normal.dot(p2 - line.p1)
}

/// `lineIntersectionScalar()`: where two lines cross, as the scalars `(s1, s2)` along each
/// (`line.point_at(s)`); `None` for nearly parallel lines.
pub fn line_intersection_scalar(line1: &Line, line2: &Line) -> Option<(f64, f64)> {
    let p1 = line1.p1;
    let p2 = line2.p1;
    let v1 = line1.vector();
    let v2 = line2.vector();
    let det = v2.x * v1.y - v1.x * v2.y;
    if !det.is_finite() || !(det.abs() > f64::EPSILON * v1.norm() * v2.norm()) {
        return None;
    }
    let b = p2 - p1;
    let s1 = (v2.x * b.y - b.x * v2.y) / det;
    let s2 = (v1.x * b.y - b.x * v1.y) / det;
    (s1.is_finite() && s2.is_finite()).then_some((s1, s2))
}

/// `lineBoundedByRect()`: the part of the (infinite) line inside the rectangle from `(l, t)` to
/// `(r, b)`, or `None` when it misses it.
pub fn line_bounded_by_rect(line: &Line, l: f64, t: f64, r: f64, b: f64) -> Option<Line> {
    let sides = [
        Line::new(V2::new(l, t), V2::new(r, t)),
        Line::new(V2::new(l, b), V2::new(r, b)),
        Line::new(V2::new(l, t), V2::new(l, b)),
        Line::new(V2::new(r, t), V2::new(r, b)),
    ];
    let mut max = f64::MIN;
    let mut min = f64::MAX;
    for side in &sides {
        let Some((s1, s2)) = line_intersection_scalar(side, line) else {
            continue;
        };
        const TOLERANCE: f64 = 1e-9;
        if !(-TOLERANCE..=1.0 + TOLERANCE).contains(&s1) {
            continue;
        }
        max = max.max(s2);
        min = min.min(s2);
    }
    (max > min).then(|| Line::new(line.point_at(min), line.point_at(max)))
}

/// `QPointF::toPoint()`: rounds half away from zero.
pub fn round_point(p: V2) -> (i64, i64) {
    (p.x.round() as i64, p.y.round() as i64)
}

/// `GridLineTraverser`: the pixels along a line, one per column or row, whichever are more.
pub struct GridLineTraverser {
    line: Line,
    box_min: (i64, i64),
    box_max: (i64, i64),
    dt: f64,
    total: i64,
    done: i64,
}

impl GridLineTraverser {
    pub fn new(line: &Line) -> Self {
        let p1 = round_point(line.p1);
        let p2 = round_point(line.p2);
        let h_spans = (p1.0 - p2.0).abs();
        let v_spans = (p1.1 - p2.1).abs();
        let at = |p: (i64, i64), d: (i64, i64)| {
            let q = V2::new(p.0 as f64, p.1 as f64);
            line_intersection_scalar(line, &Line::new(q, q + V2::new(d.0 as f64, d.1 as f64)))
                .map_or(0.0, |s| s.0)
        };
        let (spans, s1, s2) = if h_spans > v_spans {
            (h_spans, at(p1, (0, 1)), at(p2, (0, 1)))
        } else {
            (v_spans, at(p1, (1, 0)), at(p2, (1, 0)))
        };
        Self {
            line: Line::new(line.point_at(s1), line.point_at(s2)),
            box_min: (p1.0.min(p2.0), p1.1.min(p2.1)),
            box_max: (p1.0.max(p2.0), p1.1.max(p2.1)),
            dt: if spans == 0 { 0.0 } else { 1.0 / spans as f64 },
            total: spans + 1,
            done: 0,
        }
    }
}

impl Iterator for GridLineTraverser {
    type Item = (i64, i64);

    fn next(&mut self) -> Option<(i64, i64)> {
        if self.done >= self.total {
            return None;
        }
        let p = round_point(self.line.point_at(self.done as f64 * self.dt));
        self.done += 1;
        Some((
            p.0.clamp(self.box_min.0, self.box_max.0),
            p.1.clamp(self.box_min.1, self.box_max.1),
        ))
    }
}

/// `calcAvgUnitVector()`: the average direction of two lines, each counted as a unit vector.
pub fn avg_unit_vector(l1: &Line, l2: &Line) -> V2 {
    let unit = |l: &Line| {
        let v = l.vector();
        let len = v.norm();
        (len > 1e-12).then(|| v / len)
    };
    match (unit(l1), unit(l2)) {
        (None, None) => V2::new(0.0, 1.0),
        (None, Some(v)) | (Some(v), None) => v,
        (Some(v1), Some(v2)) => {
            let sum = v1 + v2;
            let len = sum.norm();
            if len <= 1e-12 { v1.normal() } else { sum / len }
        }
    }
}

/// A small deterministic random number generator (xorshift64*), for the repeatable RANSAC of the
/// tracing.
pub struct Prng(u64);

impl Prng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x9e37_79b9_7f4a_7c15)
    }

    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        (x.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_point_homography_maps_the_corners() {
        let pairs = [
            (V2::new(0.0, 0.0), V2::new(10.0, 20.0)),
            (V2::new(1.0, 0.0), V2::new(110.0, 25.0)),
            (V2::new(0.0, 1.0), V2::new(5.0, 220.0)),
            (V2::new(1.0, 1.0), V2::new(120.0, 210.0)),
        ];
        let h = Homography2::from_four_points(&pairs).unwrap();
        let inv = h.inverse().unwrap();
        for (from, to) in pairs {
            assert!((h.map(from) - to).norm() < 1e-9);
            assert!((inv.map(to) - from).norm() < 1e-9);
        }
        // Three points on a line make no homography.
        let degenerate = [
            (V2::new(0.0, 0.0), V2::new(0.0, 0.0)),
            (V2::new(1.0, 0.0), V2::new(1.0, 0.0)),
            (V2::new(0.0, 1.0), V2::new(2.0, 0.0)),
            (V2::new(1.0, 1.0), V2::new(3.0, 0.0)),
        ];
        assert!(Homography2::from_four_points(&degenerate).is_err());
    }

    #[test]
    fn three_point_homography_maps_the_points() {
        let pairs = [(0.0, 3.0), (1.0, 7.0), (0.3, 4.0)];
        let h = Homography1::from_three_points(&pairs).unwrap();
        for (from, to) in pairs {
            assert!((h.map(from) - to).abs() < 1e-9);
        }
        let nan = Homography1::from_three_points(&[(0.0, f64::NAN), (1.0, 1.0), (2.0, 2.0)]);
        assert!(nan.unwrap().map(0.5).is_nan());
    }

    #[test]
    fn arc_lengths_both_ways() {
        let mut m = ArcLengthMapper::default();
        m.add_sample(0.0, 0.0);
        m.add_sample(3.0, 4.0);
        m.add_sample(6.0, 4.0);
        m.add_sample(5.0, 1.0); // not to the right: ignored
        assert_eq!(m.total_arc_length(), 8.0);
        let mut hint = SegmentHint::default();
        assert!((m.x_to_arc_len(1.5, &mut hint) - 2.5).abs() < 1e-12);
        assert!((m.x_to_arc_len(4.5, &mut hint) - 6.5).abs() < 1e-12);
        assert!((m.arc_len_to_x(6.5, &mut hint) - 4.5).abs() < 1e-12);
        assert!((m.arc_len_to_x(-5.0, &mut hint) + 3.0).abs() < 1e-12);
        m.normalize_range(1.0);
        assert!((m.x_to_arc_len(6.0, &mut hint) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_line_crosses_a_polyline() {
        let poly = [V2::new(0.0, 0.0), V2::new(10.0, 2.0), V2::new(20.0, 0.0)];
        let ix = PolylineIntersector::new(&poly).unwrap();
        let mut hint = SegmentHint::default();
        for x in [0.0, 5.0, 10.0, 15.0, 20.0] {
            let line = Line::new(V2::new(x, -5.0), V2::new(x, 5.0));
            let p = ix.intersect(&line, &mut hint);
            let expected = if x <= 10.0 { x / 5.0 } else { (20.0 - x) / 5.0 };
            assert!((p - V2::new(x, expected)).norm() < 1e-9, "{x}: {p:?}");
        }
        // Beyond the ends: the projection of the nearer end on the line.
        let line = Line::new(V2::new(30.0, -5.0), V2::new(30.0, 5.0));
        assert!((ix.intersect(&line, &mut hint) - V2::new(30.0, 0.0)).norm() < 1e-9);
    }

    #[test]
    fn lines_and_rectangles() {
        let line = Line::new(V2::new(-10.0, 5.0), V2::new(30.0, 5.0));
        let clipped = line_bounded_by_rect(&line, 0.0, 0.0, 19.0, 9.0).unwrap();
        assert!((clipped.p1 - V2::new(0.0, 5.0)).norm() < 1e-9);
        assert!((clipped.p2 - V2::new(19.0, 5.0)).norm() < 1e-9);
        let outside = Line::new(V2::new(0.0, 20.0), V2::new(10.0, 20.0));
        assert!(line_bounded_by_rect(&outside, 0.0, 0.0, 19.0, 9.0).is_none());
        let diag = Line::new(V2::new(0.0, 0.0), V2::new(4.0, 2.0));
        let pts: Vec<_> = GridLineTraverser::new(&diag).collect();
        assert_eq!(pts, vec![(0, 0), (1, 1), (2, 1), (3, 2), (4, 2)]);
        let vertical = Line::new(V2::new(0.0, 0.0), V2::new(0.0, 1.0));
        assert!(sides_of_line(&vertical, V2::new(1.0, 0.0), V2::new(2.0, 5.0)) > 0.0);
        assert!(sides_of_line(&vertical, V2::new(1.0, 0.0), V2::new(-2.0, 5.0)) < 0.0);
        let avg = avg_unit_vector(&vertical, &Line::new(V2::ZERO, V2::new(0.0, 10.0)));
        assert!((avg - V2::new(0.0, 1.0)).norm() < 1e-12);
    }

    #[test]
    fn solving_needs_a_full_rank() {
        let x = solve(vec![2.0, 1.0, 1.0, 3.0], vec![3.0, 5.0], 2).unwrap();
        assert!((x[0] - 0.8).abs() < 1e-12 && (x[1] - 1.4).abs() < 1e-12);
        assert!(solve(vec![1.0, 2.0, 2.0, 4.0], vec![1.0, 2.0], 2).is_err());
        assert!(solve(vec![f64::NAN, 0.0, 0.0, 1.0], vec![1.0, 2.0], 2).is_err());
    }
}

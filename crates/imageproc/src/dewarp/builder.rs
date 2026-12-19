//! `DistortionModelBuilder`: builds the model of a curved page from its traced lines and the
//! bounds of its text. Each line, trimmed to the bounds, gets a smooth curve from bound to bound;
//! the model is the pair of curves (among the top and bottom ones, and some at random) under
//! which all lines come out the straightest.
//!
//! The original fits an X-spline to each line with its own optimizer (`spfit`, constrained to end
//! on the bounds). Here each line gets a cubic B-spline of seven control points, fit by least
//! squares in the frame of its chord with a little smoothing, extended to where it meets the
//! bounds.

use super::geom::{Line, LineProjector, Prng, V2, sides_of_line, solve};
use super::model::{Curve, DistortionModel};
use super::surface::CylindricalSurfaceDewarper;

pub struct ModelBuilder {
    down: V2,
    right: V2,
    bound1: Line,
    bound2: Line,
    /// Left to right in terms of content.
    ltr: Vec<Vec<V2>>,
}

struct TracedCurve {
    trimmed: Vec<V2>,
    extended: Vec<V2>,
    /// Lesser values for upper curves.
    order: f64,
}

impl ModelBuilder {
    /// `down` points down the content; it can't be zero.
    pub fn new(down: V2) -> Self {
        Self {
            down,
            right: V2::new(down.y, -down.x),
            bound1: Line::default(),
            bound2: Line::default(),
            ltr: Vec::new(),
        }
    }

    /// The bounds of the text: lines, which one is left does not matter.
    pub fn set_vertical_bounds(&mut self, b1: Line, b2: Line) {
        self.bound1 = b1;
        self.bound2 = b2;
    }

    pub fn vertical_bounds(&self) -> (Line, Line) {
        (self.bound1, self.bound2)
    }

    /// A line of text, to become straight and horizontal.
    pub fn add_horizontal_curve(&mut self, polyline: &[V2]) {
        if polyline.len() < 2 {
            return;
        }
        if (*polyline.last().unwrap() - polyline[0]).dot(self.right) > 0.0 {
            self.ltr.push(polyline.to_vec());
        } else {
            self.ltr.push(polyline.iter().rev().copied().collect());
        }
    }

    /// Maps everything by the affine transformation `f`.
    pub fn transform(&mut self, f: impl Fn(V2) -> V2) {
        let origin = f(V2::ZERO);
        self.down = f(self.down) - origin;
        self.right = f(self.right) - origin;
        self.bound1 = Line::new(f(self.bound1.p1), f(self.bound1.p2));
        self.bound2 = Line::new(f(self.bound2.p1), f(self.bound2.p2));
        for p in &mut self.ltr {
            for q in p.iter_mut() {
                *q = f(*q);
            }
        }
    }

    /// The model, possibly invalid.
    pub fn try_build_model(&self) -> DistortionModel {
        if self.ltr.len() < 2
            || self.bound1.p1 == self.bound1.p2
            || self.bound2.p1 == self.bound2.p2
        {
            return DistortionModel::default();
        }
        let mut curves: Vec<TracedCurve> = self
            .ltr
            .iter()
            .filter_map(|p| self.polyline_to_curve(p))
            .collect();
        let n = curves.len();
        if n == 0 {
            return DistortionModel::default();
        }
        curves.sort_by(|a, b| a.order.total_cmp(&b.order));
        let mut best: Option<(usize, usize, f64)> = None;
        let mut assess = |i: usize, j: usize| {
            if let Some(err) = model_error(&curves, i, j)
                && best.is_none_or(|b| err < b.2)
            {
                best = Some((i, j, err));
            }
        };
        for i in 0..n.min(3) {
            for j in n.saturating_sub(3)..n {
                if i < j {
                    assess(i, j);
                }
            }
        }
        let mut prng = Prng::new(0);
        for _ in 0..10 {
            let mut i = prng.next_u32() as usize % n;
            let mut j = prng.next_u32() as usize % n;
            if i > j {
                std::mem::swap(&mut i, &mut j);
            }
            if i < j {
                assess(i, j);
            }
        }
        match best {
            Some((i, j, _)) => DistortionModel::new(
                Curve::new(curves[i].extended.clone()),
                Curve::new(curves[j].extended.clone()),
            ),
            None => DistortionModel::default(),
        }
    }

    fn polyline_to_curve(&self, polyline: &[V2]) -> Option<TracedCurve> {
        let bounds = self.front_back_bounds(polyline);
        let trimmed = maybe_trim_polyline(polyline, &bounds);
        let extended = fit_extended_curve(&trimmed, &bounds)?;
        Some(TracedCurve {
            order: centroid(polyline).dot(self.down),
            trimmed,
            extended,
        })
    }

    /// The bounds ordered as the polyline: the first one at its front.
    fn front_back_bounds(&self, polyline: &[V2]) -> (Line, Line) {
        let p1 = LineProjector::new(&self.bound1);
        let p2 = LineProjector::new(&self.bound2);
        let (f, b) = (polyline[0], *polyline.last().unwrap());
        if p1.projection_dist(f) + p2.projection_dist(b)
            < p1.projection_dist(b) + p2.projection_dist(f)
        {
            (self.bound1, self.bound2)
        } else {
            (self.bound2, self.bound1)
        }
    }
}

/// How far from straight all curves come out under the model of curves `i` and `j`: the mean
/// distance of their points from their mean height, in dewarped coordinates. `None` for a model
/// that can't be.
fn model_error(curves: &[TracedCurve], i: usize, j: usize) -> Option<f64> {
    let model = DistortionModel::new(
        Curve::new(curves[i].extended.clone()),
        Curve::new(curves[j].extended.clone()),
    );
    if !model.is_valid() {
        return None;
    }
    let dewarper =
        CylindricalSurfaceDewarper::new(&curves[i].extended, &curves[j].extended, 2.0).ok()?;
    let mut error = 0.0;
    for c in curves {
        if c.trimmed.is_empty() {
            continue;
        }
        let ys = c
            .trimmed
            .iter()
            .map(|&p| dewarper.map_to_dewarped_space(p).map(|q| q.y))
            .collect::<Result<Vec<_>, _>>()
            .ok()?;
        let mean = ys.iter().sum::<f64>() / ys.len() as f64;
        error += ys.iter().map(|y| (y - mean).abs()).sum::<f64>() / ys.len() as f64;
    }
    error.is_finite().then_some(error)
}

/// The middle of a polyline, each segment weighted by its length.
fn centroid(polyline: &[V2]) -> V2 {
    match polyline.len() {
        0 => return V2::ZERO,
        1 => return polyline[0],
        _ => {}
    }
    let mut accum = V2::ZERO;
    let mut total = 0.0;
    for w in polyline.windows(2) {
        let len = (w[1] - w[0]).norm();
        accum += (w[0] + w[1]) * 0.5 * len;
        total += len;
    }
    if total < 1e-6 {
        polyline[0]
    } else {
        accum / total
    }
}

fn maybe_trim_polyline(polyline: &[V2], bounds: &(Line, Line)) -> Vec<V2> {
    let mut p: std::collections::VecDeque<V2> = polyline.iter().copied().collect();
    // Front.
    if sides_of_line(&bounds.0, p[0], *p.back().unwrap()) < 0.0 {
        while p.len() > 2 && sides_of_line(&bounds.0, p[0], p[1]) > 0.0 {
            p.pop_front();
        }
        if let Some(x) = bounds.0.intersection(&Line::new(p[0], p[1])) {
            p[0] = x;
        }
    }
    // Back.
    if sides_of_line(&bounds.1, p[0], *p.back().unwrap()) < 0.0 {
        while p.len() > 2 && sides_of_line(&bounds.1, p[p.len() - 2], *p.back().unwrap()) > 0.0 {
            p.pop_back();
        }
        let n = p.len();
        if let Some(x) = bounds.1.intersection(&Line::new(p[n - 2], p[n - 1])) {
            p[n - 1] = x;
        }
    }
    p.into_iter().collect()
}

const CONTROL_POINTS: usize = 7;
const DEGREE: usize = 3;

/// A clamped cubic B-spline over `[a, b]` with uniform inner knots: the value of each of its
/// basis functions at `s`, the function extended along the end tangents outside `[a, b]`.
struct Spline {
    a: f64,
    b: f64,
    knots: Vec<f64>,
}

impl Spline {
    fn new(a: f64, b: f64) -> Self {
        let spans = CONTROL_POINTS - DEGREE;
        let mut knots = vec![a; DEGREE + 1];
        for i in 1..spans {
            knots.push(a + (b - a) * i as f64 / spans as f64);
        }
        knots.extend(std::iter::repeat_n(b, DEGREE + 1));
        Self { a, b, knots }
    }

    /// The basis functions at `s` in `[a, b]` (Cox-de Boor).
    fn basis_inside(&self, s: f64) -> [f64; CONTROL_POINTS] {
        let k = &self.knots;
        let s = s.clamp(self.a, self.b);
        // The span: the last knot interval [k[i], k[i + 1]) with k[i] <= s, the last one closed.
        let mut span = DEGREE;
        while span + 1 < CONTROL_POINTS && s >= k[span + 1] {
            span += 1;
        }
        let mut n = [0.0f64; DEGREE + 1];
        n[0] = 1.0;
        let mut left = [0.0f64; DEGREE + 1];
        let mut right = [0.0f64; DEGREE + 1];
        for j in 1..=DEGREE {
            left[j] = s - k[span + 1 - j];
            right[j] = k[span + j] - s;
            let mut saved = 0.0;
            for r in 0..j {
                let denom = right[r + 1] + left[j - r];
                let temp = if denom != 0.0 { n[r] / denom } else { 0.0 };
                n[r] = saved + right[r + 1] * temp;
                saved = left[j - r] * temp;
            }
            n[j] = saved;
        }
        let mut out = [0.0; CONTROL_POINTS];
        for (j, v) in n.iter().enumerate() {
            out[span - DEGREE + j] = *v;
        }
        out
    }

    /// The basis at `s`, outside `[a, b]` the linear extension from the nearer end (value plus
    /// derivative times the distance).
    fn basis(&self, s: f64) -> [f64; CONTROL_POINTS] {
        if (self.a..=self.b).contains(&s) {
            return self.basis_inside(s);
        }
        let end = if s < self.a { self.a } else { self.b };
        let h = (self.b - self.a) * 1e-6;
        let inner = if s < self.a { end + h } else { end - h };
        let at_end = self.basis_inside(end);
        let near = self.basis_inside(inner);
        let mut out = [0.0; CONTROL_POINTS];
        for i in 0..CONTROL_POINTS {
            let slope = (at_end[i] - near[i]) / (end - inner);
            out[i] = at_end[i] + slope * (s - end);
        }
        out
    }

    fn eval(&self, coefs: &[f64], s: f64) -> f64 {
        self.basis(s).iter().zip(coefs).map(|(b, c)| b * c).sum()
    }
}

/// Least squares with a little smoothing: the control values of the spline over `[a, b]` that
/// follow the samples `(s, t)`.
fn fit_spline(samples: &[(f64, f64)], a: f64, b: f64) -> Option<(Spline, Vec<f64>)> {
    let spline = Spline::new(a, b);
    let n = CONTROL_POINTS;
    let mut ata = vec![0.0; n * n];
    let mut atb = vec![0.0; n];
    for &(s, t) in samples {
        let basis = spline.basis(s);
        for i in 0..n {
            if basis[i] == 0.0 {
                continue;
            }
            atb[i] += basis[i] * t;
            for j in 0..n {
                ata[i * n + j] += basis[i] * basis[j];
            }
        }
    }
    // A little of the second differences of the control values, which keeps the parts without
    // samples straight.
    let lambda = 1e-6 * samples.len() as f64 / n as f64;
    for k in 1..n - 1 {
        let d = [(k - 1, 1.0), (k, -2.0), (k + 1, 1.0)];
        for &(i, ci) in &d {
            for &(j, cj) in &d {
                ata[i * n + j] += lambda * ci * cj;
            }
        }
    }
    let coefs = solve(ata, atb, n).ok()?;
    Some((spline, coefs))
}

/// Where the curve `s -> (s, t(s))` of the frame meets `bound`, starting the search at `s0`.
fn crossing(
    bound: &Line,
    to_img: &impl Fn(f64, f64) -> V2,
    t: &impl Fn(f64) -> f64,
    s0: f64,
) -> Option<f64> {
    let v = bound.vector();
    let g = |s: f64| v.cross(to_img(s, t(s)) - bound.p1);
    let mut s = s0;
    for _ in 0..20 {
        let h = 0.5;
        let gs = g(s);
        let d = (g(s + h) - g(s - h)) / (2.0 * h);
        if !(d.abs() > 1e-12) {
            return None;
        }
        let next = s - gs / d;
        if !next.is_finite() {
            return None;
        }
        if (next - s).abs() < 1e-3 {
            return Some(next);
        }
        s = next;
    }
    (g(s).abs() < 1e-3 * v.norm()).then_some(s)
}

/// `fitExtendedSpline()`: a smooth curve along the trimmed polyline, from the front bound to the
/// back one, as a polyline; `None` for a line that can't be.
fn fit_extended_curve(polyline: &[V2], bounds: &(Line, Line)) -> Option<Vec<V2>> {
    let (front, back) = (polyline[0], *polyline.last().unwrap());
    let chord = back - front;
    let len = chord.norm();
    if !(len > 1.0) {
        return None;
    }
    let u = chord / len;
    let nrm = u.normal();
    let to_frame = |p: V2| ((p - front).dot(u), (p - front).dot(nrm));
    let to_img = |s: f64, t: f64| front + u * s + nrm * t;
    // Samples at most 10 pixels apart.
    let mut samples = Vec::new();
    for w in polyline.windows(2) {
        let steps = ((w[1] - w[0]).norm() / 10.0).ceil().max(1.0) as usize;
        for k in 0..steps {
            samples.push(to_frame(w[0] + (w[1] - w[0]) * (k as f64 / steps as f64)));
        }
    }
    samples.push(to_frame(back));
    let chord_line = Line::new(front, back);
    let chord_at = |bound: &Line| chord_line.intersection(bound).map(|p| to_frame(p).0);
    let mut a = chord_at(&bounds.0).unwrap_or(0.0);
    let mut b = chord_at(&bounds.1).unwrap_or(len);
    let data_min = samples.iter().map(|s| s.0).fold(f64::MAX, f64::min);
    let data_max = samples.iter().map(|s| s.0).fold(f64::MIN, f64::max);
    let mut fitted = None;
    for _ in 0..3 {
        if !(b - a > 1.0) {
            return None;
        }
        let (spline, coefs) = fit_spline(&samples, a.min(data_min), b.max(data_max))?;
        let t = |s: f64| spline.eval(&coefs, s);
        let new_a = crossing(&bounds.0, &to_img, &t, a)?;
        let new_b = crossing(&bounds.1, &to_img, &t, b)?;
        let settled = (new_a - a).abs() < 0.5 && (new_b - b).abs() < 0.5;
        a = new_a;
        b = new_b;
        fitted = Some((spline, coefs));
        if settled {
            break;
        }
    }
    let (spline, coefs) = fitted?;
    if !(b - a > 1.0) {
        return None;
    }
    let steps = ((b - a) / 10.0).ceil().clamp(16.0, 200.0) as usize;
    let curve: Vec<V2> = (0..=steps)
        .map(|k| {
            let s = a + (b - a) * k as f64 / steps as f64;
            to_img(s, spline.eval(&coefs, s))
        })
        .collect();
    curve.iter().all(|p| p.is_finite()).then_some(curve)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splines_follow_cubics() {
        let samples: Vec<(f64, f64)> = (0..=100)
            .map(|i| {
                let s = i as f64 * 10.0;
                (s, 2e-7 * s * s * s - 1e-3 * s * s + 0.3 * s + 5.0)
            })
            .collect();
        let (spline, coefs) = fit_spline(&samples, 0.0, 1000.0).unwrap();
        for &(s, t) in &samples {
            assert!(
                (spline.eval(&coefs, s) - t).abs() < 0.05,
                "{s}: {}",
                spline.eval(&coefs, s) - t
            );
        }
        // The basis sums to 1 inside and the extension is linear.
        let sum: f64 = spline.basis(437.0).iter().sum();
        assert!((sum - 1.0).abs() < 1e-12);
        let (e1, e2, e3) = (
            spline.eval(&coefs, 1100.0),
            spline.eval(&coefs, 1200.0),
            spline.eval(&coefs, 1300.0),
        );
        assert!((e3 - e2 - (e2 - e1)).abs() < 1e-6);
    }

    #[test]
    fn curves_reach_the_bounds() {
        // A sagging line from x = 120 to 880 between bounds at x = 100 and x = 900.
        let line: Vec<V2> = (0..=38)
            .map(|i| {
                let x = 120.0 + i as f64 * 20.0;
                V2::new(x, 300.0 + 30.0 * ((x - 500.0) / 400.0).powi(2))
            })
            .collect();
        let left = Line::new(V2::new(100.0, 0.0), V2::new(100.0, 1000.0));
        let right = Line::new(V2::new(900.0, 0.0), V2::new(900.0, 1000.0));
        let curve = fit_extended_curve(&line, &(left, right)).unwrap();
        assert!((curve[0].x - 100.0).abs() < 1e-3, "{:?}", curve[0]);
        assert!((curve.last().unwrap().x - 900.0).abs() < 1e-3);
        for p in &curve {
            let expected = 300.0 + 30.0 * ((p.x - 500.0) / 400.0).powi(2);
            assert!((p.y - expected).abs() < 1.0, "{p:?} vs {expected}");
        }
    }

    #[test]
    fn a_model_of_bent_lines() {
        // Lines that bend towards the right edge, down at the top of the page and up at its
        // bottom, as on a scan near the spine of a book: line k of 10 is bent by c_k g(x), c_k
        // going evenly from 30 to -30.
        let g = |x: f64| ((x - 100.0) / 800.0).powi(3);
        let line_at = |base: f64, c: f64| -> Vec<V2> {
            (0..=38)
                .map(|i| {
                    let x = 120.0 + i as f64 * 20.0;
                    V2::new(x, base + c * g(x))
                })
                .collect()
        };
        let mut builder = ModelBuilder::new(V2::new(0.0, 1.0));
        builder.set_vertical_bounds(
            Line::new(V2::new(100.0, 0.0), V2::new(100.0, 1000.0)),
            Line::new(V2::new(900.0, 0.0), V2::new(900.0, 1000.0)),
        );
        for k in 0..10 {
            let tau = k as f64 / 9.0;
            let line = line_at(100.0 + 720.0 * tau, 30.0 * (1.0 - 2.0 * tau));
            // Lines from right to left are turned around.
            if k % 2 == 0 {
                builder.add_horizontal_curve(&line);
            } else {
                builder.add_horizontal_curve(&line.iter().rev().copied().collect::<Vec<_>>());
            }
        }
        let model = builder.try_build_model();
        assert!(model.is_valid());
        assert!(
            (model.top.polyline[0].x - 100.0).abs() < 1e-3,
            "{:?}",
            model.top.polyline[0]
        );
        assert!((model.top.polyline.last().unwrap().x - 900.0).abs() < 1e-3);
        // Under it, a line in between comes out straight.
        let d = CylindricalSurfaceDewarper::new(&model.top.polyline, &model.bottom.polyline, 2.0)
            .unwrap();
        let tau = 0.3;
        let between = line_at(100.0 + 720.0 * tau, 30.0 * (1.0 - 2.0 * tau));
        let ys: Vec<f64> = between
            .iter()
            .map(|&p| d.map_to_dewarped_space(p).unwrap().y)
            .collect();
        let spread = ys.iter().cloned().fold(f64::MIN, f64::max)
            - ys.iter().cloned().fold(f64::MAX, f64::min);
        assert!(spread < 0.002, "{ys:?}");
    }
}

//! `DistortionModel`: the top and the bottom curves of the text of a page, which the dewarping
//! straightens (`Curve` here is just the polyline).

use super::geom::V2;
use super::surface::CylindricalSurfaceDewarper;
use crate::geom::{Affine2, RectF};

/// A curve of the model, from left to right.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Curve {
    pub polyline: Vec<V2>,
}

impl Curve {
    pub fn new(polyline: Vec<V2>) -> Self {
        Self { polyline }
    }

    /// At least two points, the ends apart, all finite.
    pub fn is_valid(&self) -> bool {
        self.polyline.len() > 1
            && self.polyline.first() != self.polyline.last()
            && self.polyline.iter().all(|p| p.is_finite())
    }

    pub fn mapped(&self, f: impl Fn(V2) -> V2) -> Curve {
        Curve::new(self.polyline.iter().map(|&p| f(p)).collect())
    }

    /// The smooth curve through the points `points` (a Catmull-Rom spline, as a polyline of
    /// 16 segments between two of them): the curves of a page set by hand, which pass through
    /// the points dragged.
    pub fn through(points: &[V2]) -> Curve {
        const STEPS: usize = 16;
        let n = points.len();
        if n < 3 {
            return Curve::new(points.to_vec());
        }
        let at = |i: isize| {
            if i < 0 {
                points[0] * 2.0 - points[1]
            } else if i as usize >= n {
                points[n - 1] * 2.0 - points[n - 2]
            } else {
                points[i as usize]
            }
        };
        let mut out = Vec::with_capacity((n - 1) * STEPS + 1);
        for i in 0..n - 1 {
            let (p0, p1, p2, p3) = (
                at(i as isize - 1),
                at(i as isize),
                at(i as isize + 1),
                at(i as isize + 2),
            );
            for k in 0..STEPS {
                let t = k as f64 / STEPS as f64;
                let (t2, t3) = (t * t, t * t * t);
                out.push(
                    (p1 * 2.0
                        + (p2 - p0) * t
                        + (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * t2
                        + (p1 * 3.0 - p0 - p2 * 3.0 + p3) * t3)
                        * 0.5,
                );
            }
        }
        out.push(points[n - 1]);
        Curve::new(out)
    }

    /// `n` points evenly spaced along the curve, from one end to the other: where to start
    /// setting the curve by hand.
    pub fn control_points(&self, n: usize) -> Vec<V2> {
        if self.polyline.len() < 2 || n < 2 {
            return self.polyline.clone();
        }
        (0..n)
            .map(|i| sample_polyline_by_fraction(&self.polyline, i as f64 / (n - 1) as f64))
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DistortionModel {
    pub top: Curve,
    pub bottom: Curve,
}

fn cross2d(o: V2, a: V2, b: V2) -> f64 {
    (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x)
}

fn point_on_bounding_box(p: V2, a: V2, b: V2, eps: f64) -> bool {
    p.x >= a.x.min(b.x) - eps
        && p.x <= a.x.max(b.x) + eps
        && p.y >= a.y.min(b.y) - eps
        && p.y <= a.y.max(b.y) + eps
}

fn segments_intersect(a1: V2, a2: V2, b1: V2, b2: V2) -> bool {
    let len_a = (a2 - a1).norm();
    let len_b = (b2 - b1).norm();
    let max_len = len_a.max(len_b);
    let pt_eps = 1e-9 * max_len;
    if a1.x.max(a2.x) + pt_eps < b1.x.min(b2.x)
        || b1.x.max(b2.x) + pt_eps < a1.x.min(a2.x)
        || a1.y.max(a2.y) + pt_eps < b1.y.min(b2.y)
        || b1.y.max(b2.y) + pt_eps < a1.y.min(a2.y)
    {
        return false;
    }
    let eps_a = 1e-9 * len_a * max_len + 1e-12;
    let eps_b = 1e-9 * len_b * max_len + 1e-12;
    let d1 = cross2d(a1, a2, b1);
    let d2 = cross2d(a1, a2, b2);
    let d3 = cross2d(b1, b2, a1);
    let d4 = cross2d(b1, b2, a2);
    if ((d1 > eps_a && d2 < -eps_a) || (d1 < -eps_a && d2 > eps_a))
        && ((d3 > eps_b && d4 < -eps_b) || (d3 < -eps_b && d4 > eps_b))
    {
        return true;
    }
    (d1.abs() <= eps_a && point_on_bounding_box(b1, a1, a2, pt_eps))
        || (d2.abs() <= eps_a && point_on_bounding_box(b2, a1, a2, pt_eps))
        || (d3.abs() <= eps_b && point_on_bounding_box(a1, b1, b2, pt_eps))
        || (d4.abs() <= eps_b && point_on_bounding_box(a2, b1, b2, pt_eps))
}

/// The point at the fraction `t` of the length of a polyline.
fn sample_polyline_by_fraction(poly: &[V2], t: f64) -> V2 {
    let mut cum = vec![0.0; poly.len()];
    for i in 1..poly.len() {
        cum[i] = cum[i - 1] + (poly[i] - poly[i - 1]).norm();
    }
    let total = *cum.last().unwrap();
    if !(total > 0.0) {
        return poly[0];
    }
    let target = t * total;
    for i in 1..poly.len() {
        if cum[i] >= target {
            let seg = cum[i] - cum[i - 1];
            if !(seg > 0.0) {
                return poly[i];
            }
            return poly[i - 1] + (poly[i] - poly[i - 1]) * ((target - cum[i - 1]) / seg);
        }
    }
    *poly.last().unwrap()
}

impl DistortionModel {
    pub fn new(top: Curve, bottom: Curve) -> Self {
        Self { top, bottom }
    }

    /// A model that changes nothing: the top and the bottom of `rect` (`setupTrivialDistortionModel`).
    pub fn flat(rect: &RectF) -> Self {
        Self::new(
            Curve::new(vec![V2::new(rect.x, rect.y), V2::new(rect.right(), rect.y)]),
            Curve::new(vec![
                V2::new(rect.x, rect.bottom()),
                V2::new(rect.right(), rect.bottom()),
            ]),
        )
    }

    /// Both curves valid, their ends a convex quadrilateral with no corner nearly straight, and
    /// the curves apart all along, on the sides of the quadrilateral they make.
    pub fn is_valid(&self) -> bool {
        if !self.top.is_valid() || !self.bottom.is_valid() {
            return false;
        }
        let top = &self.top.polyline;
        let bottom = &self.bottom.polyline;
        let poly = [
            top[0],
            *top.last().unwrap(),
            *bottom.last().unwrap(),
            bottom[0],
        ];
        let mut min_dot = f64::MAX;
        let mut max_dot = f64::MIN;
        for i in 0..4 {
            let cur = poly[i];
            let prev = poly[(i + 3) & 3];
            let next = poly[(i + 1) & 3];
            let prev_vec = cur - prev;
            let next_vec = next - cur;
            let len1 = prev_vec.norm();
            let len2 = next_vec.norm();
            if len1 < 1e-6 || len2 < 1e-6 {
                return false;
            }
            let dot = prev_vec.normal().dot(next_vec);
            if dot.abs() < 1e-4 * len1 * len2 {
                return false;
            }
            min_dot = min_dot.min(dot);
            max_dot = max_dot.max(dot);
        }
        if min_dot * max_dot <= 0.0 {
            return false;
        }
        for i in 1..top.len() {
            for j in 1..bottom.len() {
                if segments_intersect(top[i - 1], top[i], bottom[j - 1], bottom[j]) {
                    return false;
                }
            }
        }
        let chord = *top.last().unwrap() - top[0];
        let top_len = chord.norm();
        if top_len < 1e-6 {
            return false;
        }
        let quad_sign = if min_dot > 0.0 { 1.0 } else { -1.0 };
        let inward = chord.normal() * (quad_sign / top_len);
        let avg_height = 0.5 * ((poly[3] - poly[0]).norm() + (poly[2] - poly[1]).norm());
        (1..=9).all(|k| {
            let t = k as f64 / 10.0;
            let tp = sample_polyline_by_fraction(top, t);
            let bp = sample_polyline_by_fraction(bottom, t);
            (bp - tp).dot(inward) > 1e-4 * avg_height
        })
    }

    /// The bounding box of both curves mapped by `xform`.
    pub fn bounding_box(&self, xform: &Affine2) -> RectF {
        let pts: Vec<_> = self
            .top
            .polyline
            .iter()
            .chain(&self.bottom.polyline)
            .map(|&p| xform.map(p.into()))
            .collect();
        if pts.is_empty() {
            return RectF::default();
        }
        RectF::bounding(&pts)
    }

    /// `modelDomain()`: the rectangle of the output that the dewarped page fills: the bounding
    /// box of the curves in output coordinates, shrunk vertically about the middle of the content
    /// by the arc length of a directrix, so that the straightened lines, which grow longer, do not
    /// reach out of the content box. Empty for a model that cannot be.
    pub fn model_domain(
        &self,
        dewarper: &CylindricalSurfaceDewarper,
        to_output: &Affine2,
        output_content: &RectF,
    ) -> RectF {
        let mut domain = self.bounding_box(to_output);
        let arc_len = dewarper.directrix_arc_length();
        if !(arc_len > 0.0) || !arc_len.is_finite() {
            return RectF::default();
        }
        let vert_scale = 1.0 / arc_len;
        let origin_y = output_content.center().y;
        let new_upper = (origin_y - domain.y) * vert_scale;
        domain.h *= vert_scale;
        domain.y = origin_y - new_upper;
        domain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_curve_through_points_passes_through_them() {
        let pts = [
            V2::new(0.0, 10.0),
            V2::new(100.0, 0.0),
            V2::new(200.0, 5.0),
            V2::new(300.0, 30.0),
        ];
        let c = Curve::through(&pts);
        for p in pts {
            assert!(c.polyline.iter().any(|q| (*q - p).norm() < 1e-9), "{p:?}");
        }
        assert!(c.polyline.windows(2).all(|w| w[1].x > w[0].x));
        // Points of a straight line stay on it.
        let line = Curve::through(&[V2::new(0.0, 0.0), V2::new(50.0, 5.0), V2::new(100.0, 10.0)]);
        assert!(
            line.polyline
                .iter()
                .all(|p| (p.y - p.x / 10.0).abs() < 1e-9)
        );
        let back = line.control_points(3);
        assert!((back[1] - V2::new(50.0, 5.0)).norm() < 1e-9);
    }

    #[test]
    fn validity() {
        let flat = DistortionModel::flat(&RectF::new(10.0, 20.0, 300.0, 400.0));
        assert!(flat.is_valid());
        // A top curve from right to left makes a bow tie, not a quadrilateral.
        let mut reversed = flat.top.clone();
        reversed.polyline.reverse();
        assert!(!DistortionModel::new(reversed, flat.bottom.clone()).is_valid());
        // Crossing curves.
        let crossing = DistortionModel::new(
            Curve::new(vec![
                V2::new(0.0, 0.0),
                V2::new(50.0, 300.0),
                V2::new(100.0, 0.0),
            ]),
            Curve::new(vec![V2::new(0.0, 200.0), V2::new(100.0, 200.0)]),
        );
        assert!(!crossing.is_valid());
        let empty = DistortionModel::default();
        assert!(!empty.is_valid());
        let nan = DistortionModel::new(
            Curve::new(vec![V2::new(0.0, f64::NAN), V2::new(1.0, 0.0)]),
            flat.bottom.clone(),
        );
        assert!(!nan.is_valid());
    }

    #[test]
    fn the_domain_of_a_flat_model_is_its_rectangle() {
        let rect = RectF::new(10.0, 20.0, 300.0, 400.0);
        let m = DistortionModel::flat(&rect);
        let d = CylindricalSurfaceDewarper::new(&m.top.polyline, &m.bottom.polyline, 2.0).unwrap();
        let domain = m.model_domain(
            &d,
            &Affine2::scale(2.0, 2.0),
            &RectF::new(20.0, 40.0, 600.0, 800.0),
        );
        assert_eq!(domain, RectF::new(20.0, 40.0, 600.0, 800.0));
    }
}

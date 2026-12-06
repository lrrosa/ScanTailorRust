//! Small geometry types shared by the whole port (stand-ins for QRect/QRectF/QPointF/QLineF).

/// Integer rectangle: `x`, `y` is the top-left corner, `w`/`h` the size (like `QRect`, but with
/// an exclusive right/bottom edge).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self::new(left, top, right - left, bottom - top)
    }

    pub fn of_size(w: u32, h: u32) -> Self {
        Self::new(0, 0, w as i32, h as i32)
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            self.w as i64 * self.h as i64
        }
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        if r <= l || b <= t {
            Rect::default()
        } else {
            Rect::from_ltrb(l, t, r, b)
        }
    }

    pub fn unite(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect::from_ltrb(
            self.x.min(o.x),
            self.y.min(o.y),
            self.right().max(o.right()),
            self.bottom().max(o.bottom()),
        )
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn to_f(&self) -> RectF {
        RectF::new(self.x as f64, self.y as f64, self.w as f64, self.h as f64)
    }
}

/// Floating point rectangle (like `QRectF`).
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn from_ltrb(l: f64, t: f64, r: f64, b: f64) -> Self {
        Self::new(l, t, r - l, b - t)
    }

    pub fn right(&self) -> f64 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }

    pub fn center(&self) -> PointF {
        PointF::new(self.x + 0.5 * self.w, self.y + 0.5 * self.h)
    }

    pub fn is_empty(&self) -> bool {
        !(self.w > 0.0 && self.h > 0.0)
    }

    pub fn corners(&self) -> [PointF; 4] {
        [
            PointF::new(self.x, self.y),
            PointF::new(self.right(), self.y),
            PointF::new(self.right(), self.bottom()),
            PointF::new(self.x, self.bottom()),
        ]
    }

    pub fn intersect(&self, o: &RectF) -> RectF {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        if r <= l || b <= t {
            RectF::default()
        } else {
            RectF::from_ltrb(l, t, r, b)
        }
    }

    pub fn unite(&self, o: &RectF) -> RectF {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        RectF::from_ltrb(
            self.x.min(o.x),
            self.y.min(o.y),
            self.right().max(o.right()),
            self.bottom().max(o.bottom()),
        )
    }

    /// Smallest integer rectangle containing this one.
    pub fn to_rect_outer(&self) -> Rect {
        let l = self.x.floor() as i32;
        let t = self.y.floor() as i32;
        let r = self.right().ceil() as i32;
        let b = self.bottom().ceil() as i32;
        Rect::from_ltrb(l, t, r, b)
    }

    /// Rounded integer rectangle (like `QRectF::toRect()`).
    pub fn to_rect_rounded(&self) -> Rect {
        let l = self.x.round() as i32;
        let t = self.y.round() as i32;
        let r = self.right().round() as i32;
        let b = self.bottom().round() as i32;
        Rect::from_ltrb(l, t, r, b)
    }

    pub fn bounding(points: &[PointF]) -> RectF {
        let mut l = f64::INFINITY;
        let mut t = f64::INFINITY;
        let mut r = f64::NEG_INFINITY;
        let mut b = f64::NEG_INFINITY;
        for p in points {
            l = l.min(p.x);
            t = t.min(p.y);
            r = r.max(p.x);
            b = b.max(p.y);
        }
        if l > r {
            RectF::default()
        } else {
            RectF::from_ltrb(l, t, r, b)
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PointF {
    pub x: f64,
    pub y: f64,
}

impl PointF {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// A line segment, used for page split lines.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LineF {
    pub p1: PointF,
    pub p2: PointF,
}

impl LineF {
    pub const fn new(p1: PointF, p2: PointF) -> Self {
        Self { p1, p2 }
    }

    /// X coordinate of the (infinite) line at the given Y.
    pub fn x_at(&self, y: f64) -> f64 {
        let dy = self.p2.y - self.p1.y;
        if dy.abs() < 1e-12 {
            return 0.5 * (self.p1.x + self.p2.x);
        }
        self.p1.x + (y - self.p1.y) * (self.p2.x - self.p1.x) / dy
    }
}

/// 2D affine transform: `x' = a*x + b*y + c`, `y' = d*x + e*y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine2 {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Default for Affine2 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Affine2 {
    pub const IDENTITY: Affine2 = Affine2 {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 0.0,
        e: 1.0,
        f: 0.0,
    };

    pub fn translate(dx: f64, dy: f64) -> Self {
        Affine2 {
            c: dx,
            f: dy,
            ..Self::IDENTITY
        }
    }

    pub fn scale(sx: f64, sy: f64) -> Self {
        Affine2 {
            a: sx,
            e: sy,
            ..Self::IDENTITY
        }
    }

    /// Rotation by `degrees` in a y-down coordinate system (positive = clockwise on screen),
    /// matching `QTransform::rotate()`.
    pub fn rotate_deg(degrees: f64) -> Self {
        let r = degrees.to_radians();
        let (s, c) = r.sin_cos();
        Affine2 {
            a: c,
            b: -s,
            c: 0.0,
            d: s,
            e: c,
            f: 0.0,
        }
    }

    /// Rotation around a point.
    pub fn rotate_deg_around(degrees: f64, center: PointF) -> Self {
        Self::translate(center.x, center.y)
            .then_after(&Self::rotate_deg(degrees))
            .then_after(&Self::translate(-center.x, -center.y))
    }

    /// Returns `self ∘ other`, i.e. a transform that applies `other` first, then `self`.
    pub fn then_after(&self, other: &Affine2) -> Affine2 {
        let s = self;
        let o = other;
        Affine2 {
            a: s.a * o.a + s.b * o.d,
            b: s.a * o.b + s.b * o.e,
            c: s.a * o.c + s.b * o.f + s.c,
            d: s.d * o.a + s.e * o.d,
            e: s.d * o.b + s.e * o.e,
            f: s.d * o.c + s.e * o.f + s.f,
        }
    }

    /// Returns a transform that applies `self` first, then `next`.
    pub fn then(&self, next: &Affine2) -> Affine2 {
        next.then_after(self)
    }

    pub fn map(&self, p: PointF) -> PointF {
        PointF::new(
            self.a * p.x + self.b * p.y + self.c,
            self.d * p.x + self.e * p.y + self.f,
        )
    }

    pub fn map_rect_bounds(&self, r: &RectF) -> RectF {
        let pts = r.corners().map(|p| self.map(p));
        RectF::bounding(&pts)
    }

    pub fn determinant(&self) -> f64 {
        self.a * self.e - self.b * self.d
    }

    pub fn inverse(&self) -> Option<Affine2> {
        let det = self.determinant();
        if det.abs() < 1e-15 {
            return None;
        }
        let inv = 1.0 / det;
        let a = self.e * inv;
        let b = -self.b * inv;
        let d = -self.d * inv;
        let e = self.a * inv;
        Some(Affine2 {
            a,
            b,
            c: -(a * self.c + b * self.f),
            d,
            e,
            f: -(d * self.c + e * self.f),
        })
    }

    /// Lengths of the images of the unit X and Y vectors (local scale factors).
    pub fn axis_scales(&self) -> (f64, f64) {
        (
            (self.a * self.a + self.d * self.d).sqrt(),
            (self.b * self.b + self.e * self.e).sqrt(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affine_inverse_roundtrip() {
        let t = Affine2::translate(10.0, -3.0)
            .then_after(&Affine2::rotate_deg(13.0))
            .then_after(&Affine2::scale(2.0, 0.5));
        let inv = t.inverse().unwrap();
        let p = PointF::new(123.4, 56.7);
        let q = inv.map(t.map(p));
        assert!((p.x - q.x).abs() < 1e-9 && (p.y - q.y).abs() < 1e-9);
    }

    #[test]
    fn rotate_is_clockwise_on_screen() {
        // With y pointing down, rotating (1,0) by +90 degrees gives (0,1): clockwise on screen.
        let p = Affine2::rotate_deg(90.0).map(PointF::new(1.0, 0.0));
        assert!(p.x.abs() < 1e-12 && (p.y - 1.0).abs() < 1e-12);
    }
}

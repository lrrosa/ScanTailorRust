//! Marginal dewarping (`buildMarginalDistortionModel` and `movePointToMargin` of ScanTailor
//! Advanced): the curves of the model follow the edges of the paper, where a book scanned open
//! on a dark background curls up near the spine.
//!
//! Each curve starts as a side of the content box, with points on it near the spine; every point
//! then moves out towards the edge of the image, to where the paper starts: the first place,
//! coming from the edge of the image, with 16 light pixels in a row.

use super::geom::V2;
use super::model::{Curve, DistortionModel};
use crate::gray::GrayImage;

/// Points of a curve near the spine, besides its ends (`maxRedPoints`).
const SPINE_POINTS: usize = 5;
/// The side of the content box is cut in this many parts; the points near the spine are at
/// those next to its end.
const PARTS: usize = 29;
/// Light pixels in a row that make the edge of the paper.
const LIGHT_RUN: usize = 16;
/// Lighter than this is paper (`BinaryThreshold(64)`).
const PAPER: u8 = 64;

/// The model of a page from the edges of its paper in `gray` (the original image). `top` and
/// `bottom` are the top and the bottom sides of the content box, from left to right, and `up`
/// the direction up the page (all in original image pixels); the spine is on the right of the
/// page unless `spine_left` (a right page). `None` for a model that can't be.
pub fn marginal_model(
    gray: &GrayImage,
    top: [V2; 2],
    bottom: [V2; 2],
    up: V2,
    spine_left: bool,
) -> Option<DistortionModel> {
    let len = up.norm();
    if !(len > 0.0) {
        return None;
    }
    let up = up * (1.0 / len);
    let curve = |[a, b]: [V2; 2], dir: V2| {
        let range = if spine_left {
            1..SPINE_POINTS + 1
        } else {
            PARTS - SPINE_POINTS..PARTS
        };
        let mut pts = vec![a];
        pts.extend(range.map(|i| a + (b - a) * (i as f64 / PARTS as f64)));
        pts.push(b);
        let pts: Vec<V2> = pts.into_iter().map(|p| to_margin(gray, p, dir)).collect();
        Curve::through(&pts)
    };
    let model = DistortionModel::new(curve(top, up), curve(bottom, -up));
    model.is_valid().then_some(model)
}

/// Where the point `p` goes, moved along `dir` (a unit vector) to the edge of the paper: coming
/// back from the edge of the image, the first place with [`LIGHT_RUN`] light pixels in a row
/// towards `p`; `p` itself when there is none before it.
fn to_margin(gray: &GrayImage, p: V2, dir: V2) -> V2 {
    let (w, h) = (gray.width() as f64, gray.height() as f64);
    let inside = |q: V2| q.x >= 0.0 && q.y >= 0.0 && q.x < w && q.y < h;
    if !inside(p) {
        return p;
    }
    // How far `p` is from the edge of the image along `dir`.
    let mut far = 0.0;
    while inside(p + dir * (far + 1.0)) {
        far += 1.0;
    }
    let light = |t: f64| {
        let q = p + dir * t;
        inside(q) && gray.get(q.x as u32, q.y as u32) >= PAPER
    };
    let mut t = far;
    while t > 0.0 {
        // `LIGHT_RUN` pixels from `t` towards `p`, all within the image.
        if t + 1.0 > LIGHT_RUN as f64 && (0..LIGHT_RUN).all(|k| light(t - k as f64)) {
            return p + dir * t;
        }
        t -= 1.0;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    /// White paper on black, its top edge higher on the right (the spine) than on the left,
    /// its bottom edge lower there.
    fn scan() -> GrayImage {
        let (w, h) = (1000u32, 1400u32);
        let mut img = GrayImage::filled(w, h, 0);
        for x in 100..900 {
            let lift = if x > 700 { (x - 700) as f64 / 4.0 } else { 0.0 };
            let top = (150.0 - lift) as u32;
            let bottom = (1250.0 + lift) as u32;
            for y in top..bottom {
                img.set(x, y, 0xf0);
            }
        }
        img
    }

    #[test]
    fn the_curves_follow_the_paper() {
        let img = scan();
        let top = [V2::new(200.0, 300.0), V2::new(850.0, 300.0)];
        let bottom = [V2::new(200.0, 1100.0), V2::new(850.0, 1100.0)];
        let model = marginal_model(&img, top, bottom, V2::new(0.0, -1.0), false).unwrap();
        // At the left end the paper starts at 150; at the right one, 150 lifted by 37.
        let (t0, t1) = (model.top.polyline[0], *model.top.polyline.last().unwrap());
        assert!((t0.y - 150.0).abs() <= 1.0, "{t0:?}");
        assert!((t1.y - 113.0).abs() <= 1.5, "{t1:?}");
        let b1 = *model.bottom.polyline.last().unwrap();
        assert!((b1.y - 1286.0).abs() <= 1.5, "{b1:?}");
        // A page without a dark border: the edge of the image.
        let white = GrayImage::filled(1000, 1400, 0xff);
        let m = marginal_model(&white, top, bottom, V2::new(0.0, -1.0), true).unwrap();
        assert_eq!(m.top.polyline[0].y, 0.0);
    }
}

//! Polygon rasterization into binary images (`PolygonRasterizer`). Non-zero winding rule,
//! pixel centers are sampled.

use crate::binary::{BWColor, BinaryImage};
use crate::geom::PointF;

/// Spans `[x_start, x_end)` (pixel indices) of row `y` that lie inside the polygon.
pub fn polygon_row_spans(poly: &[PointF], y: u32, width: u32) -> Vec<(u32, u32)> {
    let yc = y as f64 + 0.5;
    let mut crossings: Vec<(f64, i32)> = Vec::new();
    let n = poly.len();
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if a.y == b.y {
            continue;
        }
        let (dir, lo, hi) = if a.y < b.y { (1, a, b) } else { (-1, b, a) };
        if yc < lo.y || yc >= hi.y {
            continue;
        }
        let x = lo.x + (yc - lo.y) * (hi.x - lo.x) / (hi.y - lo.y);
        crossings.push((x, dir));
    }
    crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut spans = Vec::new();
    let mut winding = 0;
    let mut start = 0.0;
    for (x, dir) in crossings {
        let was_inside = winding != 0;
        winding += dir;
        let inside = winding != 0;
        if !was_inside && inside {
            start = x;
        } else if was_inside && !inside {
            // Pixel x is inside if its center x + 0.5 lies in [start, x).
            let x0 = (start - 0.5).ceil().max(0.0);
            let x1 = (x - 0.5).ceil().min(width as f64);
            if x1 > x0 {
                spans.push((x0 as u32, x1 as u32));
            }
        }
    }
    spans
}

/// Fills the inside of the polygon with `color`.
pub fn fill_polygon(img: &mut BinaryImage, color: BWColor, poly: &[PointF]) {
    let black = color.is_black();
    for y in 0..img.height() {
        for (x0, x1) in polygon_row_spans(poly, y, img.width()) {
            crate::binary::set_bit_range(img.line_mut(y), x0, x1, black);
        }
    }
}

/// Fills everything outside the polygon with `color` (`PolygonRasterizer::fillExcept`).
pub fn fill_except(img: &mut BinaryImage, color: BWColor, poly: &[PointF]) {
    let black = color.is_black();
    let w = img.width();
    for y in 0..img.height() {
        let mut x = 0;
        for (x0, x1) in polygon_row_spans(poly, y, w) {
            crate::binary::set_bit_range(img.line_mut(y), x, x0, black);
            x = x1;
        }
        crate::binary::set_bit_range(img.line_mut(y), x, w, black);
    }
}

/// A mask of the polygon: black inside, white outside.
pub fn polygon_mask(w: u32, h: u32, poly: &[PointF]) -> BinaryImage {
    let mut m = BinaryImage::new(w, h);
    fill_polygon(&mut m, BWColor::Black, poly);
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_polygon() {
        let poly = [
            PointF::new(2.0, 1.0),
            PointF::new(8.0, 1.0),
            PointF::new(8.0, 5.0),
            PointF::new(2.0, 5.0),
        ];
        let m = polygon_mask(10, 10, &poly);
        assert_eq!(m.count_black(), 6 * 4);
        let mut e = BinaryImage::new(10, 10);
        fill_except(&mut e, BWColor::Black, &poly);
        assert_eq!(e.count_black(), 100 - 24);
    }

    #[test]
    fn triangle_is_roughly_half() {
        let poly = [
            PointF::new(0.0, 0.0),
            PointF::new(100.0, 0.0),
            PointF::new(0.0, 100.0),
        ];
        let n = polygon_mask(100, 100, &poly).count_black() as i64;
        assert!((n - 5000).abs() < 150, "{n}");
    }
}

//! Coordinate spaces and transforms of the pipeline (ScanTailor's `ImageTransformation`).
//!
//! - **O**: pixels of the original image.
//! - **W** ("work"): O scaled to a symmetric resolution of `min(dpi_x, dpi_y)`
//!   (`ImageTransformation::preScaleToEqualizeDpi`) and rotated by the orientation.
//! - **K** ("page"): W rotated by the deskew angle around the center of the page outline's
//!   bounding box, then translated so that the bounding box of the rotated outline starts at
//!   the origin. Content boxes and page rects live here, in pixels at the work resolution.
//! - **Output**: K translated to the page rect and scaled to the output resolution.

use scantailor_imageproc::transform::orthogonal_rotation_transform;
use scantailor_imageproc::{Affine2, PointF, RectF};

use crate::io::Dpi;

pub const MM_PER_INCH: f64 = 25.4;

/// Geometry of one input image up to the orientation stage.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImageGeometry {
    /// Size of the original image, pixels.
    pub orig_width: u32,
    pub orig_height: u32,
    /// Effective input resolution.
    pub dpi: Dpi,
    /// Clockwise quarter turns.
    pub quarter_turns: u32,
}

/// An orientation transform and the size of the image it produces.
#[derive(Clone, Copy, Debug)]
pub struct Oriented {
    /// O -> oriented space.
    pub xform: Affine2,
    /// Size of the scaled image before the orthogonal rotation.
    pub scaled_size: (u32, u32),
    /// Size of the oriented image.
    pub size: (u32, u32),
}

impl ImageGeometry {
    /// Resolution of the work space.
    pub fn work_dpi(&self) -> u32 {
        self.dpi.min().max(1)
    }

    /// O -> W scaled to `dpi` (exactly W when `dpi == work_dpi()`).
    pub fn oriented(&self, dpi: f64) -> Oriented {
        let sw = (self.orig_width as f64 * dpi / self.dpi.x as f64)
            .round()
            .max(1.0) as u32;
        let sh = (self.orig_height as f64 * dpi / self.dpi.y as f64)
            .round()
            .max(1.0) as u32;
        let scale = Affine2::scale(
            sw as f64 / self.orig_width.max(1) as f64,
            sh as f64 / self.orig_height.max(1) as f64,
        );
        let rot = orthogonal_rotation_transform(sw, sh, self.quarter_turns);
        let size = if self.quarter_turns % 2 == 1 {
            (sh, sw)
        } else {
            (sw, sh)
        };
        Oriented {
            xform: scale.then(&rot),
            scaled_size: (sw, sh),
            size,
        }
    }

    pub fn work(&self) -> Oriented {
        self.oriented(self.work_dpi() as f64)
    }

    /// Width / height of the oriented image, in physical units.
    pub fn aspect(&self) -> f64 {
        let w = self.orig_width as f64 / self.dpi.x.max(1) as f64;
        let h = self.orig_height as f64 / self.dpi.y.max(1) as f64;
        if h <= 0.0 || w <= 0.0 {
            return 1.0;
        }
        if self.quarter_turns % 2 == 1 {
            h / w
        } else {
            w / h
        }
    }
}

/// A page: its outline in W pixels and its deskew rotation.
#[derive(Clone, Debug, PartialEq)]
pub struct PageFrame {
    pub outline: Vec<PointF>,
    /// Degrees, clockwise on screen.
    pub rotation: f64,
}

impl PageFrame {
    fn rotation_xform(&self) -> Affine2 {
        let center = RectF::bounding(&self.outline).center();
        Affine2::rotate_deg_around(self.rotation, center)
    }

    fn rotated_bounds(&self) -> RectF {
        let d = self.rotation_xform();
        let pts: Vec<PointF> = self.outline.iter().map(|&p| d.map(p)).collect();
        RectF::bounding(&pts)
    }

    /// W -> K.
    pub fn work_to_page(&self) -> Affine2 {
        let b = self.rotated_bounds();
        self.rotation_xform().then(&Affine2::translate(-b.x, -b.y))
    }

    /// Size of K: the bounding box of the rotated outline.
    pub fn page_size(&self) -> (f64, f64) {
        let b = self.rotated_bounds();
        (b.w, b.h)
    }

    /// The outline in K.
    pub fn outline_in_page(&self) -> Vec<PointF> {
        let t = self.work_to_page();
        self.outline.iter().map(|&p| t.map(p)).collect()
    }
}

pub fn map_points(t: &Affine2, pts: &[PointF]) -> Vec<PointF> {
    pts.iter().map(|&p| t.map(p)).collect()
}

pub fn mm_to_px(mm: f64, dpi: f64) -> f64 {
    mm * dpi / MM_PER_INCH
}

pub fn px_to_mm(px: f64, dpi: f64) -> f64 {
    px * MM_PER_INCH / dpi
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_frame_without_rotation_is_a_translation() {
        let f = PageFrame {
            outline: vec![
                PointF::new(10.0, 20.0),
                PointF::new(110.0, 20.0),
                PointF::new(110.0, 220.0),
                PointF::new(10.0, 220.0),
            ],
            rotation: 0.0,
        };
        assert_eq!(f.page_size(), (100.0, 200.0));
        let p = f.work_to_page().map(PointF::new(10.0, 20.0));
        assert!(p.x.abs() < 1e-9 && p.y.abs() < 1e-9);
    }

    #[test]
    fn rotated_page_grows() {
        let f = PageFrame {
            outline: vec![
                PointF::new(0.0, 0.0),
                PointF::new(100.0, 0.0),
                PointF::new(100.0, 200.0),
                PointF::new(0.0, 200.0),
            ],
            rotation: 90.0,
        };
        let (w, h) = f.page_size();
        assert!((w - 200.0).abs() < 1e-9 && (h - 100.0).abs() < 1e-9);
        for p in f.outline_in_page() {
            assert!(p.x > -1e-9 && p.y > -1e-9 && p.x < 200.0 + 1e-9 && p.y < 100.0 + 1e-9);
        }
    }

    #[test]
    fn dpi_equalization_uses_the_lower_resolution() {
        let g = ImageGeometry {
            orig_width: 600,
            orig_height: 300,
            dpi: Dpi::new(600, 300),
            quarter_turns: 1,
        };
        assert_eq!(g.work_dpi(), 300);
        let o = g.work();
        assert_eq!(o.scaled_size, (300, 300));
        assert_eq!(o.size, (300, 300));
    }
}

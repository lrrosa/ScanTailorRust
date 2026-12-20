//! Dewarping: straightening the curved lines of a page photographed or scanned open, as in
//! ScanTailor Advanced (`src/dewarping`), with the fixes of ScanTailor OCR
//! (<https://github.com/2ndmax/scantailor-ocr>, GPL-3.0-or-later).
//!
//! A [`model::DistortionModel`] is the top and the bottom curves of the text; the
//! [`surface::CylindricalSurfaceDewarper`] takes the page between them for a part of a
//! cylinder, and [`raster`] renders it straightened.

// `!(a > b)` is true for NaN too, as the checks of the original are: kept as they are.
#![allow(clippy::neg_cmp_op_on_partial_ord)]

pub mod bounds;
pub mod builder;
pub mod geom;
pub mod grid;
pub mod marginal;
pub mod model;
pub mod raster;
pub mod refiner;
pub mod surface;
pub mod tracer;
pub mod width;

use crate::geom::Rect;
use crate::gray::GrayImage;
use geom::V2;
use model::DistortionModel;

/// How the model of a page is found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// From the curves of its lines of text; a flat page gets the trapezoid of its lines, bent
    /// as they all are.
    Auto,
    /// The lines of text taken as straight: the trapezoid they make, for a page photographed at
    /// an angle.
    Trapezoid,
}

/// The model of `page`, a gray image at 200 DPI whose content box is `content`, in its
/// coordinates; `None` when none is found (too few lines of text), and the page is left as it is.
pub fn find_model(page: &GrayImage, content: Rect, method: Method) -> Option<DistortionModel> {
    let traced = tracer::trace_text_lines(page, content)?;
    let model = match method {
        Method::Trapezoid => traced.trapezoid_model(),
        Method::Auto => match traced.auto() {
            tracer::Traced::Flat(model) => model,
            tracer::Traced::Curved(None) => return None,
            tracer::Traced::Curved(Some((lines, bounds))) => {
                let mut builder = builder::ModelBuilder::new(V2::new(0.0, 1.0));
                builder.set_vertical_bounds(bounds.0, bounds.1);
                for line in &lines {
                    builder.add_horizontal_curve(line);
                }
                builder.try_build_model()
            }
        },
    };
    model.is_valid().then_some(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_of_drawn_pages() {
        let content = Rect::new(100, 100, 1000, 1450);
        // A flat page: a trapezoid that is the rectangle of its lines.
        let flat = tracer::tests::drawn_page(20, |_| 0.0);
        let model = find_model(&flat, content, Method::Auto).unwrap();
        let top = &model.top.polyline;
        assert!((top[0].y - top.last().unwrap().y).abs() < 1.5, "{top:?}");
        // A curved page: the model's curves follow the lines.
        let bend = |x: f64| 25.0 * ((x - 150.0) / 900.0).clamp(0.0, 1.0).powi(3);
        let curved = tracer::tests::drawn_page(20, bend);
        let model = find_model(&curved, content, Method::Auto).unwrap();
        let top = &model.top.polyline;
        let sag = top.last().unwrap().y - top[0].y;
        assert!((sag - 25.0).abs() < 6.0, "sag {sag}: {top:?}");
        // The trapezoid of the curved page is straight.
        let trapezoid = find_model(&curved, content, Method::Trapezoid).unwrap();
        assert_eq!(trapezoid.top.polyline.len(), 2);
        // A page without text has no model.
        assert!(find_model(&GrayImage::filled(1200, 1600, 255), content, Method::Auto).is_none());
    }
}

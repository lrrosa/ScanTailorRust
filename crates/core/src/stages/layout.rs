//! Stage 5, "Margins" (`page_layout`): page rect = content box + hard margins + soft margins,
//! where soft margins grow every page to the size of the largest one when matching the layout.

use scantailor_imageproc::{PointF, RectF};

use crate::geometry::{mm_to_px, px_to_mm};
use crate::params::{HAlign, Margins, VAlign};

/// An empty content box becomes a tiny box at the page center (`Utils::adaptContentRect`).
pub fn adapt_content_rect(content: Option<RectF>, page_size: (f64, f64)) -> RectF {
    match content {
        Some(r) if !r.is_empty() => r,
        _ => {
            let c = PointF::new(page_size.0 / 2.0, page_size.1 / 2.0);
            RectF::new(c.x - 0.01, c.y - 0.01, 0.02, 0.02)
        }
    }
}

/// `content` grown by `padding_mm` on each side, within a page of `page_size`.
pub fn pad_content(content: &RectF, padding_mm: f64, page_size: (f64, f64), dpi: f64) -> RectF {
    if padding_mm.is_nan() || padding_mm <= 0.0 {
        return *content;
    }
    let d = mm_to_px(padding_mm, dpi);
    let page = RectF::new(0.0, 0.0, page_size.0, page_size.1);
    RectF::from_ltrb(
        content.x - d,
        content.y - d,
        content.right() + d,
        content.bottom() + d,
    )
    .intersect(&page)
}

/// Content plus hard margins, in millimeters.
pub fn hard_size_mm(content: &RectF, margins: &Margins, dpi: f64) -> (f64, f64) {
    (
        px_to_mm(content.w, dpi) + margins.left + margins.right,
        px_to_mm(content.h, dpi) + margins.top + margins.bottom,
    )
}

/// `Utils::calcSoftMarginsMM`.
pub fn soft_margins_mm(hard: (f64, f64), aggregate: (f64, f64), h: HAlign, v: VAlign) -> Margins {
    let mut m = Margins::default();
    let dw = aggregate.0 - hard.0;
    if dw > 0.0 {
        match h {
            HAlign::Left => m.right = dw,
            HAlign::Center => {
                m.left = 0.5 * dw;
                m.right = 0.5 * dw;
            }
            HAlign::Right => m.left = dw,
        }
    }
    let dh = aggregate.1 - hard.1;
    if dh > 0.0 {
        match v {
            VAlign::Top => m.bottom = dh,
            VAlign::Center => {
                m.top = 0.5 * dh;
                m.bottom = 0.5 * dh;
            }
            VAlign::Bottom => m.top = dh,
        }
    }
    m
}

/// The page rect (K space) around `content`.
pub fn page_rect(content: &RectF, hard: &Margins, soft: &Margins, dpi: f64) -> RectF {
    let px = |mm: f64| mm_to_px(mm, dpi);
    RectF::from_ltrb(
        content.x - px(hard.left + soft.left),
        content.y - px(hard.top + soft.top),
        content.right() + px(hard.right + soft.right),
        content.bottom() + px(hard.bottom + soft.bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn soft_margins_follow_alignment() {
        let m = soft_margins_mm((100.0, 200.0), (120.0, 230.0), HAlign::Center, VAlign::Top);
        assert_eq!((m.left, m.right, m.top, m.bottom), (10.0, 10.0, 0.0, 30.0));
        let m = soft_margins_mm((100.0, 200.0), (100.0, 200.0), HAlign::Left, VAlign::Bottom);
        assert_eq!(m, Margins::default());
    }

    #[test]
    fn padding_stays_inside_the_page() {
        let c = RectF::new(10.0, 100.0, 200.0, 300.0);
        let r = pad_content(&c, 2.54, (1000.0, 1000.0), 1000.0);
        assert!((r.x).abs() < 1e-9 && (r.y - 0.0).abs() < 1e-9 && (r.right() - 310.0).abs() < 1e-9);
        assert_eq!(pad_content(&c, 0.0, (1000.0, 1000.0), 1000.0), c);
    }

    #[test]
    fn page_rect_adds_margins() {
        let c = RectF::new(100.0, 100.0, 254.0, 508.0);
        let r = page_rect(&c, &Margins::uniform(25.4), &Margins::default(), 100.0);
        assert!((r.x).abs() < 1e-9 && (r.w - 454.0).abs() < 1e-9 && (r.h - 708.0).abs() < 1e-9);
    }
}

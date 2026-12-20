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

/// The margins of `content` on `paper` (pixels at `dpi`), in millimeters: the automatic margins.
pub fn paper_margins(content: &RectF, paper: &RectF, dpi: f64) -> Margins {
    let mm = |px: f64| px_to_mm(px.max(0.0), dpi);
    Margins {
        left: mm(content.x - paper.x),
        top: mm(content.y - paper.y),
        right: mm(paper.right() - content.right()),
        bottom: mm(paper.bottom() - content.bottom()),
    }
}

/// Where the content goes with the automatic alignment, from its share `f` of the extra space
/// before it on the paper (ScanTailor Advanced): before (0) if the paper after it is more than three
/// times what is before, after (1) the other way, else the middle.
fn snap(f: f64) -> f64 {
    let (before, after) = (f, 1.0 - f);
    if 3.0 * before < after {
        0.0
    } else if 3.0 * after < before {
        1.0
    } else {
        0.5
    }
}

/// `Utils::calcSoftMarginsMM`. `content` and `paper` (in the same units) are used by the
/// original and automatic alignments: the extra space is shared out in the proportion of the
/// paper around the content, or so that the content goes to the side it is nearest.
pub fn soft_margins_mm(
    hard: (f64, f64),
    aggregate: (f64, f64),
    h: HAlign,
    v: VAlign,
    content: &RectF,
    paper: &RectF,
) -> Margins {
    // The share of the extra space before the content (left or top), as the original computes
    // it, in pixels.
    let share = |before: f64, after: f64, len: f64| {
        let before = (before.max(0.0) + 1.0) / (len + 1.0);
        let after = (after.max(0.0) + 1.0) / (len + 1.0);
        before / (before + after)
    };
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
            HAlign::Original | HAlign::Auto => {
                let mut f = share(
                    content.x - paper.x,
                    paper.right() - content.right(),
                    paper.w,
                );
                if h == HAlign::Auto {
                    f = snap(f);
                }
                m.left = dw * f;
                m.right = dw - m.left;
            }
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
            VAlign::Original | VAlign::Auto => {
                let mut f = share(
                    content.y - paper.y,
                    paper.bottom() - content.bottom(),
                    paper.h,
                );
                if v == VAlign::Auto {
                    f = snap(f);
                }
                m.top = dh * f;
                m.bottom = dh - m.top;
            }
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
    fn original_alignment_keeps_the_place_on_the_paper() {
        // The content is 100 px from the left of the paper and 300 px from its right, 200 px
        // from its top and 200 px from its bottom.
        let paper = RectF::new(0.0, 0.0, 1000.0, 2000.0);
        let content = RectF::new(100.0, 200.0, 600.0, 1600.0);
        let m = soft_margins_mm(
            (100.0, 200.0),
            (140.0, 230.0),
            HAlign::Original,
            VAlign::Original,
            &content,
            &paper,
        );
        assert!((m.left - 40.0 * 101.0 / 402.0).abs() < 1e-9, "{m:?}");
        assert!((m.left + m.right - 40.0).abs() < 1e-9, "{m:?}");
        assert!(
            (m.top - 15.0).abs() < 1e-9 && (m.bottom - 15.0).abs() < 1e-9,
            "{m:?}"
        );
        // Content beyond the paper counts as touching it.
        let wide = RectF::new(-50.0, 200.0, 1000.0, 1600.0);
        let m = soft_margins_mm(
            (100.0, 200.0),
            (140.0, 200.0),
            HAlign::Original,
            VAlign::Top,
            &wide,
            &paper,
        );
        assert!(m.left < 1.0 && m.right > 39.0, "{m:?}");
    }

    #[test]
    fn automatic_alignment_goes_to_the_nearest_side() {
        let paper = RectF::new(0.0, 0.0, 1000.0, 2000.0);
        let place = |content: RectF| {
            soft_margins_mm(
                (100.0, 200.0),
                (140.0, 240.0),
                HAlign::Auto,
                VAlign::Auto,
                &content,
                &paper,
            )
        };
        // Near the left and the bottom: all the extra space on the other side.
        let m = place(RectF::new(50.0, 1200.0, 600.0, 700.0));
        assert_eq!((m.left, m.right, m.top, m.bottom), (0.0, 40.0, 40.0, 0.0));
        // A little off the middle: centered.
        let m = place(RectF::new(150.0, 300.0, 600.0, 1600.0));
        assert_eq!((m.left, m.right, m.top, m.bottom), (20.0, 20.0, 20.0, 20.0));
    }

    #[test]
    fn automatic_margins_are_the_paper_around_the_content() {
        let paper = RectF::new(100.0, 50.0, 2000.0, 3000.0);
        let content = RectF::new(400.0, 350.0, 1000.0, 2000.0);
        let m = paper_margins(&content, &paper, 254.0);
        assert!(
            (m.left - 30.0).abs() < 1e-9 && (m.top - 30.0).abs() < 1e-9,
            "{m:?}"
        );
        assert!(
            (m.right - 70.0).abs() < 1e-9 && (m.bottom - 70.0).abs() < 1e-9,
            "{m:?}"
        );
        // Content beyond the paper has no margin there.
        let wide = RectF::new(0.0, 350.0, 1000.0, 2000.0);
        assert_eq!(paper_margins(&wide, &paper, 254.0).left, 0.0);
    }

    #[test]
    fn soft_margins_follow_alignment() {
        let paper = RectF::new(0.0, 0.0, 1000.0, 2000.0);
        let content = RectF::new(100.0, 200.0, 600.0, 1600.0);
        let m = soft_margins_mm(
            (100.0, 200.0),
            (120.0, 230.0),
            HAlign::Center,
            VAlign::Top,
            &content,
            &paper,
        );
        assert_eq!((m.left, m.right, m.top, m.bottom), (10.0, 10.0, 0.0, 30.0));
        let m = soft_margins_mm(
            (100.0, 200.0),
            (100.0, 200.0),
            HAlign::Left,
            VAlign::Bottom,
            &content,
            &paper,
        );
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

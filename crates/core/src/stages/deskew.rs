//! Stage 3, "Deskew". Port of `deskew::Task`.

use scantailor_imageproc::conncomp::find_components;
use scantailor_imageproc::morphology::{close_brick, open_brick};
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::reduce::reduce_threshold;
use scantailor_imageproc::scale::upscale_integer_times;
use scantailor_imageproc::seedfill::seed_fill;
use scantailor_imageproc::skew::{Skew, SkewFinder};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, PointF, RectF};

use super::holes;
use crate::geometry::MM_PER_INCH;

/// Finds the skew of the page outlined by `outline` (pixels of `gray`, the oriented image at
/// `dpi`). The deskew rotation to apply is `-skew.angle` when the confidence is good.
pub fn find_page_skew(
    gray: &GrayImage,
    dpi: u32,
    outline: &[PointF],
    threshold: u8,
    max_angle: f64,
) -> Skew {
    let bounds = RectF::bounding(outline)
        .to_rect_outer()
        .intersect(&gray.rect());
    if bounds.is_empty() {
        return Skew {
            angle: 0.0,
            confidence: 0.0,
        };
    }
    let mut img = BinaryImage::from_gray_rect(gray, bounds, threshold);
    // Make sure areas outside the page are white.
    let local: Vec<PointF> = outline
        .iter()
        .map(|p| PointF::new(p.x - bounds.x as f64, p.y - bounds.y as f64))
        .collect();
    fill_except(&mut img, BWColor::White, &local);
    let (reduced, reduced_dpi) = cleanup(&mut img, dpi);
    let finder = SkewFinder {
        max_angle: max_angle.clamp(0.0, 45.0),
        ..Default::default()
    };
    let skew = finder.find_skew(&img);
    if is_reliable(&skew) && widest_line(&reduced, reduced_dpi) < MIN_LINE_MM {
        log::debug!("no skew: nothing on the page is as wide as a line of text ({skew:?})");
        return Skew {
            confidence: 0.0,
            ..skew
        };
    }
    skew
}

/// Whether to turn the page for `skew`. An addition of this port: the larger the angle, the more
/// confidence it needs. Of the 1,588 pages of six books, those of text turned by more than a
/// degree had confidences from 8 up, but for three from 3.4 to 4.1 (at 1.25 to 2 degrees); from
/// 2.2 to 3.7, at 1.4 to 5.9 degrees, were handwriting, stains and the texture of blank pages.
pub fn is_reliable(skew: &Skew) -> bool {
    let beyond = (skew.angle.abs() - 1.0).max(0.0);
    skew.confidence >= Skew::GOOD_CONFIDENCE + CONFIDENCE_PER_DEGREE * beyond
}

/// The confidence needed for each degree after the first.
const CONFIDENCE_PER_DEGREE: f64 = 1.5;
/// The skew is that of something at least this wide: of a stain or a mark at the edge of the paper
/// the finder tells the angle as well.
const MIN_LINE_MM: f64 = 15.0;
/// The words of a line are less than this apart.
const WORD_GAP_MM: f64 = 5.0;
/// Smaller specks are not looked at.
const SPECK_MM: f64 = 0.7;

/// The width, in millimeters, of the widest thing on the page `bw`, its letters joined in lines.
fn widest_line(bw: &BinaryImage, dpi: u32) -> f64 {
    let mm = |v: f64| (v * dpi as f64 / MM_PER_INCH).round().max(1.0) as i32;
    let (_, comps) = find_components(bw, Connectivity::Conn8);
    let mut letters = BinaryImage::new(bw.width(), bw.height());
    for c in comps {
        // Nor at the streaks that dust on the glass leaves down the image.
        if c.rect.w.max(c.rect.h) >= mm(SPECK_MM) && c.rect.w > 1 {
            letters.fill_rect(c.rect, BWColor::Black);
        }
    }
    let joined = close_brick(&letters, (mm(WORD_GAP_MM) as u32, 1), BWColor::White);
    let (_, lines) = find_components(&joined, Connectivity::Conn8);
    let widest = lines.iter().map(|l| l.rect.w).max().unwrap_or(0);
    widest as f64 * MM_PER_INCH / dpi as f64
}

/// The rotation the deskew stage applies for a detected skew.
pub fn rotation_for(skew: &Skew) -> f64 {
    if is_reliable(skew) { -skew.angle } else { 0.0 }
}

/// Removes horizontal shadows, the only garbage that matters here (`deskew::Task::cleanup`),
/// and punched holes, whose row would be taken for text where there is little of it. Returns the
/// image reduced to 100 to 200 DPI, and its resolution.
fn cleanup(image: &mut BinaryImage, dpi: u32) -> (BinaryImage, u32) {
    let mut reduced_dpi = dpi;
    let mut reduced: Option<BinaryImage> = None;
    while reduced_dpi >= 200 {
        let src = reduced.as_ref().unwrap_or(image);
        if src.width() < 2 || src.height() < 2 {
            break;
        }
        reduced = Some(reduce_threshold(src, 2));
        reduced_dpi /= 2;
    }
    let mut reduced = reduced.unwrap_or_else(|| image.clone());
    let brick = (
        (200 * reduced_dpi / 150).max(1),
        (14 * reduced_dpi / 150).max(1),
    );
    let opened = open_brick(&reduced, brick, BWColor::Black);
    let seed = upscale_integer_times(&opened, image.width(), image.height(), BWColor::White);
    let garbage = seed_fill(&seed, image, Connectivity::Conn8);
    image.subtract_assign(&garbage);
    let holes = holes::find_hole_rows(&reduced, reduced_dpi);
    holes::erase(image, &holes, reduced_dpi, (dpi / reduced_dpi) as i32);
    holes::erase(&mut reduced, &holes, reduced_dpi, 1);
    (reduced, reduced_dpi)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_imageproc::Affine2;
    use scantailor_imageproc::transform::warp_gray;

    #[test]
    fn detects_rotated_text() {
        let (w, h) = (1200u32, 1600u32);
        let mut g = GrayImage::filled(w, h, 240);
        for line in 0..35 {
            let y0 = 150 + line * 36;
            for y in y0..y0 + 14 {
                let mut x = 150;
                while x + 20 < w - 150 {
                    for xx in x..x + 20 {
                        g.set(xx, y, 15);
                    }
                    x += 28;
                }
            }
        }
        // Content rotated 2 degrees clockwise.
        let rot = Affine2::rotate_deg_around(2.0, PointF::new(w as f64 / 2.0, h as f64 / 2.0));
        let rotated = warp_gray(&g, &rot.inverse().unwrap(), w, h, 240);
        let outline = [
            PointF::new(0.0, 0.0),
            PointF::new(w as f64, 0.0),
            PointF::new(w as f64, h as f64),
            PointF::new(0.0, h as f64),
        ];
        let skew = find_page_skew(&rotated, 300, &outline, 128, 7.0);
        assert!(skew.confidence >= Skew::GOOD_CONFIDENCE, "{skew:?}");
        assert!((rotation_for(&skew) + 2.0).abs() < 0.2, "{skew:?}");
    }

    /// The larger the angle, the surer it must be: a few marks that happen to be in a line are
    /// not text.
    #[test]
    fn large_angles_need_more_confidence() {
        let skew = |angle: f64, confidence: f64| Skew { angle, confidence };
        assert!(is_reliable(&skew(0.5, 2.1)));
        assert!(!is_reliable(&skew(0.5, 1.9)));
        assert!(!is_reliable(&skew(-3.0, 3.7)));
        assert!(is_reliable(&skew(-3.0, 8.0)));
        assert_eq!(rotation_for(&skew(-3.0, 3.7)), 0.0);
        assert_eq!(rotation_for(&skew(-3.0, 8.0)), 3.0);
    }

    /// A page without anything as wide as a line of text says nothing about its angle.
    #[test]
    fn marks_without_a_line_give_no_angle() {
        let mut g = GrayImage::filled(1200, 1600, 240);
        for i in 0..12 {
            for y in 0..12 {
                for x in 0..30 {
                    g.set(300 + i * 40 + x, 400 + i * 90 + y, 15);
                }
            }
        }
        let outline = [(0.0, 0.0), (1200.0, 0.0), (1200.0, 1600.0), (0.0, 1600.0)]
            .map(|(x, y)| PointF::new(x, y));
        let skew = find_page_skew(&g, 300, &outline, 128, 7.0);
        assert_eq!(rotation_for(&skew), 0.0, "{skew:?}");
    }
}

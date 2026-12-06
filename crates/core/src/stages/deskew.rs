//! Stage 3, "Deskew". Port of `deskew::Task`.

use scantailor_imageproc::morphology::open_brick;
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::reduce::reduce_threshold;
use scantailor_imageproc::scale::upscale_integer_times;
use scantailor_imageproc::seedfill::seed_fill;
use scantailor_imageproc::skew::{Skew, SkewFinder};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, PointF, RectF};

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
    cleanup(&mut img, dpi);
    let finder = SkewFinder {
        max_angle: max_angle.clamp(0.0, 45.0),
        ..Default::default()
    };
    finder.find_skew(&img)
}

/// The rotation the deskew stage applies for a detected skew.
pub fn rotation_for(skew: &Skew) -> f64 {
    if skew.confidence >= Skew::GOOD_CONFIDENCE {
        -skew.angle
    } else {
        0.0
    }
}

/// Removes horizontal shadows, the only garbage that matters here (`deskew::Task::cleanup`).
fn cleanup(image: &mut BinaryImage, dpi: u32) {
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
    let reduced = reduced.unwrap_or_else(|| image.clone());
    let brick = (
        (200 * reduced_dpi / 150).max(1),
        (14 * reduced_dpi / 150).max(1),
    );
    let opened = open_brick(&reduced, brick, BWColor::Black);
    let seed = upscale_integer_times(&opened, image.width(), image.height(), BWColor::White);
    let garbage = seed_fill(&seed, image, Connectivity::Conn8);
    image.subtract_assign(&garbage);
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
}

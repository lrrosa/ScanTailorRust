//! Stage 4, "Select Content". Simplified port of `ContentBoxFinder`: binarization, shadow and
//! garbage removal and despeckling follow the original, but the text block analysis
//! (`MaxWhitespaceFinder` and the trimming of peripheral blocks) is not ported yet; instead,
//! black areas reachable from the page border are dropped, like `inPlaceRemoveAreasTouchingBorders`.

use std::collections::VecDeque;

use scantailor_imageproc::binarize::binarize_wolf;
use scantailor_imageproc::despeckle::despeckle_in_place;
use scantailor_imageproc::morphology::{dilate_brick, open_brick};
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::seedfill::seed_fill;
use scantailor_imageproc::{
    BWColor, BinaryImage, Connectivity, DespeckleLevel, GrayImage, PointF, Rect,
};

/// Resolution the detection works at.
pub const CONTENT_DPI: u32 = 150;

/// `gray150`: the deskewed page (K space) at 150 DPI, where areas outside the image are dark;
/// `outline150`: the page outline in it. Returns the content box in `gray150` pixels, or `None`
/// if the page looks blank.
pub fn find_content_box(
    gray150: &GrayImage,
    outline150: &[PointF],
    level: DespeckleLevel,
) -> Option<Rect> {
    let (w, h) = gray150.size();
    if w == 0 || h == 0 {
        return None;
    }
    let bw = binarize_page(gray150, outline150, BWColor::Black);
    crate::debug::gray("content_gray150", gray150);
    crate::debug::binary("content_bw150", &bw);

    // Shadows: big black areas, and whatever touches them.
    let mut shadows_seed = open_brick(&bw, (200, 14), BWColor::Black);
    shadows_seed.or_assign(&open_brick(&bw, (14, 300), BWColor::Black));
    let dilated = dilate_brick(&bw, (3, 3), BWColor::White);
    crate::debug::binary("content_shadows_seed", &shadows_seed);
    crate::debug::binary("content_dilated", &dilated);
    let mut garbage = seed_fill(&shadows_seed, &dilated, Connectivity::Conn8);
    garbage.and_assign(&bw);
    let mut content = bw;
    content.subtract_assign(&garbage);
    crate::debug::binary("content_garbage", &garbage);

    despeckle_in_place(&mut content, (CONTENT_DPI, CONTENT_DPI), level);
    crate::debug::binary("content_despeckled", &content);
    remove_areas_touching_borders(&mut content);
    crate::debug::binary("content_final", &content);

    let r = content.content_bounding_box(BWColor::Black)?;
    if r.w < 8 || r.h < 8 {
        return None;
    }
    // A thin vertical line is not content.
    if r.w < 30 && r.h > r.w * 20 {
        return None;
    }
    Some(r)
}

/// The ink of `gray150`, a deskewed page at 150 DPI, as the detection sees it; `outside`: the
/// color of what lies outside the page `outline150`.
pub fn binarize_page(gray150: &GrayImage, outline150: &[PointF], outside: BWColor) -> BinaryImage {
    let mut bw = binarize_wolf(gray150, (51, 51), 50, 254, 0.3, 0);
    fill_except(&mut bw, outside, outline150);
    bw
}

/// For each side of `content` (left, top, right, bottom), the number of pixels along it that
/// have black pixels of `bw` outside it, at a distance from `skip` to `skip + depth` pixels.
pub fn ink_outside(bw: &BinaryImage, content: Rect, skip: u32, depth: u32) -> [u32; 4] {
    let (w, h) = (bw.width() as i32, bw.height() as i32);
    let c = content.intersect(&Rect::of_size(w as u32, h as u32));
    if c.is_empty() || depth == 0 {
        return [0; 4];
    }
    let (skip, depth) = (skip as i32, depth as i32);
    let black = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h && bw.get(x as u32, y as u32);
    // The band outside one side: positions along the side, and distances out of it.
    let count = |along: std::ops::Range<i32>, at: &dyn Fn(i32, i32) -> (i32, i32)| {
        along
            .filter(|&t| {
                (skip..skip + depth).any(|d| {
                    let (x, y) = at(t, d);
                    black(x, y)
                })
            })
            .count() as u32
    };
    let (l, t, r, b) = (c.x, c.y, c.right(), c.bottom());
    [
        count(t..b, &|y, d| (l - 1 - d, y)),
        count(l..r, &|x, d| (x, t - 1 - d)),
        count(t..b, &|y, d| (r + d, y)),
        count(l..r, &|x, d| (x, b + d)),
    ]
}

/// Clears black pixels connected (4-connectivity) to the image border, up to a distance of a
/// quarter of the smaller dimension (`inPlaceRemoveAreasTouchingBorders`).
fn remove_areas_touching_borders(img: &mut BinaryImage) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let max_dist = (w.min(h) / 4).min(u16::MAX as usize) as u16;
    if max_dist < 2 {
        return;
    }
    // 0: not reached; otherwise the remaining spread distance.
    let mut dist = vec![0u16; w * h];
    let mut queue = VecDeque::new();
    {
        let mut seed = |x: usize, y: usize| {
            let i = y * w + x;
            if dist[i] == 0 && img.get(x as u32, y as u32) {
                dist[i] = max_dist;
                queue.push_back(i);
            }
        };
        for x in 0..w {
            seed(x, 0);
            seed(x, h - 1);
        }
        for y in 0..h {
            seed(0, y);
            seed(w - 1, y);
        }
    }
    while let Some(i) = queue.pop_front() {
        let nd = dist[i] - 1;
        if nd == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let mut visit = |j: usize, jx: usize, jy: usize| {
            if nd > dist[j] && img.get(jx as u32, jy as u32) {
                dist[j] = nd;
                queue.push_back(j);
            }
        };
        if y > 0 {
            visit(i - w, x, y - 1);
        }
        if x > 0 {
            visit(i - 1, x - 1, y);
        }
        if x + 1 < w {
            visit(i + 1, x + 1, y);
        }
        if y + 1 < h {
            visit(i + w, x, y + 1);
        }
    }
    for y in 0..h {
        let line = img.line_mut(y as u32);
        for x in 0..w {
            if dist[y * w + x] != 0 {
                line[x >> 5] &= !((1u32 << 31) >> (x & 31));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_text_and_ignores_border_shadow() {
        let (w, h) = (1200u32, 1700u32);
        let mut g = GrayImage::filled(w, h, 230);
        // Scanner shadow along the left edge.
        for y in 0..h {
            for x in 0..40 {
                g.set(x, y, 30);
            }
        }
        // Text block.
        for line in 0..20 {
            let y0 = 300 + line * 50;
            for y in y0..y0 + 20 {
                let mut x = 200;
                while x + 18 < 1000 {
                    for xx in x..x + 18 {
                        g.set(xx, y, 20);
                    }
                    x += 26;
                }
            }
        }
        // A speck far from the text.
        g.set(1100, 100, 0);
        let outline = [
            PointF::new(0.0, 0.0),
            PointF::new(w as f64, 0.0),
            PointF::new(w as f64, h as f64),
            PointF::new(0.0, h as f64),
        ];
        let r = find_content_box(&g, &outline, DespeckleLevel::Normal).expect("content");
        assert!((r.x - 200).abs() <= 2 && (r.y - 300).abs() <= 2, "{r:?}");
        assert!(
            (r.right() - 998).abs() <= 4 && (r.bottom() - 1270).abs() <= 2,
            "{r:?}"
        );
    }

    #[test]
    fn ink_outside_counts_each_side() {
        let mut bw = BinaryImage::new(100, 100);
        let content = Rect::new(20, 20, 60, 60);
        // A stroke crossing the bottom edge, 3 pixels wide, and a speck far above the top.
        for y in 70..90 {
            for x in 40..43 {
                bw.set(x, y, true);
            }
        }
        bw.set(50, 2, true);
        assert_eq!(ink_outside(&bw, content, 0, 5), [0, 0, 0, 3]);
        // Ink just beyond the edge is skipped.
        assert_eq!(ink_outside(&bw, content, 11, 5), [0, 0, 0, 0]);
        assert_eq!(ink_outside(&bw, content, 0, 20), [0, 1, 0, 3]);
    }

    #[test]
    fn blank_page_has_no_content() {
        let g = GrayImage::filled(600, 800, 225);
        let outline = [
            PointF::new(0.0, 0.0),
            PointF::new(600.0, 0.0),
            PointF::new(600.0, 800.0),
            PointF::new(0.0, 800.0),
        ];
        assert_eq!(find_content_box(&g, &outline, DespeckleLevel::Normal), None);
    }
}

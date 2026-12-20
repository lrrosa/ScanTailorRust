//! Pictures on a page, as the mixed mode of ScanTailor's output finds them: `detectPictures()`
//! (`PictureDetection.cpp` of ScanTailor OCR), the mask of `estimateBinarizationMask()` and the
//! rectangles of `findRectAreas()`, cut down by the sensitivity of ScanTailor Advanced.
//!
//! The page is looked at at 300 DPI. Its gray gradient (the difference of a 3 x 3 maximum and
//! minimum) is high in text and in the edges of pictures; the dark areas of the gradient smaller
//! than 35 pixels (between the strokes of letters) are filled by a reconstruction, the result
//! inverted, and its holes filled: what stays light is a picture.

use crate::binary::{BWColor, BinaryImage, Connectivity, count_bits_range};
use crate::conncomp::find_components;
use crate::geom::{PointF, Rect};
use crate::gray::GrayImage;
use crate::morphology::{dilate_gray, erode_gray};
use crate::scale::scale_to_gray;
use crate::seedfill::{fill_holes_gray, seed_fill_gray};

/// The resolution pictures are looked for at.
pub const DETECTION_DPI: f64 = 300.0;
/// The level of [`detect_pictures`] from which a pixel is a picture.
const PICTURE_THRESHOLD: u8 = 48;
/// How close the areas of [`rect_areas`] come before they are joined, pixels.
const RECT_OVERLAP: i32 = 16;

/// `stretchGrayRange()`: the levels stretched to the whole range, leaving out the darkest
/// `black_clip` and the lightest `white_clip` of the pixels (fractions); a clip of 1 or more is
/// a level instead.
pub fn stretch_gray_range(src: &GrayImage, black_clip: f64, white_clip: f64) -> GrayImage {
    if src.is_empty() {
        return src.clone();
    }
    let mut hist = [0u64; 256];
    for &v in src.data() {
        hist[v as usize] += 1;
    }
    let n = src.data().len() as f64;
    let safe = |c: f64| if c.is_finite() && c > 0.0 { c } else { 0.0 };
    let (black_clip, white_clip) = (safe(black_clip), safe(white_clip));
    let min = if black_clip >= 1.0 {
        black_clip.min(255.0).round() as i32
    } else {
        let mut left = (black_clip * n).round() as u64;
        let mut min = 0;
        while min <= 255 {
            if left < hist[min as usize] {
                break;
            }
            left -= hist[min as usize];
            min += 1;
        }
        min.clamp(0, 255)
    };
    let max = if white_clip >= 1.0 {
        white_clip.min(255.0).round() as i32
    } else {
        let mut left = (white_clip * n).round() as u64;
        let mut max = 255;
        while max >= 0 {
            if left < hist[max as usize] {
                break;
            }
            left -= hist[max as usize];
            max -= 1;
        }
        max.clamp(0, 255)
    };
    let mut map = [0u8; 256];
    if min >= max {
        let avg = (min + max) / 2;
        for (i, m) in map.iter_mut().enumerate() {
            *m = if i as i32 <= avg { 0 } else { 255 };
        }
    } else {
        for (i, m) in map.iter_mut().enumerate() {
            let level = (i as i32).clamp(min, max);
            let (num, denom) = (255 * (level - min), max - min);
            *m = ((num + denom / 2) / denom) as u8;
        }
    }
    GrayImage::from_raw(
        src.width(),
        src.height(),
        src.data().iter().map(|&v| map[v as usize]).collect(),
    )
}

/// `detectPictures()`: of a gray page at about 300 DPI, an image of its size where light areas
/// are pictures (from level 48). `higher_sensitivity` stretches the result, for faint pictures.
pub fn detect_pictures(gray300: &GrayImage, higher_sensitivity: bool) -> GrayImage {
    // Text and paper as far from the middle as each other: a large font is no picture.
    let stretched = stretch_gray_range(gray300, 0.01, 0.01);
    let eroded = erode_gray(&stretched, (3, 3), 0x00);
    let dilated = dilate_gray(&stretched, (3, 3), 0xff);
    drop(stretched);
    let gradient = GrayImage::from_raw(
        dilated.width(),
        dilated.height(),
        dilated
            .data()
            .iter()
            .zip(eroded.data())
            .map(|(&d, &e)| (255 - (255 - d as u32) * e as u32 / 255) as u8)
            .collect(),
    );
    drop((eroded, dilated));
    let marker = erode_gray(&gradient, (35, 35), 0x00);
    let reconstructed = seed_fill_gray(&marker, &gradient, Connectivity::Conn8);
    drop((marker, gradient));
    let inverted = GrayImage::from_raw(
        reconstructed.width(),
        reconstructed.height(),
        reconstructed.data().iter().map(|&v| 255 - v).collect(),
    );
    let holes_filled = fill_holes_gray(&inverted, Connectivity::Conn8);
    if higher_sensitivity {
        stretch_gray_range(&holes_filled, 5.0, 0.01)
    } else {
        holes_filled
    }
}

/// The pictures of the gray page `gray` at `dpi`, in black on a mask of its size
/// (`estimateBinarizationMask()`, whose mask has them in white).
pub fn picture_mask(gray: &GrayImage, dpi: (u32, u32), higher_sensitivity: bool) -> BinaryImage {
    let (w, h) = (gray.width(), gray.height());
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let size = |len: u32, dpi: u32| {
        ((len as f64 * DETECTION_DPI / dpi.max(1) as f64).round() as u32).max(1)
    };
    let small = scale_to_gray(gray, size(w, dpi.0), size(h, dpi.1));
    let areas = detect_pictures(&small, higher_sensitivity);
    drop(small);
    let areas = scale_to_gray(&areas, w, h);
    // Black where a picture is: the levels inverted, then below 256 - 48.
    let inverted = GrayImage::from_raw(w, h, areas.data().iter().map(|&v| 255 - v).collect());
    BinaryImage::from_gray(&inverted, 255 - PICTURE_THRESHOLD + 1)
}

/// The sensitivity of [`rect_areas`] that keeps the whole box around each picture.
pub const FULL_BOX_SENSITIVITY: u8 = 100;

/// `findRectAreas()`: the boxes around the pictures of `mask` (black), those closer than 16
/// pixels to each other joined. Below a `sensitivity` of 100 (percent), each box is cut down
/// to its first and last rows, then columns, that are more than that much picture, as
/// ScanTailor Advanced does: bits of text or specks joined to a picture are left out.
pub fn rect_areas(mask: &BinaryImage, sensitivity: u8) -> Vec<Rect> {
    let (_, comps) = find_components(mask, Connectivity::Conn8);
    let mut merged: Vec<Rect> = Vec::new();
    let grown = |r: &Rect| {
        Rect::new(
            r.x - RECT_OVERLAP,
            r.y - RECT_OVERLAP,
            r.w + 2 * RECT_OVERLAP,
            r.h + 2 * RECT_OVERLAP,
        )
    };
    for c in comps {
        let mut current = c.rect;
        loop {
            let near = merged
                .iter()
                .position(|m| !grown(&current).intersect(&grown(m)).is_empty());
            match near {
                Some(i) => current = current.unite(&merged.swap_remove(i)),
                None => break,
            }
        }
        merged.push(current);
    }
    let all = Rect::of_size(mask.width(), mask.height());
    merged
        .iter()
        .map(|r| r.intersect(&all))
        .map(|r| {
            if sensitivity < FULL_BOX_SENSITIVITY && !r.is_empty() {
                cut_down(mask, r, sensitivity as f64 / 100.0)
            } else {
                r
            }
        })
        .collect()
}

/// The box `r` of a picture of `mask` without its rows, then columns, at its edges that are
/// no more than `share` picture. Advanced counts whole words of 32 pixels in the rows and
/// compares the columns with the width of the box; here the pixels are counted, each row and
/// column against its own length.
fn cut_down(mask: &BinaryImage, r: Rect, share: f64) -> Rect {
    let (x0, x1) = (r.x as u32, (r.x + r.w) as u32);
    let (mut y0, mut y1) = (r.y as u32, (r.y + r.h) as u32);
    let full_row = |y: u32| count_bits_range(mask.line(y), x0, x1) as f64 > r.w as f64 * share;
    if let Some(y) = (y0..y1).find(|&y| full_row(y)) {
        y0 = y;
    }
    if let Some(y) = (y0..y1).rev().find(|&y| full_row(y)) {
        y1 = y + 1;
    }
    let full_column =
        |x: u32| (y0..y1).filter(|&y| mask.get(x, y)).count() as f64 > (y1 - y0) as f64 * share;
    let (mut l, mut rr) = (x0, x1);
    if let Some(x) = (x0..x1).find(|&x| full_column(x)) {
        l = x;
    }
    if let Some(x) = (l..x1).rev().find(|&x| full_column(x)) {
        rr = x + 1;
    }
    Rect::new(l as i32, y0 as i32, (rr - l) as i32, (y1 - y0) as i32)
}

/// The mask with each picture made the box around it ([`rect_areas`], with `sensitivity`).
pub fn rectangular(mask: &BinaryImage, sensitivity: u8) -> BinaryImage {
    let mut out = BinaryImage::new(mask.width(), mask.height());
    for r in rect_areas(mask, sensitivity) {
        out.fill_rect(r, BWColor::Black);
    }
    out
}

/// The outlines of the pictures of `mask` (black), each a polygon, looked at in cells of
/// `cell` x `cell` pixels (a cell is in a picture when half of it is): the pictures made zones
/// that can be edited. The outline goes through the middles of the outer cells of a picture,
/// simplified to within a cell and a half; a picture of one or two cells is its box.
pub fn outlines(mask: &BinaryImage, cell: u32) -> Vec<Vec<PointF>> {
    let cell = cell.max(1);
    let (w, h) = (mask.width(), mask.height());
    let (gw, gh) = (w.div_ceil(cell) as i32, h.div_ceil(cell) as i32);
    if gw == 0 || gh == 0 {
        return Vec::new();
    }
    let mut grid = vec![false; (gw * gh) as usize];
    for gy in 0..gh {
        for gx in 0..gw {
            let (x0, y0) = (gx as u32 * cell, gy as u32 * cell);
            let (x1, y1) = ((x0 + cell).min(w), (y0 + cell).min(h));
            let mut black = 0;
            for y in y0..y1 {
                for x in x0..x1 {
                    black += mask.get(x, y) as u32;
                }
            }
            grid[(gy * gw + gx) as usize] = black * 2 >= (x1 - x0) * (y1 - y0);
        }
    }
    let on = |x: i32, y: i32| x >= 0 && y >= 0 && x < gw && y < gh && grid[(y * gw + x) as usize];
    // Clockwise from the west, y down.
    const DIRS: [(i32, i32); 8] = [
        (-1, 0),
        (-1, -1),
        (0, -1),
        (1, -1),
        (1, 0),
        (1, 1),
        (0, 1),
        (-1, 1),
    ];
    let mut seen = vec![false; grid.len()];
    let mut out = Vec::new();
    for sy in 0..gh {
        for sx in 0..gw {
            let i = (sy * gw + sx) as usize;
            if !grid[i] || seen[i] {
                continue;
            }
            // The cells of the picture, and its box.
            let (mut l, mut t, mut r, mut b) = (sx, sy, sx, sy);
            let mut stack = vec![(sx, sy)];
            seen[i] = true;
            let mut cells = 0usize;
            while let Some((x, y)) = stack.pop() {
                cells += 1;
                (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
                for (dx, dy) in DIRS {
                    let (nx, ny) = (x + dx, y + dy);
                    if on(nx, ny) && !seen[(ny * gw + nx) as usize] {
                        seen[(ny * gw + nx) as usize] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            let at = |x: i32, y: i32| {
                PointF::new(
                    ((x as f64 + 0.5) * cell as f64).min(w as f64),
                    ((y as f64 + 0.5) * cell as f64).min(h as f64),
                )
            };
            let boxed = || {
                let (x0, y0) = (l as f64 * cell as f64, t as f64 * cell as f64);
                let x1 = ((r + 1) as f64 * cell as f64).min(w as f64);
                let y1 = ((b + 1) as f64 * cell as f64).min(h as f64);
                vec![
                    PointF::new(x0, y0),
                    PointF::new(x1, y0),
                    PointF::new(x1, y1),
                    PointF::new(x0, y1),
                ]
            };
            if cells <= 2 {
                out.push(boxed());
                continue;
            }
            // Moore-neighbor tracing from the first cell (topmost, then leftmost), which has
            // nothing to its west; it stops on coming back to it the way it started.
            let start = (sx, sy);
            let first_back = (sx - 1, sy);
            let (mut c, mut back) = (start, first_back);
            let mut contour = vec![start];
            let limit = 4 * cells + 16;
            for _ in 0..limit {
                let bd = DIRS
                    .iter()
                    .position(|&(dx, dy)| (c.0 + dx, c.1 + dy) == back)
                    .unwrap_or(0);
                let mut next = None;
                for k in 1..=8 {
                    let d = (bd + k) % 8;
                    let p = (c.0 + DIRS[d].0, c.1 + DIRS[d].1);
                    if on(p.0, p.1) {
                        let pd = (d + 7) % 8;
                        next = Some((p, (c.0 + DIRS[pd].0, c.1 + DIRS[pd].1)));
                        break;
                    }
                }
                let Some((p, b)) = next else { break };
                (c, back) = (p, b);
                if c == start && back == first_back {
                    break;
                }
                if c == start {
                    continue;
                }
                contour.push(c);
            }
            let pts: Vec<PointF> = contour.iter().map(|&(x, y)| at(x, y)).collect();
            let simple = simplify_closed(&pts, 1.5 * cell as f64);
            out.push(if simple.len() >= 3 { simple } else { boxed() });
        }
    }
    out
}

/// A closed polygon simplified by Douglas-Peucker to within `eps`.
fn simplify_closed(pts: &[PointF], eps: f64) -> Vec<PointF> {
    if pts.len() < 4 {
        return pts.to_vec();
    }
    // Split at the point farthest from the first.
    let d2 = |a: PointF, b: PointF| (a.x - b.x).powi(2) + (a.y - b.y).powi(2);
    let far = (1..pts.len())
        .max_by(|&i, &j| d2(pts[0], pts[i]).total_cmp(&d2(pts[0], pts[j])))
        .unwrap();
    let mut a = simplify_open(&pts[..=far], eps);
    let mut tail: Vec<PointF> = pts[far..].to_vec();
    tail.push(pts[0]);
    let b = simplify_open(&tail, eps);
    a.pop();
    a.extend(&b[..b.len() - 1]);
    a
}

fn simplify_open(pts: &[PointF], eps: f64) -> Vec<PointF> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let (a, b) = (pts[0], pts[pts.len() - 1]);
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len = (dx * dx + dy * dy).sqrt();
    let dist = |p: PointF| {
        if len < 1e-12 {
            ((p.x - a.x).powi(2) + (p.y - a.y).powi(2)).sqrt()
        } else {
            ((p.x - a.x) * dy - (p.y - a.y) * dx).abs() / len
        }
    };
    let (i, d) = (1..pts.len() - 1)
        .map(|i| (i, dist(pts[i])))
        .max_by(|x, y| x.1.total_cmp(&y.1))
        .unwrap();
    if d <= eps {
        return vec![a, b];
    }
    let mut left = simplify_open(&pts[..=i], eps);
    let right = simplify_open(&pts[i..], eps);
    left.pop();
    left.extend(right);
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlines_of_pictures() {
        // A rectangle and an L, at cells of 4 pixels.
        let mut mask = BinaryImage::new(200, 200);
        mask.fill_rect(Rect::new(20, 20, 60, 40), BWColor::Black);
        mask.fill_rect(Rect::new(100, 100, 80, 20), BWColor::Black);
        mask.fill_rect(Rect::new(100, 100, 20, 80), BWColor::Black);
        let polys = outlines(&mask, 4);
        assert_eq!(polys.len(), 2, "{polys:?}");
        let rect = &polys[0];
        assert_eq!(rect.len(), 4, "{rect:?}");
        let xs: Vec<f64> = rect.iter().map(|p| p.x).collect();
        assert!(
            xs.iter()
                .all(|&x| (x - 22.0).abs() < 0.1 || (x - 78.0).abs() < 0.1),
            "{rect:?}"
        );
        let l = &polys[1];
        // Six corners, the inner one cut by a diagonal.
        assert!((6..=7).contains(&l.len()), "{l:?}");
        // The polygon of the L covers it: a point in each of its arms.
        let inside = |p: PointF, poly: &[PointF]| {
            let mut c = false;
            for i in 0..poly.len() {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y)
                {
                    c = !c;
                }
            }
            c
        };
        assert!(inside(PointF::new(170.0, 110.0), l));
        assert!(inside(PointF::new(110.0, 170.0), l));
        assert!(!inside(PointF::new(160.0, 160.0), l));
        // A speck smaller than half a cell is none; one of a cell is its box.
        let mut speck = BinaryImage::new(50, 50);
        speck.fill_rect(Rect::new(10, 10, 3, 3), BWColor::Black);
        assert!(outlines(&speck, 4).is_empty());
        speck.fill_rect(Rect::new(8, 8, 4, 4), BWColor::Black);
        assert_eq!(
            outlines(&speck, 4),
            vec![vec![
                PointF::new(8.0, 8.0),
                PointF::new(12.0, 8.0),
                PointF::new(12.0, 12.0),
                PointF::new(8.0, 12.0),
            ]]
        );
    }

    /// A page at 300 DPI of 900 x 1200 pixels: lines of text, and a smooth photograph.
    fn page() -> GrayImage {
        let mut g = GrayImage::filled(900, 1200, 235);
        // Lines of "letters": strokes 3 pixels wide, 30 pixels tall, every 50 pixels.
        for line in 0..8 {
            let y0 = 100 + line * 50;
            for x in (100..800).step_by(12) {
                for y in y0..y0 + 30 {
                    for dx in 0..3 {
                        g.set(x + dx, y, 20);
                    }
                }
            }
        }
        // A picture: a smooth gradient with soft blobs, 400 x 300 at (250, 600).
        for y in 0..300u32 {
            for x in 0..400u32 {
                let v = 60.0
                    + 120.0 * (x as f64 / 400.0)
                    + 40.0 * ((x as f64 / 23.0).sin() * (y as f64 / 31.0).cos());
                g.set(250 + x, 600 + y, v.clamp(0.0, 255.0) as u8);
            }
        }
        g
    }

    #[test]
    fn stretching_clips_the_ends() {
        let g = GrayImage::from_raw(4, 1, vec![10, 20, 30, 250]);
        let s = stretch_gray_range(&g, 0.0, 0.0);
        assert_eq!(s.data(), &[0, 11, 21, 255]);
        // A quarter of the pixels clipped at each end.
        let s = stretch_gray_range(&g, 0.25, 0.25);
        assert_eq!(s.data(), &[0, 0, 255, 255]);
        // A level.
        let s = stretch_gray_range(&g, 20.0, 0.0);
        assert_eq!(s.data()[..2], [0, 0]);
    }

    #[test]
    fn the_photograph_is_a_picture_and_the_text_is_not() {
        let mask = picture_mask(&page(), (300, 300), false);
        let inside = mask.count_black_in(Rect::new(270, 620, 360, 260));
        assert!(inside as f64 > 0.95 * 360.0 * 260.0, "{inside}");
        let text = mask.count_black_in(Rect::new(100, 100, 700, 380));
        assert!(text < 2000, "{text}");
        // At 600 DPI the mask has the size of the page, and the same pictures.
        let big = scale_to_gray(&page(), 1800, 2400);
        let mask = picture_mask(&big, (600, 600), false);
        assert_eq!((mask.width(), mask.height()), (1800, 2400));
        let inside = mask.count_black_in(Rect::new(540, 1240, 720, 520));
        assert!(inside as f64 > 0.95 * 720.0 * 520.0, "{inside}");
    }

    #[test]
    fn rectangles_join_near_areas() {
        let mut mask = BinaryImage::new(200, 200);
        mask.fill_rect(Rect::new(10, 10, 30, 30), BWColor::Black);
        mask.fill_rect(Rect::new(50, 15, 20, 20), BWColor::Black);
        mask.fill_rect(Rect::new(150, 150, 20, 20), BWColor::Black);
        let mut areas = rect_areas(&mask, 100);
        areas.sort_by_key(|r| r.x);
        assert_eq!(
            areas,
            [Rect::new(10, 10, 60, 30), Rect::new(150, 150, 20, 20)]
        );
        let r = rectangular(&mask, 100);
        assert!(r.get(45, 12) && !r.get(100, 100));
    }

    #[test]
    fn a_lower_sensitivity_leaves_out_what_is_joined_to_a_picture() {
        // A photo, a line of text joined to it above, and a speck at its right.
        let mut mask = BinaryImage::new(300, 300);
        mask.fill_rect(Rect::new(50, 80, 150, 120), BWColor::Black);
        mask.fill_rect(Rect::new(40, 60, 60, 8), BWColor::Black);
        mask.fill_rect(Rect::new(210, 150, 6, 6), BWColor::Black);
        let whole = Rect::new(40, 60, 176, 140);
        assert_eq!(rect_areas(&mask, 100), [whole]);
        // Almost any picture in a row or column keeps it.
        assert_eq!(rect_areas(&mask, 0), [whole]);
        assert_eq!(rect_areas(&mask, 50), [Rect::new(50, 80, 150, 120)]);
        assert_eq!(rect_areas(&mask, 70), [Rect::new(50, 80, 150, 120)]);
        // A round picture loses more the higher it is: only its middle rows are that full.
        let mut round = BinaryImage::new(100, 100);
        for y in 0..100i32 {
            for x in 0..100i32 {
                if (x - 50).pow(2) + (y - 50).pow(2) < 40 * 40 {
                    round.set(x as u32, y as u32, true);
                }
            }
        }
        assert_eq!(rect_areas(&round, 10), [Rect::new(11, 11, 79, 79)]);
        assert_eq!(rect_areas(&round, 50), [Rect::new(14, 16, 73, 69)]);
        assert_eq!(rect_areas(&round, 99), [Rect::new(11, 42, 79, 17)]);
    }
}

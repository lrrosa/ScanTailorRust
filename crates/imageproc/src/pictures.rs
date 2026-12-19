//! Pictures on a page, as the mixed mode of ScanTailor's output finds them: `detectPictures()`
//! (`PictureDetection.cpp` of ScanTailor OCR), the mask of `estimateBinarizationMask()` and the
//! rectangles of `findRectAreas()`.
//!
//! The page is looked at at 300 DPI. Its gray gradient (the difference of a 3 x 3 maximum and
//! minimum) is high in text and in the edges of pictures; the dark areas of the gradient smaller
//! than 35 pixels (between the strokes of letters) are filled by a reconstruction, the result
//! inverted, and its holes filled: what stays light is a picture.

use crate::binary::{BWColor, BinaryImage, Connectivity};
use crate::conncomp::find_components;
use crate::geom::Rect;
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

/// `findRectAreas()`: the boxes around the pictures of `mask` (black), those closer than 16
/// pixels to each other joined.
pub fn rect_areas(mask: &BinaryImage) -> Vec<Rect> {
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
    merged.iter().map(|r| r.intersect(&all)).collect()
}

/// The mask with each picture made the box around it ([`rect_areas`]).
pub fn rectangular(mask: &BinaryImage) -> BinaryImage {
    let mut out = BinaryImage::new(mask.width(), mask.height());
    for r in rect_areas(mask) {
        out.fill_rect(r, BWColor::Black);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut areas = rect_areas(&mask);
        areas.sort_by_key(|r| r.x);
        assert_eq!(
            areas,
            [Rect::new(10, 10, 60, 30), Rect::new(150, 150, 20, 20)]
        );
        let r = rectangular(&mask);
        assert!(r.get(45, 12) && !r.get(100, 100));
    }
}

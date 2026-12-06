//! Background (illumination) estimation. Port of `core/EstimateBackground` and the
//! `RaiseAboveBackground` normalization of `OutputGenerator::normalizeIlluminationGray()`.

use crate::binary::{BWColor, BinaryImage, Connectivity};
use crate::geom::PointF;
use crate::gray::GrayImage;
use crate::morphology::{erode_brick, open_gray};
use crate::polynomial::{PolynomialLine, PolynomialSurface};
use crate::rasterize::fill_except;
use crate::scale::{fit_size, scale_to_gray};
use crate::seedfill::fill_holes_gray;

/// Like `fill_holes_gray`, but colors may only spread vertically, from black lines above and
/// below the image (`seedFillTopBottomInPlace`).
fn seed_fill_top_bottom_in_place(image: &mut GrayImage) {
    let (w, h) = (image.width() as usize, image.height() as usize);
    let data = image.data_mut();
    let mut seed_line = vec![0xffu8; h];
    for x in 0..w {
        let mut prev = 0u8;
        for (y, s) in seed_line.iter_mut().enumerate() {
            prev = data[y * w + x].max(prev);
            *s = prev;
        }
        prev = 0;
        for y in (0..h).rev() {
            let p = &mut data[y * w + x];
            prev = (*p).max(seed_line[y].min(prev));
            *p = prev;
        }
    }
}

fn morphological_preprocessing_in_place(image: &mut GrayImage) {
    let method1 = fill_holes_gray(image, Connectivity::Conn8);
    let method1 = open_gray(&method1, (1, 20), 0x00);
    seed_fill_top_bottom_in_place(image);

    let mut diff = image.clone();
    for (d, m) in diff.data_mut().iter_mut().zip(method1.data()) {
        *d = d.wrapping_sub(*m);
    }
    let approximated =
        PolynomialSurface::fit(3, 3, &diff, None).render(diff.width(), diff.height());
    for (d, a) in diff.data_mut().iter_mut().zip(approximated.data()) {
        *d = d.abs_diff(*a);
    }
    let hist = diff.histogram();
    let sum: u64 = hist[11..].iter().map(|&c| c as u64).sum();
    if (sum as f64) < 0.01 * (diff.width() as f64 * diff.height() as f64) {
        *image = method1;
    }
}

/// Estimates the page background as a smooth polynomial surface (in normalized coordinates, so
/// it can be rendered at the input's size). `area_to_consider` is a polygon in `input`
/// coordinates; pixels outside it are ignored.
pub fn estimate_background(
    input: &GrayImage,
    area_to_consider: Option<&[PointF]>,
) -> PolynomialSurface {
    if input.is_empty() {
        return PolynomialSurface::constant(255.0);
    }
    let (rw, rh) = fit_size(input.width(), input.height(), 300, 300);
    let mut background = scale_to_gray(input, rw, rh);
    morphological_preprocessing_in_place(&mut background);

    let (width, height) = (rw as usize, rh as usize);
    let mut mask = BinaryImage::filled(rw, rh, BWColor::Black);
    if let Some(poly) = area_to_consider
        && poly.len() >= 3
    {
        let sx = rw as f64 / input.width() as f64;
        let sy = rh as f64 / input.height() as f64;
        let scaled: Vec<PointF> = poly
            .iter()
            .map(|p| PointF::new(p.x * sx, p.y * sy))
            .collect();
        fill_except(&mut mask, BWColor::White, &scaled);
    }

    // Columns: drop pixels much darker than a degree 2 fit.
    for x in 0..width {
        let col = (0..height).map(|y| background.get(x as u32, y as u32));
        let fit = PolynomialLine::fit(2, col).output(height);
        for (y, &f) in fit.iter().enumerate() {
            if (background.get(x as u32, y as u32) as i32) + 30 < f as i32 {
                mask.set(x as u32, y as u32, false);
            }
        }
    }
    // Rows: same with degree 4.
    for y in 0..height {
        let row = background.row(y as u32).to_vec();
        let fit = PolynomialLine::fit(4, row.iter().copied()).output(width);
        for x in 0..width {
            if (row[x] as i32) + 30 < fit[x] as i32 {
                mask.set(x as u32, y as u32, false);
            }
        }
    }

    let mut mask = erode_brick(&mask, (3, 3), BWColor::White);

    // Lines and columns with too few usable pixels are dropped entirely.
    for y in 0..rh {
        let n: u32 = mask.line(y).iter().map(|w| w.count_ones()).sum();
        if (n as usize) < width / 4 {
            mask.line_mut(y).fill(0);
        }
    }
    let cols = mask.column_counts();
    for (x, &n) in cols.iter().enumerate() {
        if (n as usize) < height / 4 {
            for y in 0..rh {
                mask.set(x as u32, y, false);
            }
        }
    }

    PolynomialSurface::fit(8, 5, &background, Some(&mask))
}

/// `RaiseAboveBackground`: `orig * 255 / background`, saturating to white where the pixel is
/// not darker than the background.
#[inline]
pub fn raise_above_background(orig: u8, background: u8) -> u8 {
    if background as i32 - (orig as i32) < 1 {
        return 0xff;
    }
    let (o, b) = (orig as u32, background as u32);
    ((o * 255 + b / 2) / b) as u8
}

/// Normalizes the illumination of `image` in place given a rendered background of equal size.
pub fn normalize_with_background(image: &mut GrayImage, background: &GrayImage) {
    assert_eq!(image.size(), background.size());
    for (p, &b) in image.data_mut().iter_mut().zip(background.data()) {
        *p = raise_above_background(*p, b);
    }
}

/// Full `normalizeIlluminationGray()`: estimates the background and divides it out.
pub fn normalize_illumination(
    image: &GrayImage,
    area_to_consider: Option<&[PointF]>,
) -> (GrayImage, PolynomialSurface) {
    let surface = estimate_background(image, area_to_consider);
    let bg = surface.render(image.width(), image.height());
    let mut out = image.clone();
    normalize_with_background(&mut out, &bg);
    (out, surface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_uneven_illumination() {
        // Background from 140 (left) to 240 (right) with dark text strokes everywhere.
        let (w, h) = (600u32, 400u32);
        let mut g = GrayImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let bg = 140.0 + 100.0 * x as f64 / w as f64;
                let text = (y % 40 < 6) && (x % 50 < 35) && y > 20 && y < 380;
                let v = if text { bg * 0.25 } else { bg };
                g.set(x, y, v as u8);
            }
        }
        let (n, _) = normalize_illumination(&g, None);
        // Background becomes (near) white on both sides, text stays dark.
        assert!(n.get(30, 30) > 235, "left bg {}", n.get(30, 30));
        assert!(n.get(570, 30) > 235, "right bg {}", n.get(570, 30));
        assert!(n.get(30, 41) < 100, "text {}", n.get(30, 41));
    }
}

//! Synthetic scans for tests, examples and benchmarks.

use scantailor_imageproc::transform::warp_rgb;
use scantailor_imageproc::{Affine2, PointF, RgbImage};

/// Tiny deterministic generator (an LCG), so samples are reproducible.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Text block of a page, in inches: `[left, top, right, bottom]`.
pub const LEFT_TEXT: [f64; 4] = [0.9, 0.9, 4.8, 7.6];
pub const RIGHT_TEXT: [f64; 4] = [6.2, 0.9, 10.1, 7.6];
/// Size of the spread, inches.
pub const SPREAD_SIZE: (f64, f64) = (11.0, 8.5);
/// Center of the gutter, inches from the left.
pub const GUTTER_X: f64 = 5.5;

/// An open book scanned at `dpi`: two pages of text-like lines, with the content rotated by
/// `angle` degrees clockwise, uneven lighting, a gutter shadow, a dark scanner border on the
/// left and a few specks. With `color`, the paper is cream and the right page has a picture.
pub fn spread(dpi: u32, angle: f64, color: bool) -> RgbImage {
    let d = dpi as f64;
    let (w, h) = (
        (SPREAD_SIZE.0 * d).round() as u32,
        (SPREAD_SIZE.1 * d).round() as u32,
    );
    let paper: [u8; 3] = if color {
        [236, 228, 205]
    } else {
        [232, 232, 232]
    };
    let ink: [u8; 3] = [28, 26, 30];
    let mut flat = RgbImage::filled(w, h, paper);
    let mut rng = Lcg(0x5ca7_7a11_0000_0001);

    let fill = |img: &mut RgbImage, x0: f64, y0: f64, x1: f64, y1: f64, c: [u8; 3]| {
        let (xa, ya) = (
            (x0 * d).round().max(0.0) as u32,
            (y0 * d).round().max(0.0) as u32,
        );
        let (xb, yb) = (
            ((x1 * d).round() as u32).min(w),
            ((y1 * d).round() as u32).min(h),
        );
        let row = w as usize * 3;
        let data = img.data_mut();
        for y in ya..yb {
            for x in xa..xb {
                let i = y as usize * row + x as usize * 3;
                data[i..i + 3].copy_from_slice(&c);
            }
        }
    };

    for (page, block) in [LEFT_TEXT, RIGHT_TEXT].into_iter().enumerate() {
        let [left, top, right, bottom] = block;
        let mut y = top;
        let mut line = 0;
        while y + 0.09 <= bottom + 1e-9 {
            // A picture in the middle of the right page.
            let in_picture = color && page == 1 && (2.5..4.3).contains(&y);
            if !in_picture {
                // Paragraph ends are shorter, but the block's left and right edges stay sharp.
                let end = if line % 9 == 8 {
                    left + (right - left) * 0.6
                } else {
                    right
                };
                let mut x = left;
                while x < end {
                    let word = (0.12 + rng.next() * 0.35).min(end - x);
                    if word > 0.04 {
                        fill(&mut flat, x, y, x + word, y + 0.09, ink);
                    }
                    x += word + 0.07;
                }
            }
            y += 0.17;
            line += 1;
        }
    }
    if color {
        let [left, _, right, _] = RIGHT_TEXT;
        for i in 0..20 {
            let t = i as f64 / 20.0;
            let c = [
                (40.0 + 160.0 * t) as u8,
                (90.0 + 60.0 * t) as u8,
                (200.0 - 120.0 * t) as u8,
            ];
            fill(
                &mut flat,
                left + (right - left) * t,
                2.55,
                left + (right - left) * (t + 0.05),
                4.2,
                c,
            );
        }
    }

    // Rotate the content around the center (positive = clockwise).
    let center = PointF::new(w as f64 / 2.0, h as f64 / 2.0);
    let rot = Affine2::rotate_deg_around(angle, center);
    let mut img = warp_rgb(
        &flat,
        &rot.inverse().unwrap_or(Affine2::IDENTITY),
        w,
        h,
        paper,
    );

    // Lighting, gutter shadow, scanner border.
    let row = w as usize * 3;
    let data = img.data_mut();
    for y in 0..h {
        for x in 0..w {
            let xi = x as f64 / d;
            let light = 1.0 - 0.18 * (x as f64 / w as f64) - 0.10 * (y as f64 / h as f64);
            let gutter = 1.0 - 0.22 * (-((xi - GUTTER_X) / 0.12).powi(2)).exp();
            let border = xi < 0.12;
            let i = y as usize * row + x as usize * 3;
            for c in &mut data[i..i + 3] {
                *c = if border {
                    22
                } else {
                    (*c as f64 * light * gutter).round().clamp(0.0, 255.0) as u8
                };
            }
        }
    }
    // Specks in the margins.
    for _ in 0..12 {
        let (sx, sy) = ((0.3 + rng.next() * 10.4) * d, (0.15 + rng.next() * 0.5) * d);
        let r = (d / 150.0).max(1.0) as u32;
        for y in sy as u32..(sy as u32 + r).min(h) {
            for x in sx as u32..(sx as u32 + r).min(w) {
                let i = y as usize * row + x as usize * 3;
                data[i..i + 3].copy_from_slice(&[20, 20, 20]);
            }
        }
    }
    img
}

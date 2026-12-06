//! Affine resampling of gray and RGB images (`transformToGray()` / `transform()`), plus
//! orthogonal rotations.
//!
//! Each destination pixel is inverse-mapped into the source and sampled with bilinear
//! interpolation; when the transform shrinks the image, an `n x n` grid of samples is averaged
//! (supersampling), which approximates the area mapping of the original without aliasing.
//! The GPU backend implements exactly the same sampling scheme.

use rayon::prelude::*;

use crate::geom::{Affine2, PointF};
use crate::gray::{GrayImage, RgbImage};

/// Supersampling factor for a destination->source transform.
pub fn supersampling(dst_to_src: &Affine2) -> u32 {
    let (sx, sy) = dst_to_src.axis_scales();
    (sx.max(sy).ceil() as u32).clamp(1, 8)
}

#[inline]
fn bilinear_gray(src: &[u8], w: usize, h: usize, x: f64, y: f64, outside: u8) -> f64 {
    // Pixel centers are at integer + 0.5.
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let ax = fx - x0;
    let ay = fy - y0;
    let (x0, y0) = (x0 as i64, y0 as i64);
    let px = |xx: i64, yy: i64| -> f64 {
        if xx < 0 || yy < 0 || xx >= w as i64 || yy >= h as i64 {
            outside as f64
        } else {
            src[yy as usize * w + xx as usize] as f64
        }
    };
    let top = px(x0, y0) * (1.0 - ax) + px(x0 + 1, y0) * ax;
    let bottom = px(x0, y0 + 1) * (1.0 - ax) + px(x0 + 1, y0 + 1) * ax;
    top * (1.0 - ay) + bottom * ay
}

/// Is the sample point inside the source image (with a half-pixel tolerance)?
#[inline]
fn inside(w: usize, h: usize, x: f64, y: f64) -> bool {
    x >= 0.0 && y >= 0.0 && x <= w as f64 && y <= h as f64
}

/// Resamples `src` into a `dst_w x dst_h` image. `dst_to_src` maps destination pixel
/// coordinates to source pixel coordinates. Points outside the source get `outside`.
pub fn warp_gray(
    src: &GrayImage,
    dst_to_src: &Affine2,
    dst_w: u32,
    dst_h: u32,
    outside: u8,
) -> GrayImage {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let n = supersampling(dst_to_src);
    let data = src.data();
    let mut out = vec![outside; dst_w as usize * dst_h as usize];
    let t = *dst_to_src;
    out.par_chunks_mut(dst_w.max(1) as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, o) in row.iter_mut().enumerate() {
                let mut acc = 0.0;
                for sy in 0..n {
                    for sx in 0..n {
                        let dx = x as f64 + (sx as f64 + 0.5) / n as f64;
                        let dy = y as f64 + (sy as f64 + 0.5) / n as f64;
                        let p = t.map(PointF::new(dx, dy));
                        acc += if inside(w, h, p.x, p.y) {
                            bilinear_gray(
                                data,
                                w,
                                h,
                                p.x.clamp(0.5, w as f64 - 0.5),
                                p.y.clamp(0.5, h as f64 - 0.5),
                                outside,
                            )
                        } else {
                            outside as f64
                        };
                    }
                }
                *o = (acc / (n * n) as f64).round().clamp(0.0, 255.0) as u8;
            }
        });
    GrayImage::from_raw(dst_w, dst_h, out)
}

/// RGB version of [`warp_gray`].
pub fn warp_rgb(
    src: &RgbImage,
    dst_to_src: &Affine2,
    dst_w: u32,
    dst_h: u32,
    outside: [u8; 3],
) -> RgbImage {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let n = supersampling(dst_to_src);
    let data = src.data();
    let mut out = vec![0u8; dst_w as usize * dst_h as usize * 3];
    let t = *dst_to_src;
    out.par_chunks_mut((dst_w.max(1) * 3) as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for x in 0..dst_w as usize {
                let mut acc = [0.0f64; 3];
                for sy in 0..n {
                    for sx in 0..n {
                        let dx = x as f64 + (sx as f64 + 0.5) / n as f64;
                        let dy = y as f64 + (sy as f64 + 0.5) / n as f64;
                        let p = t.map(PointF::new(dx, dy));
                        if inside(w, h, p.x, p.y) {
                            let (px, py) = (
                                p.x.clamp(0.5, w as f64 - 0.5) - 0.5,
                                p.y.clamp(0.5, h as f64 - 0.5) - 0.5,
                            );
                            let (x0, y0) = (px.floor() as usize, py.floor() as usize);
                            let (ax, ay) = (px - x0 as f64, py - y0 as f64);
                            let x1 = (x0 + 1).min(w - 1);
                            let y1 = (y0 + 1).min(h - 1);
                            for c in 0..3 {
                                let g = |xx: usize, yy: usize| data[(yy * w + xx) * 3 + c] as f64;
                                let top = g(x0, y0) * (1.0 - ax) + g(x1, y0) * ax;
                                let bottom = g(x0, y1) * (1.0 - ax) + g(x1, y1) * ax;
                                acc[c] += top * (1.0 - ay) + bottom * ay;
                            }
                        } else {
                            for c in 0..3 {
                                acc[c] += outside[c] as f64;
                            }
                        }
                    }
                }
                for c in 0..3 {
                    row[x * 3 + c] = (acc[c] / (n * n) as f64).round().clamp(0.0, 255.0) as u8;
                }
            }
        });
    RgbImage::from_raw(dst_w, dst_h, out)
}

/// Orthogonal rotation by a multiple of 90 degrees (clockwise on screen).
pub fn rotate_orthogonal_gray(src: &GrayImage, quarter_turns: u32) -> GrayImage {
    let (w, h) = src.size();
    match quarter_turns % 4 {
        0 => src.clone(),
        1 => {
            let mut out = GrayImage::new(h, w);
            for y in 0..h {
                for x in 0..w {
                    out.set(h - 1 - y, x, src.get(x, y));
                }
            }
            out
        }
        2 => {
            let mut d = src.data().to_vec();
            d.reverse();
            GrayImage::from_raw(w, h, d)
        }
        _ => {
            let mut out = GrayImage::new(h, w);
            for y in 0..h {
                for x in 0..w {
                    out.set(y, w - 1 - x, src.get(x, y));
                }
            }
            out
        }
    }
}

/// The affine transform corresponding to [`rotate_orthogonal_gray`] for an image of `(w, h)`.
pub fn orthogonal_rotation_transform(w: u32, h: u32, quarter_turns: u32) -> Affine2 {
    let (w, h) = (w as f64, h as f64);
    match quarter_turns % 4 {
        0 => Affine2::IDENTITY,
        // (x, y) -> (h - y, x)
        1 => Affine2 {
            a: 0.0,
            b: -1.0,
            c: h,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        },
        // (x, y) -> (w - x, h - y)
        2 => Affine2 {
            a: -1.0,
            b: 0.0,
            c: w,
            d: 0.0,
            e: -1.0,
            f: h,
        },
        // (x, y) -> (y, w - x)
        _ => Affine2 {
            a: 0.0,
            b: 1.0,
            c: 0.0,
            d: -1.0,
            e: 0.0,
            f: w,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_warp_is_lossless() {
        let mut g = GrayImage::new(17, 9);
        for (i, v) in g.data_mut().iter_mut().enumerate() {
            *v = (i * 13 % 256) as u8;
        }
        let r = warp_gray(&g, &Affine2::IDENTITY, 17, 9, 255);
        assert_eq!(r, g);
    }

    #[test]
    fn orthogonal_transform_matches_pixels() {
        let mut g = GrayImage::new(5, 3);
        for (i, v) in g.data_mut().iter_mut().enumerate() {
            *v = i as u8;
        }
        for q in 0..4 {
            let r = rotate_orthogonal_gray(&g, q);
            let t = orthogonal_rotation_transform(5, 3, q);
            for y in 0..3 {
                for x in 0..5 {
                    let p = t.map(PointF::new(x as f64 + 0.5, y as f64 + 0.5));
                    assert_eq!(
                        r.get(p.x.floor() as u32, p.y.floor() as u32),
                        g.get(x, y),
                        "q={q}"
                    );
                }
            }
        }
    }

    #[test]
    fn downscale_averages() {
        let mut g = GrayImage::filled(8, 8, 0);
        for y in 0..8 {
            for x in (0..8).step_by(2) {
                g.set(x, y, 255);
            }
        }
        let r = warp_gray(&g, &Affine2::scale(4.0, 4.0), 2, 2, 255);
        assert!(
            r.data().iter().all(|&v| (v as i32 - 128).abs() <= 2),
            "{:?}",
            r.data()
        );
    }
}

//! `RasterDewarper`: renders the dewarped image. Each output column is a generatrix of the
//! cylinder; each output pixel takes the area average (`sampleArea()`) of the bounding box of
//! its quadrilateral in the source image, in 1/32 pixel units. Unlike the original, a
//! quadrilateral smaller than a source pixel (an enlarged page) is interpolated bilinearly at
//! its middle, as the affine warp of the pages without dewarping does, rather than made blocky.

use rayon::prelude::*;

use super::geom::{Unsolvable, V2};
use super::surface::{CylindricalSurfaceDewarper, State};
use crate::geom::RectF;
use crate::gray::{GrayImage, RgbImage};

/// `sampleArea()` with the outside color: the average of the source pixels under the box
/// `[left, right) x [top, bottom)` (in 1/32 pixels), the part outside the image counting as
/// `outside`. `px(x, y, c)` reads channel `c` of a source pixel.
#[allow(clippy::too_many_arguments)]
fn sample_area<const C: usize>(
    px: &impl Fn(usize, usize, usize) -> u8,
    sw: i32,
    sh: i32,
    mut left: i32,
    mut top: i32,
    mut right: i32,
    mut bottom: i32,
    outside: [u8; C],
) -> [u8; C] {
    let footprint = (right - left) as u64 * (bottom - top) as u64;
    let mut src_left = left >> 5;
    let mut src_right = (right - 1) >> 5;
    let mut src_top = top >> 5;
    let mut src_bottom = (bottom - 1) >> 5;
    if src_bottom < 0 || src_right < 0 || src_left >= sw || src_top >= sh {
        return outside;
    }
    if src_top < 0 {
        src_top = 0;
        top = 0;
    }
    if src_bottom >= sh {
        src_bottom = sh - 1;
        bottom = sh << 5;
    }
    if src_left < 0 {
        src_left = 0;
        left = 0;
    }
    if src_right >= sw {
        src_right = sw - 1;
        right = sw << 5;
    }
    let width = (right - left) as u64;
    let height = (bottom - top) as u64;
    let src_area = width * height;
    let background_area = footprint - src_area;
    let mut accum = [0u64; C];
    if background_area > 0 {
        for c in 0..C {
            accum[c] += outside[c] as u64 * background_area;
        }
    }
    if src_top == src_bottom && src_left == src_right && background_area == 0 {
        return std::array::from_fn(|c| px(src_left as usize, src_top as usize, c));
    }
    let left_w = 32 - (left & 31) as u64;
    let right_w = (right - (src_right << 5)) as u64;
    let mut add_row = |y: i32, row_height: u64| {
        let y = y as usize;
        if src_left == src_right {
            for (c, a) in accum.iter_mut().enumerate() {
                *a += px(src_left as usize, y, c) as u64 * width * row_height;
            }
            return;
        }
        for (c, a) in accum.iter_mut().enumerate() {
            *a += px(src_left as usize, y, c) as u64 * left_w * row_height;
            for x in src_left + 1..src_right {
                *a += px(x as usize, y, c) as u64 * 32 * row_height;
            }
            *a += px(src_right as usize, y, c) as u64 * right_w * row_height;
        }
    };
    if src_top == src_bottom {
        add_row(src_top, height);
    } else {
        add_row(src_top, 32 - (top & 31) as u64);
        for y in src_top + 1..src_bottom {
            add_row(y, 32);
        }
        add_row(src_bottom, (bottom - (src_bottom << 5)) as u64);
    }
    let total = src_area + background_area;
    std::array::from_fn(|c| ((accum[c] + (total >> 1)) / total) as u8)
}

/// Bilinear interpolation at `(x, y)` (pixel centers at `+ 0.5`), as the affine warp samples:
/// `outside` beyond the edges of the image.
fn sample_bilinear<const C: usize>(
    px: &impl Fn(usize, usize, usize) -> u8,
    sw: i32,
    sh: i32,
    x: f32,
    y: f32,
    outside: [u8; C],
) -> [u8; C] {
    if !(x >= 0.0 && y >= 0.0 && x <= sw as f32 && y <= sh as f32) {
        return outside;
    }
    let fx = x.clamp(0.5, sw as f32 - 0.5) - 0.5;
    let fy = y.clamp(0.5, sh as f32 - 0.5) - 0.5;
    let (x0, y0) = (fx.floor(), fy.floor());
    let (ax, ay) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as usize, y0 as usize);
    let x1 = (x0 + 1).min(sw as usize - 1);
    let y1 = (y0 + 1).min(sh as usize - 1);
    std::array::from_fn(|c| {
        let top = px(x0, y0, c) as f32 * (1.0 - ax) + px(x1, y0, c) as f32 * ax;
        let bottom = px(x0, y1, c) as f32 * (1.0 - ax) + px(x1, y1, c) as f32 * ax;
        (top * (1.0 - ay) + bottom * ay).round().clamp(0.0, 255.0) as u8
    })
}

/// The grid points of output column `x` (its left edge), rows 0 to `h`, in source pixels.
fn grid_column(
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    x: u32,
    h: u32,
    state: &mut State,
) -> Result<Vec<[f32; 2]>, Unsolvable> {
    let model_x = (x as f64 - domain.x) / domain.w;
    let g = dewarper.map_generatrix(model_x, state)?;
    // As the fork, the homography and the points in single precision.
    let (a, b, c, d) = (
        g.pln2img.a as f32,
        g.pln2img.b as f32,
        g.pln2img.c as f32,
        g.pln2img.d as f32,
    );
    let origin = [g.img_line.p1.x as f32, g.img_line.p1.y as f32];
    let v = g.img_line.vector();
    let vec = [v.x as f32, v.y as f32];
    let top = domain.y as f32;
    let y_scale = (1.0 / domain.h) as f32;
    Ok((0..=h)
        .map(|y| {
            let model_y = (y as f32 - top) * y_scale;
            let t = (model_y * a + b) / (model_y * c + d);
            [origin[0] + vec[0] * t, origin[1] + vec[1] * t]
        })
        .collect())
}

/// Dewarps a source image of `C` channels per pixel into one of `w` x `h`: `domain` is the
/// rectangle of the output that the dewarped page (0 to 1 both ways) fills.
#[allow(clippy::too_many_arguments)]
fn dewarp_generic<const C: usize>(
    src: &[u8],
    sw: u32,
    sh: u32,
    w: u32,
    h: u32,
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    bg: [u8; C],
) -> Result<Vec<u8>, Unsolvable> {
    let stride = sw as usize * C;
    let px = |x: usize, y: usize, c: usize| src[y * stride + x * C + c];
    let (swi, shi) = (sw as i32, sh as i32);
    // Columns in chunks, each with its own search hints.
    const CHUNK: u32 = 64;
    let chunks: Vec<u32> = (0..w.div_ceil(CHUNK)).collect();
    let columns: Vec<Vec<[u8; C]>> = chunks
        .par_iter()
        .map(|&chunk| -> Result<Vec<Vec<[u8; C]>>, Unsolvable> {
            let x0 = chunk * CHUNK;
            let x1 = (x0 + CHUNK).min(w);
            let mut state = State::default();
            let mut prev = grid_column(dewarper, domain, x0, h, &mut state)?;
            let mut out = Vec::with_capacity((x1 - x0) as usize);
            for x in x0 + 1..=x1 {
                let next = grid_column(dewarper, domain, x, h, &mut state)?;
                let column = (0..h as usize)
                    .map(|y| {
                        let (l0, l1, r0, r1) = (prev[y], prev[y + 1], next[y], next[y + 1]);
                        let mid =
                            |a: [f32; 2], b: [f32; 2]| [16.0 * (a[0] + b[0]), 16.0 * (a[1] + b[1])];
                        let quad = [mid(l0, r0), mid(r0, r1), mid(r1, l1), mid(l0, l1)];
                        let (mut left, mut top) = (quad[0][0], quad[0][1]);
                        let (mut right, mut bottom) = (left, top);
                        for p in &quad[1..] {
                            if p[0] < left {
                                left = p[0];
                            } else if p[0] > right {
                                right = p[0];
                            }
                            if p[1] < top {
                                top = p[1];
                            } else if p[1] > bottom {
                                bottom = p[1];
                            }
                        }
                        let within = top >= -32.0 * 10000.0
                            && left >= -32.0 * 10000.0
                            && bottom <= 32.0 * (sh as f32 + 10000.0)
                            && right <= 32.0 * (sw as f32 + 10000.0);
                        if !within {
                            return bg;
                        }
                        let (l, r) = (left.floor() as i32, right.ceil() as i32);
                        let (t, b) = (top.floor() as i32, bottom.ceil() as i32);
                        if right - left < 32.0 && bottom - top < 32.0 {
                            // Smaller than a source pixel: enlarged, which areas would make
                            // blocky. Interpolated at the middle, as the affine warp does.
                            let (cx, cy) = (
                                (quad.iter().map(|p| p[0]).sum::<f32>()) / 128.0,
                                (quad.iter().map(|p| p[1]).sum::<f32>()) / 128.0,
                            );
                            sample_bilinear::<C>(&px, swi, shi, cx, cy, bg)
                        } else if r > l && b > t {
                            sample_area::<C>(&px, swi, shi, l, t, r, b, bg)
                        } else {
                            bg
                        }
                    })
                    .collect();
                out.push(column);
                prev = next;
            }
            Ok(out)
        })
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .flatten()
        .collect();
    let mut dst = vec![0u8; w as usize * h as usize * C];
    for (x, column) in columns.into_iter().enumerate() {
        for (y, v) in column.into_iter().enumerate() {
            let i = (y * w as usize + x) * C;
            dst[i..i + C].copy_from_slice(&v);
        }
    }
    Ok(dst)
}

/// Dewarps a gray image to `w` x `h` pixels; `domain` is where the dewarped page goes in the
/// output, `bg` the color of what lies outside the source. A white image for an empty domain.
pub fn dewarp_gray(
    src: &GrayImage,
    w: u32,
    h: u32,
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    bg: u8,
) -> Result<GrayImage, Unsolvable> {
    if domain.is_empty() || src.width() == 0 || src.height() == 0 {
        return Ok(GrayImage::filled(w, h, 0xff));
    }
    let data = dewarp_generic::<1>(
        src.data(),
        src.width(),
        src.height(),
        w,
        h,
        dewarper,
        domain,
        [bg],
    )?;
    Ok(GrayImage::from_raw(w, h, data))
}

/// Dewarps a color image, as [`dewarp_gray`].
pub fn dewarp_rgb(
    src: &RgbImage,
    w: u32,
    h: u32,
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    bg: [u8; 3],
) -> Result<RgbImage, Unsolvable> {
    if domain.is_empty() || src.width() == 0 || src.height() == 0 {
        return Ok(RgbImage::filled(w, h, [0xff; 3]));
    }
    let data = dewarp_generic::<3>(
        src.data(),
        src.width(),
        src.height(),
        w,
        h,
        dewarper,
        domain,
        bg,
    )?;
    Ok(RgbImage::from_raw(w, h, data))
}

/// The point of the output that a source point goes to, for the dewarper and its domain (the
/// inverse of the rendering, `DewarpingPointMapper` without its rotation).
pub fn source_to_output(
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    p: V2,
) -> Result<V2, Unsolvable> {
    let crv = dewarper.map_to_dewarped_space(p)?;
    Ok(V2::new(
        domain.x + crv.x * domain.w,
        domain.y + crv.y * domain.h,
    ))
}

/// The point of the source that an output point comes from.
pub fn output_to_source(
    dewarper: &CylindricalSurfaceDewarper,
    domain: &RectF,
    p: V2,
) -> Result<V2, Unsolvable> {
    let crv = V2::new((p.x - domain.x) / domain.w, (p.y - domain.y) / domain.h);
    dewarper.map_to_warped_space(crv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> GrayImage {
        let data = (0..h)
            .flat_map(|y| (0..w).map(move |x| if (x / 8 + y / 8) % 2 == 0 { 30 } else { 220 }))
            .collect();
        GrayImage::from_raw(w, h, data)
    }

    #[test]
    fn a_flat_model_over_the_whole_image_copies_it() {
        let src = checker(64, 48);
        let top = [V2::new(0.0, 0.0), V2::new(64.0, 0.0)];
        let bottom = [V2::new(0.0, 48.0), V2::new(64.0, 48.0)];
        let d = CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).unwrap();
        let domain = RectF::new(0.0, 0.0, 64.0, 48.0);
        let out = dewarp_gray(&src, 64, 48, &d, &domain, 255).unwrap();
        assert_eq!(out, src);
        let rgb = RgbImage::from_raw(
            64,
            48,
            src.data()
                .iter()
                .flat_map(|&v| [v, v / 2, 255 - v])
                .collect(),
        );
        assert_eq!(
            dewarp_rgb(&rgb, 64, 48, &d, &domain, [255; 3]).unwrap(),
            rgb
        );
    }

    #[test]
    fn enlarged_pages_are_interpolated() {
        // A step from 0 to 200 at x = 10, doubled: the edge is a ramp, as the affine warp makes.
        let src = GrayImage::from_raw(
            20,
            4,
            (0..80).map(|i| if i % 20 < 10 { 0 } else { 200 }).collect(),
        );
        let top = [V2::new(0.0, 0.0), V2::new(20.0, 0.0)];
        let bottom = [V2::new(0.0, 4.0), V2::new(20.0, 4.0)];
        let d = CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).unwrap();
        let out = dewarp_gray(&src, 40, 8, &d, &RectF::new(0.0, 0.0, 40.0, 8.0), 255).unwrap();
        let warped =
            crate::transform::warp_gray(&src, &crate::geom::Affine2::scale(0.5, 0.5), 40, 8, 255);
        assert_eq!(out, warped);
        assert_eq!(
            (
                out.get(18, 3),
                out.get(19, 3),
                out.get(20, 3),
                out.get(21, 3)
            ),
            (0, 50, 150, 200)
        );
    }

    #[test]
    fn a_smaller_domain_scales_and_the_rest_is_background() {
        let src = GrayImage::filled(40, 40, 100);
        let top = [V2::new(0.0, 0.0), V2::new(40.0, 0.0)];
        let bottom = [V2::new(0.0, 40.0), V2::new(40.0, 40.0)];
        let d = CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).unwrap();
        // The page goes to the middle 20 x 20 of an 80 x 80 output; outside it the samples come
        // from beyond the source, which is background.
        let domain = RectF::new(30.0, 30.0, 20.0, 20.0);
        let out = dewarp_gray(&src, 80, 80, &d, &domain, 255).unwrap();
        assert_eq!(out.get(40, 40), 100);
        assert_eq!(out.get(5, 5), 255);
        let p = source_to_output(&d, &domain, V2::new(20.0, 20.0)).unwrap();
        assert!((p - V2::new(40.0, 40.0)).norm() < 1e-9);
        let q = output_to_source(&d, &domain, p).unwrap();
        assert!((q - V2::new(20.0, 20.0)).norm() < 1e-6);
    }
}

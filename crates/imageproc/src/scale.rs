//! Resampling helpers: `scaleToGray` (area averaging) and `upscaleIntegerTimes`.

use rayon::prelude::*;

use crate::binary::{BWColor, BinaryImage};
use crate::gray::GrayImage;

/// For each destination index, the source span `[start, end)` it covers in source units.
fn spans(src: usize, dst: usize) -> Vec<(f64, f64)> {
    let r = src as f64 / dst as f64;
    (0..dst)
        .map(|i| (i as f64 * r, (i + 1) as f64 * r))
        .collect()
}

/// Weights of the source pixels covered by `[a, b)`.
fn coverage(a: f64, b: f64, src: usize) -> Vec<(usize, f64)> {
    let mut out = Vec::new();
    let first = a.floor() as usize;
    let last = (b.ceil() as usize).min(src);
    for i in first..last {
        let lo = a.max(i as f64);
        let hi = b.min(i as f64 + 1.0);
        if hi > lo {
            out.push((i, hi - lo));
        }
    }
    if out.is_empty() {
        out.push((first.min(src - 1), 1.0));
    }
    out
}

/// Area-averaging resampling (exact box filter). Used for both shrinking and enlarging.
pub fn scale_to_gray(src: &GrayImage, w: u32, h: u32) -> GrayImage {
    if src.is_empty() || w == 0 || h == 0 {
        return GrayImage::filled(w, h, 255);
    }
    if src.size() == (w, h) {
        return src.clone();
    }
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let xcov: Vec<Vec<(usize, f64)>> = spans(sw, w as usize)
        .into_iter()
        .map(|(a, b)| coverage(a, b, sw))
        .collect();
    let ycov: Vec<Vec<(usize, f64)>> = spans(sh, h as usize)
        .into_iter()
        .map(|(a, b)| coverage(a, b, sh))
        .collect();
    // Horizontal pass into f32 rows, then vertical.
    let rows: Vec<Vec<f32>> = (0..sh)
        .into_par_iter()
        .map(|y| {
            let row = src.row(y as u32);
            xcov.iter()
                .map(|cov| {
                    let (s, wsum) = cov.iter().fold((0.0f64, 0.0f64), |(s, ws), &(i, wt)| {
                        (s + row[i] as f64 * wt, ws + wt)
                    });
                    (s / wsum) as f32
                })
                .collect()
        })
        .collect();
    let mut out = vec![0u8; w as usize * h as usize];
    out.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, orow)| {
            let cov = &ycov[y];
            let wsum: f64 = cov.iter().map(|&(_, wt)| wt).sum();
            for (x, o) in orow.iter_mut().enumerate() {
                let s: f64 = cov.iter().map(|&(i, wt)| rows[i][x] as f64 * wt).sum();
                *o = (s / wsum).round().clamp(0.0, 255.0) as u8;
            }
        });
    GrayImage::from_raw(w, h, out)
}

/// Size that fits within `(max_w, max_h)` keeping the aspect ratio (`QSize::scale(...,
/// Qt::KeepAspectRatio)`), possibly enlarging.
pub fn fit_size(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    let rw = max_w as f64 / w as f64;
    let rh = max_h as f64 / h as f64;
    let r = rw.min(rh);
    (
        ((w as f64 * r).round() as u32).max(1),
        ((h as f64 * r).round() as u32).max(1),
    )
}

/// Each pixel becomes an `sx x sy` block where `sx = target_w / src_w` (integer division);
/// any leftover area is filled with `padding`. Port of `upscaleIntegerTimes`.
pub fn upscale_integer_times(
    src: &BinaryImage,
    target_w: u32,
    target_h: u32,
    padding: BWColor,
) -> BinaryImage {
    let mut dst = BinaryImage::filled(target_w, target_h, padding);
    if src.is_empty() {
        return dst;
    }
    let sx = (target_w / src.width()).max(1);
    let sy = (target_h / src.height()).max(1);
    for y in 0..target_h.min(src.height() * sy) {
        for x in 0..target_w.min(src.width() * sx) {
            dst.set(x, y, src.get(x / sx, y / sy));
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn area_average_halves() {
        let mut g = GrayImage::new(4, 2);
        g.data_mut()
            .copy_from_slice(&[0, 100, 200, 200, 0, 100, 200, 200]);
        let s = scale_to_gray(&g, 2, 1);
        assert_eq!(s.data(), &[50, 200]);
    }

    #[test]
    fn fit_size_keeps_aspect() {
        assert_eq!(fit_size(1000, 500, 300, 300), (300, 150));
        assert_eq!(fit_size(100, 200, 300, 300), (150, 300));
    }
}

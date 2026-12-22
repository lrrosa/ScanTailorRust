//! Gaussian blur of gray images. Port of `gaussBlur()` from `imageproc/GaussBlur` (as found in
//! the scantailor-experimental fork, where several threshold methods use it).
//!
//! It is the recursive filter of I. T. Young and L. J. van Vliet, "Recursive implementation of
//! the Gaussian filter" (Signal Processing 44, 1995): a causal and an anti-causal third-order
//! pass down every column, then along every row, so the cost per pixel does not depend on the
//! standard deviation. Like the original it assumes that the image continues with its edge values
//! before the first column and row, and with what the causal pass gives there after the last ones
//! (so that a dark line at that edge does not count as a dark area beyond it), and rounds the
//! result to the nearest gray level. The original computes in `f32`, too little for
//! large deviations: the gain of a pass falls with their cube, and is lost to rounding from about
//! 100 on (a flat image changed its level). Here the passes are in `f64`, with coefficients that
//! fit together (see [`FilterParams::new`]).

use rayon::prelude::*;

use crate::gray::GrayImage;

/// Columns filtered together by one worker in the vertical pass.
const STRIP: usize = 64;

/// Coefficients of the recursive filter (`gauss_blur_impl::FilterParams`).
#[derive(Clone, Copy, Debug)]
struct FilterParams {
    a1: f64,
    a2: f64,
    a3: f64,
    /// `1 / B`: the steady-state gain of one pass, used for the initial conditions.
    a: f64,
    b: f64,
}

impl FilterParams {
    fn new(sigma: f32) -> Self {
        let q = sigma_to_q(sigma as f64);
        // Formula 8c of the paper: the terms of `m0 + m1 (1 - 1/z) + m2 (1 - 1/z)^2 + m3 (1 -
        // 1/z)^3`. The paper rounds each to six digits (2.85619 for twice 1.4281), and what is
        // left over grows with `q^2`: it narrowed a deviation of 300 to about 200.
        let m0 = 1.57825;
        let m1 = 2.44413 * q;
        let m2 = 1.4281 * q * q;
        let m3 = 0.422205 * q * q * q;
        let b0 = m0 + m1 + m2 + m3;
        let b1 = m1 + 2.0 * m2 + 3.0 * m3;
        let b2 = -m2 - 3.0 * m3;
        let b3 = m3;
        let (a1, a2, a3) = (b1 / b0, b2 / b0, b3 / b0);
        let b = 1.0 - (a1 + a2 + a3);
        Self {
            a1,
            a2,
            a3,
            a: 1.0 / b,
            b,
        }
    }
}

/// Formula 11b of the paper.
fn sigma_to_q(sigma: f64) -> f64 {
    if sigma >= 2.5 {
        0.98711 * sigma - 0.9633
    } else {
        3.97156 - 4.14554 * (1.0 - 0.26891 * sigma.max(0.5)).sqrt()
    }
}

/// `RoundAndClipValueConv<uint8_t>`.
#[inline]
fn round_clip(v: f32) -> u8 {
    if v < 0.0 {
        0
    } else if v > 255.0 {
        255
    } else {
        (v as f64 + 0.5).floor() as u8
    }
}

/// Blurs `src` with a Gaussian of standard deviation `h_sigma` horizontally and `v_sigma`
/// vertically (`gaussBlur()`). Standard deviations below 0.5 act as 0.5, unless both are below
/// 0.01, which returns the image unchanged.
pub fn gauss_blur(src: &GrayImage, h_sigma: f32, v_sigma: f32) -> GrayImage {
    let (w, h) = (src.width() as usize, src.height() as usize);
    if w == 0 || h == 0 || (h_sigma < 1e-2 && v_sigma < 1e-2) {
        assert!(
            h_sigma >= 0.0 && v_sigma >= 0.0,
            "gauss_blur: the standard deviation can't be negative"
        );
        return src.clone();
    }
    let out = blur_generic(src.data(), w, h, h_sigma, v_sigma, |v| v as f32, round_clip);
    GrayImage::from_raw(src.width(), src.height(), out)
}

/// Blurs a grid of `w` x `h` floats (row-major) as [`gauss_blur`] does a gray image
/// (`gaussBlurGeneric()` on floats), without rounding.
pub fn gauss_blur_f32(src: &[f32], w: usize, h: usize, h_sigma: f32, v_sigma: f32) -> Vec<f32> {
    if w == 0 || h == 0 || (h_sigma < 1e-2 && v_sigma < 1e-2) {
        return src.to_vec();
    }
    blur_generic(src, w, h, h_sigma, v_sigma, |v| v, |v| v)
}

fn blur_generic<I: Copy + Sync, O: Copy + Default + Send>(
    src: &[I],
    w: usize,
    h: usize,
    h_sigma: f32,
    v_sigma: f32,
    read: impl Fn(I) -> f32 + Sync,
    write: impl Fn(f32) -> O + Sync,
) -> Vec<O> {
    assert!(
        h_sigma >= 0.0 && v_sigma >= 0.0,
        "gauss_blur: the standard deviation can't be negative"
    );
    let row = |y: usize| &src[y * w..(y + 1) * w];

    // Vertical pass. Each strip of columns is filtered in a buffer of `h + 6` rows of the strip's
    // width: three rows of initial conditions on each side. The forward pass fills it, the
    // backward pass overwrites it in place, and the rows in between, scaled by `B^2`, are the
    // strip's part of the intermediate image.
    let pv = FilterParams::new(v_sigma);
    let vb2 = pv.b * pv.b;
    let strips: Vec<Vec<f32>> = (0..w.div_ceil(STRIP))
        .into_par_iter()
        .map_init(Vec::new, |buf: &mut Vec<f64>, s| {
            let x0 = s * STRIP;
            let sw = STRIP.min(w - x0);
            buf.resize((h + 6) * sw, 0.0);
            let first = &row(0)[x0..x0 + sw];
            for r in 0..3 {
                for (b, &v) in buf[r * sw..(r + 1) * sw].iter_mut().zip(first) {
                    *b = read(v) as f64 * pv.a;
                }
            }
            for y in 0..h {
                let input = &row(y)[x0..x0 + sw];
                let (done, rest) = buf.split_at_mut((y + 3) * sw);
                let (w3, w2, w1) = (
                    &done[y * sw..],
                    &done[(y + 1) * sw..],
                    &done[(y + 2) * sw..],
                );
                for (i, out) in rest[..sw].iter_mut().enumerate() {
                    *out = read(input[i]) as f64 + pv.a1 * w1[i] + pv.a2 * w2[i] + pv.a3 * w3[i];
                }
            }
            let (body, tail) = buf.split_at_mut((h + 3) * sw);
            let last = &body[(h + 2) * sw..];
            for r in 0..3 {
                for (t, &v) in tail[r * sw..(r + 1) * sw].iter_mut().zip(last) {
                    *t = v * pv.a;
                }
            }
            for y in (0..h).rev() {
                let (head, next) = buf.split_at_mut((y + 4) * sw);
                let cur = &mut head[(y + 3) * sw..];
                let (n1, n2, n3) = (&next[..sw], &next[sw..2 * sw], &next[2 * sw..3 * sw]);
                for (i, c) in cur.iter_mut().enumerate() {
                    *c = *c + pv.a1 * n1[i] + pv.a2 * n2[i] + pv.a3 * n3[i];
                }
            }
            let done = &buf[3 * sw..(h + 3) * sw];
            done.iter().map(|&v| (v * vb2) as f32).collect()
        })
        .collect();

    // Horizontal pass, row by row, from the intermediate image.
    let ph = FilterParams::new(h_sigma);
    let hb2 = ph.b * ph.b;
    let mut out = vec![O::default(); w * h];
    out.par_chunks_mut(w).enumerate().for_each_init(
        || (vec![0f64; w], vec![0f64; w + 6]),
        |(line, wbuf), (y, out_row)| {
            for (s, strip) in strips.iter().enumerate() {
                let x0 = s * STRIP;
                let sw = STRIP.min(w - x0);
                let row = &strip[y * sw..(y + 1) * sw];
                for (l, &v) in line[x0..x0 + sw].iter_mut().zip(row) {
                    *l = v as f64;
                }
            }
            let first = line[0] * ph.a;
            wbuf[..3].fill(first);
            for x in 0..w {
                wbuf[x + 3] = line[x] + ph.a1 * wbuf[x + 2] + ph.a2 * wbuf[x + 1] + ph.a3 * wbuf[x];
            }
            let last = wbuf[w + 2] * ph.a;
            wbuf[w + 3..].fill(last);
            for x in (0..w).rev() {
                let v =
                    wbuf[x + 3] + ph.a1 * wbuf[x + 4] + ph.a2 * wbuf[x + 5] + ph.a3 * wbuf[x + 6];
                wbuf[x + 3] = v;
                out_row[x] = write((v * hb2) as f32);
            }
        },
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Standard normal cumulative distribution (Abramowitz-Stegun 7.1.26 for erf).
    fn phi(z: f64) -> f64 {
        let x = z.abs() / std::f64::consts::SQRT_2;
        let t = 1.0 / (1.0 + 0.3275911 * x);
        let erf = 1.0
            - t * (0.254829592
                + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429))))
                * (-x * x).exp();
        if z >= 0.0 {
            0.5 * (1.0 + erf)
        } else {
            0.5 * (1.0 - erf)
        }
    }

    #[test]
    fn floats_blur_as_gray_levels() {
        let mut g = GrayImage::new(60, 40);
        for y in 10..30 {
            for x in 20..45 {
                g.set(x, y, 200);
            }
        }
        let f: Vec<f32> = g.data().iter().map(|&v| v as f32).collect();
        let bf = gauss_blur_f32(&f, 60, 40, 3.0, 5.0);
        let bg = gauss_blur(&g, 3.0, 5.0);
        for (a, &b) in bf.iter().zip(bg.data()) {
            assert!((a - b as f32).abs() <= 0.5 + 1e-3);
        }
        assert_eq!(gauss_blur_f32(&f, 60, 40, 0.0, 0.0), f);
    }

    #[test]
    fn keeps_flat_images() {
        let g = GrayImage::filled(150, 70, 173);
        assert_eq!(gauss_blur(&g, 7.0, 7.0), g);
        assert_eq!(gauss_blur(&g, 0.0, 0.0), g);
    }

    /// The gain of one pass falls with the cube of the deviation: it must not be lost to rounding
    /// for the large ones that wide windows give.
    #[test]
    fn large_deviations_keep_the_levels() {
        for sigma in [30.0f32, 100.0, 300.0, 1000.0] {
            let flat = GrayImage::filled(90, 1500, 173);
            assert_eq!(gauss_blur(&flat, sigma, sigma), flat, "sigma {sigma}");
            // Half black, half white: in the middle, far from the ends, half way between them.
            let (w, h) = (10001u32, 3u32);
            let mut g = GrayImage::new(w, h);
            for y in 0..h {
                g.set(w / 2, y, 128);
                for x in w / 2 + 1..w {
                    g.set(x, y, 255);
                }
            }
            let b = gauss_blur(&g, sigma, sigma);
            let middle = b.get(w / 2, 1);
            assert!(middle.abs_diff(128) <= 1, "sigma {sigma}: {middle}");
            for d in [sigma as u32 / 2, sigma as u32] {
                let expected = 255.0 * phi(d as f64 / sigma as f64);
                let got = b.get(w / 2 + d, 1) as f64;
                assert!(
                    (got - expected).abs() <= 6.0,
                    "sigma {sigma}, {d} pixels away: {got} vs {expected:.1}"
                );
            }
        }
    }

    #[test]
    fn step_edge_follows_the_normal_cdf() {
        // A vertical edge between 0 and 255 at x = 100 (plus a few rows, which a flat column
        // leaves alone but for rounding). The blurred profile is about
        // 255 * Phi((x + 0.5 - 100) / sigma): the recursive filter is an approximation, off by
        // up to 3.3 levels here, and by up to 7 for deviations below 2.5 (the same errors as
        // an independent implementation of the paper's filter).
        let (w, h) = (200u32, 9u32);
        let mut g = GrayImage::new(w, h);
        for y in 0..h {
            for x in 100..w {
                g.set(x, y, 255);
            }
        }
        for sigma in [1.5f32, 4.0, 10.0] {
            let tolerance = if sigma < 2.5 { 7.5 } else { 3.5 };
            let b = gauss_blur(&g, sigma, sigma);
            for x in 40..160u32 {
                let expected = 255.0 * phi((x as f64 + 0.5 - 100.0) / sigma as f64);
                let got = b.get(x, 4) as f64;
                assert!(
                    (got - expected).abs() <= tolerance,
                    "sigma {sigma}, x {x}: {got} vs {expected:.1}"
                );
                assert!(b.get(x, 0).abs_diff(b.get(x, h - 1)) <= 1);
            }
        }
    }

    #[test]
    fn spreads_like_a_gaussian_in_both_directions() {
        // The blur of a bright square keeps its total brightness and is symmetric.
        let mut g = GrayImage::new(121, 121);
        for y in 55..66 {
            for x in 55..66 {
                g.set(x, y, 200);
            }
        }
        let b = gauss_blur(&g, 6.0, 6.0);
        let sum = |img: &GrayImage| img.data().iter().map(|&v| v as f64).sum::<f64>();
        let rel = (sum(&b) - sum(&g)).abs() / sum(&g);
        assert!(rel < 0.02, "brightness changed by {:.1}%", rel * 100.0);
        for (dx, dy) in [(0, 9), (9, 0), (7, 7)] {
            let a = b.get(60 + dx, 60 + dy) as i32;
            let c = b.get(60 - dx, 60 - dy) as i32;
            assert!((a - c).abs() <= 1, "asymmetric at ({dx}, {dy}): {a} vs {c}");
        }
        assert!(b.get(60, 60) < 200 && b.get(60, 60) > b.get(60, 72));
    }
}

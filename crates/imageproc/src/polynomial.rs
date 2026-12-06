//! Least-squares polynomial fitting of image data. Port of `imageproc/PolynomialLine` and
//! `imageproc/PolynomialSurface`.
//!
//! A Legendre basis on normalized coordinates is used instead of raw monomials: the fitted
//! function is the same, but the normal equations are far better conditioned, which matters for
//! the degree 8x5 surface used by background estimation.

use rayon::prelude::*;

use crate::binary::BinaryImage;
use crate::gray::GrayImage;

/// Values of the Legendre polynomials `P_0..=P_degree` at `t`.
pub fn legendre(t: f64, degree: usize, out: &mut [f64]) {
    out[0] = 1.0;
    if degree >= 1 {
        out[1] = t;
    }
    for n in 1..degree {
        out[n + 1] = ((2 * n + 1) as f64 * t * out[n] - n as f64 * out[n - 1]) / (n + 1) as f64;
    }
}

/// Maps pixel index `i` of `n` (pixel centers) to `[-1, 1]`.
#[inline]
pub fn normalized(i: usize, n: usize) -> f64 {
    2.0 * (i as f64 + 0.5) / n.max(1) as f64 - 1.0
}

/// Solves the symmetric positive (semi-)definite system `a * x = b` with Cholesky after a tiny
/// ridge regularization. `a` is row-major `n x n`.
fn solve_spd(mut a: Vec<f64>, mut b: Vec<f64>, n: usize) -> Vec<f64> {
    let max_diag = (0..n).map(|i| a[i * n + i]).fold(0.0f64, f64::max);
    let ridge = 1e-12 * max_diag.max(1e-300);
    for i in 0..n {
        a[i * n + i] += ridge;
    }
    // In-place Cholesky: a = L * L^T.
    for j in 0..n {
        let mut d = a[j * n + j];
        for k in 0..j {
            d -= a[j * n + k] * a[j * n + k];
        }
        let d = if d > 0.0 { d.sqrt() } else { 1e-150 };
        a[j * n + j] = d;
        for i in j + 1..n {
            let mut s = a[i * n + j];
            for k in 0..j {
                s -= a[i * n + k] * a[j * n + k];
            }
            a[i * n + j] = s / d;
        }
    }
    for i in 0..n {
        let mut s = b[i];
        for k in 0..i {
            s -= a[i * n + k] * b[k];
        }
        b[i] = s / a[i * n + i];
    }
    for i in (0..n).rev() {
        let mut s = b[i];
        for k in i + 1..n {
            s -= a[k * n + i] * b[k];
        }
        b[i] = s / a[i * n + i];
    }
    b
}

/// A polynomial fitted to a sequence of samples.
#[derive(Clone, Debug)]
pub struct PolynomialLine {
    coeffs: Vec<f64>,
}

impl PolynomialLine {
    /// Fits a polynomial of the given degree to `values` (sample `i` at position `i`).
    pub fn fit(degree: usize, values: impl ExactSizeIterator<Item = u8>) -> Self {
        let n = values.len();
        let degree = degree.min(n.saturating_sub(1));
        let m = degree + 1;
        let mut ata = vec![0.0; m * m];
        let mut atb = vec![0.0; m];
        let mut p = vec![0.0; m];
        for (i, v) in values.enumerate() {
            legendre(normalized(i, n), degree, &mut p);
            for r in 0..m {
                atb[r] += p[r] * v as f64;
                for c in 0..m {
                    ata[r * m + c] += p[r] * p[c];
                }
            }
        }
        if n == 0 {
            return Self { coeffs: vec![0.0] };
        }
        Self {
            coeffs: solve_spd(ata, atb, m),
        }
    }

    /// Writes the fitted values, rounded and clamped to `0..=255`, for `n` positions.
    pub fn output(&self, n: usize) -> Vec<u8> {
        let degree = self.coeffs.len() - 1;
        let mut p = vec![0.0; degree + 1];
        (0..n)
            .map(|i| {
                legendre(normalized(i, n), degree, &mut p);
                let v: f64 = self.coeffs.iter().zip(&p).map(|(c, p)| c * p).sum();
                v.round().clamp(0.0, 255.0) as u8
            })
            .collect()
    }
}

/// A 2D polynomial `sum c[j][i] * P_i(x) * P_j(y)` in normalized coordinates, so it can be
/// rendered at any resolution.
#[derive(Clone, Debug, PartialEq)]
pub struct PolynomialSurface {
    pub hor_degree: usize,
    pub vert_degree: usize,
    /// Row-major `(vert_degree + 1) x (hor_degree + 1)`.
    pub coeffs: Vec<f64>,
}

impl PolynomialSurface {
    pub fn constant(value: f64) -> Self {
        Self {
            hor_degree: 0,
            vert_degree: 0,
            coeffs: vec![value],
        }
    }

    /// Fits the surface to the pixels of `image` that are black in `mask` (all pixels if `None`).
    /// Degrees are reduced when there are too few samples, as the original does.
    pub fn fit(
        hor_degree: usize,
        vert_degree: usize,
        image: &GrayImage,
        mask: Option<&BinaryImage>,
    ) -> Self {
        let (w, h) = (image.width() as usize, image.height() as usize);
        if let Some(m) = mask {
            assert_eq!(
                m.size(),
                image.size(),
                "PolynomialSurface: mask size mismatch"
            );
        }
        let samples: u64 = match mask {
            Some(m) => m.count_black(),
            None => (w * h) as u64,
        };
        if samples == 0 {
            let mean = if w * h == 0 {
                255.0
            } else {
                image.data().iter().map(|&v| v as f64).sum::<f64>() / (w * h) as f64
            };
            return Self::constant(mean);
        }
        let (mut hd, mut vd) = (
            hor_degree.min(w.saturating_sub(1)),
            vert_degree.min(h.saturating_sub(1)),
        );
        while ((hd + 1) * (vd + 1)) as u64 * 2 > samples && (hd > 0 || vd > 0) {
            if hd >= vd { hd -= 1 } else { vd -= 1 }
        }
        let (mx, my) = (hd + 1, vd + 1);
        let n = mx * my;
        // Basis values per column and per row.
        let mut px = vec![0.0; w * mx];
        for x in 0..w {
            legendre(normalized(x, w), hd, &mut px[x * mx..(x + 1) * mx]);
        }
        let mut py = vec![0.0; h * my];
        for y in 0..h {
            legendre(normalized(y, h), vd, &mut py[y * my..(y + 1) * my]);
        }
        // Per-row partial sums, combined with the row basis values (separable accumulation).
        let (ata, atb) = (0..h)
            .into_par_iter()
            .fold(
                || (vec![0.0; n * n], vec![0.0; n]),
                |(mut ata, mut atb), y| {
                    let mut s = vec![0.0; mx * mx];
                    let mut bx = vec![0.0; mx];
                    let row = image.row(y as u32);
                    let line = mask.map(|m| m.line(y as u32));
                    let mut any = false;
                    for x in 0..w {
                        if let Some(l) = line
                            && l[x >> 5] & ((1u32 << 31) >> (x & 31)) == 0
                        {
                            continue;
                        }
                        any = true;
                        let p = &px[x * mx..(x + 1) * mx];
                        let v = row[x] as f64;
                        for i in 0..mx {
                            bx[i] += v * p[i];
                            for k in 0..mx {
                                s[i * mx + k] += p[i] * p[k];
                            }
                        }
                    }
                    if !any {
                        return (ata, atb);
                    }
                    let q = &py[y * my..(y + 1) * my];
                    for j in 0..my {
                        for i in 0..mx {
                            let r = j * mx + i;
                            atb[r] += q[j] * bx[i];
                            for l in 0..my {
                                let qq = q[j] * q[l];
                                for k in 0..mx {
                                    ata[r * n + l * mx + k] += qq * s[i * mx + k];
                                }
                            }
                        }
                    }
                    (ata, atb)
                },
            )
            .reduce(
                || (vec![0.0; n * n], vec![0.0; n]),
                |(mut a1, mut b1), (a2, b2)| {
                    a1.iter_mut().zip(&a2).for_each(|(a, b)| *a += b);
                    b1.iter_mut().zip(&b2).for_each(|(a, b)| *a += b);
                    (a1, b1)
                },
            );
        Self {
            hor_degree: hd,
            vert_degree: vd,
            coeffs: solve_spd(ata, atb, n),
        }
    }

    /// Value at normalized coordinates `(tx, ty)` in `[-1, 1]`.
    pub fn eval(&self, tx: f64, ty: f64) -> f64 {
        let (mx, my) = (self.hor_degree + 1, self.vert_degree + 1);
        let mut px = vec![0.0; mx];
        let mut py = vec![0.0; my];
        legendre(tx, self.hor_degree, &mut px);
        legendre(ty, self.vert_degree, &mut py);
        let mut v = 0.0;
        for j in 0..my {
            for i in 0..mx {
                v += self.coeffs[j * mx + i] * px[i] * py[j];
            }
        }
        v
    }

    /// Renders the surface at the given size, rounding and clamping to `0..=255`.
    pub fn render(&self, w: u32, h: u32) -> GrayImage {
        let (wu, hu) = (w as usize, h as usize);
        let (mx, my) = (self.hor_degree + 1, self.vert_degree + 1);
        let mut px = vec![0.0; wu * mx];
        for x in 0..wu {
            legendre(
                normalized(x, wu),
                self.hor_degree,
                &mut px[x * mx..(x + 1) * mx],
            );
        }
        let mut out = vec![0u8; wu * hu];
        out.par_chunks_mut(wu.max(1))
            .enumerate()
            .for_each(|(y, row)| {
                let mut py = vec![0.0; my];
                legendre(normalized(y, hu), self.vert_degree, &mut py);
                let r: Vec<f64> = (0..mx)
                    .map(|i| (0..my).map(|j| self.coeffs[j * mx + i] * py[j]).sum())
                    .collect();
                for (x, o) in row.iter_mut().enumerate() {
                    let p = &px[x * mx..(x + 1) * mx];
                    let v: f64 = r.iter().zip(p).map(|(a, b)| a * b).sum();
                    *o = v.round().clamp(0.0, 255.0) as u8;
                }
            });
        GrayImage::from_raw(w, h, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_fits_quadratic_exactly() {
        let vals: Vec<u8> = (0..50)
            .map(|i| (100.0 + 0.05 * (i as f64 - 25.0).powi(2)) as u8)
            .collect();
        let fit = PolynomialLine::fit(2, vals.iter().copied()).output(50);
        let err: i32 = fit
            .iter()
            .zip(&vals)
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(err <= 1, "max error {err}");
    }

    #[test]
    fn surface_fits_smooth_gradient_and_renders_at_other_sizes() {
        let mut g = GrayImage::new(120, 80);
        for y in 0..80u32 {
            for x in 0..120u32 {
                let tx = normalized(x as usize, 120);
                let ty = normalized(y as usize, 80);
                g.set(
                    x,
                    y,
                    (180.0 + 30.0 * tx - 20.0 * ty * ty + 10.0 * tx * ty).round() as u8,
                );
            }
        }
        let s = PolynomialSurface::fit(8, 5, &g, None);
        let r = s.render(120, 80);
        let err = r
            .data()
            .iter()
            .zip(g.data())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(err <= 1, "max error {err}");
        let big = s.render(240, 160);
        assert!((big.get(239, 0) as i32 - g.get(119, 0) as i32).abs() <= 2);
    }

    #[test]
    fn masked_fit_ignores_unmasked_pixels() {
        let mut g = GrayImage::filled(60, 60, 200);
        let mut mask = BinaryImage::filled(60, 60, crate::binary::BWColor::Black);
        for y in 20..40 {
            for x in 20..40 {
                g.set(x, y, 0);
                mask.set(x, y, false);
            }
        }
        let s = PolynomialSurface::fit(3, 3, &g, Some(&mask));
        let r = s.render(60, 60);
        assert!(r.data().iter().all(|&v| (v as i32 - 200).abs() <= 1));
    }
}

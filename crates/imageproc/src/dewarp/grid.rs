//! Grids of floats for the tracing: the Sobel operator (`Sobel.h`), directional derivatives and
//! bilinear sampling (`GridUtils.h`).

use super::geom::V2;
use crate::gray::GrayImage;

/// A grid of `w` x `h` floats, row-major.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub w: usize,
    pub h: usize,
    pub data: Vec<f32>,
}

impl Grid {
    pub fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            data: vec![0.0; w * h],
        }
    }

    /// The gray levels of an image times `scale`.
    pub fn from_gray(gray: &GrayImage, scale: f32) -> Self {
        Self {
            w: gray.width() as usize,
            h: gray.height() as usize,
            data: gray.data().iter().map(|&v| v as f32 * scale).collect(),
        }
    }

    pub fn get(&self, x: usize, y: usize) -> f32 {
        self.data[y * self.w + x]
    }

    pub fn blurred(&self, h_sigma: f32, v_sigma: f32) -> Grid {
        Grid {
            w: self.w,
            h: self.h,
            data: crate::gauss::gauss_blur_f32(&self.data, self.w, self.h, h_sigma, v_sigma),
        }
    }

    /// `sampleGridBilinear()`: `outside` where the 2 x 2 neighborhood leaves the grid.
    pub fn sample_bilinear(&self, pos: V2, outside: f32) -> f32 {
        let (px, py) = (pos.x as f32, pos.y as f32);
        let (xb, yb) = (px.floor(), py.floor());
        let (xi, yi) = (xb as i64, yb as i64);
        if xi < 0 || yi < 0 || xi + 1 >= self.w as i64 || yi + 1 >= self.h as i64 {
            return outside;
        }
        let (x, y) = (px - xb, py - yb);
        let (x1, y1) = (1.0 - x, 1.0 - y);
        let i = yi as usize * self.w + xi as usize;
        let d = &self.data;
        d[i] * x1 * y1 + d[i + 1] * x * y1 + d[i + self.w] * x1 * y + d[i + self.w + 1] * x * y
    }
}

/// `sobelSmooth1D()` then `sobelDiff1D()` across: the derivative along one axis of `src`, smoothed
/// along the other, times 8. Edges repeat the outermost values.
fn sobel(src: &Grid, horizontal: bool) -> Grid {
    let (w, h) = (src.w, src.h);
    let mut tmp = Grid::new(w, h);
    // Smooth along the other axis: lines of `len` values `step` apart.
    let (lines, len, line_stride, step) = if horizontal {
        (w, h, 1, w)
    } else {
        (h, w, w, 1)
    };
    for l in 0..lines {
        let at = |i: usize| l * line_stride + i * step;
        if len == 1 {
            tmp.data[at(0)] = 4.0 * src.data[at(0)];
            continue;
        }
        for i in 0..len {
            let prev = src.data[at(i.saturating_sub(1))];
            let mid = src.data[at(i)];
            let next = src.data[at((i + 1).min(len - 1))];
            tmp.data[at(i)] = prev + mid + mid + next;
        }
    }
    // Difference along the axis.
    let (lines, len, line_stride, step) = if horizontal {
        (h, w, w, 1)
    } else {
        (w, h, 1, w)
    };
    let mut dst = Grid::new(w, h);
    for l in 0..lines {
        let at = |i: usize| l * line_stride + i * step;
        if len == 1 {
            continue;
        }
        for i in 0..len {
            let prev = tmp.data[at(i.saturating_sub(1))];
            let next = tmp.data[at((i + 1).min(len - 1))];
            dst.data[at(i)] = next - prev;
        }
    }
    dst
}

/// The derivative of `src` along the unit vector `dir`, times 8 (two Sobel operators).
pub fn directional_derivative(src: &Grid, dir: V2) -> Grid {
    let gx = sobel(src, true);
    let mut gy = sobel(src, false);
    let (d0, d1) = (dir.x as f32, dir.y as f32);
    for (y, x) in gy.data.iter_mut().zip(&gx.data) {
        *y = *x * d0 + *y * d1;
    }
    gy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sobel_of_a_ramp() {
        // f(x, y) = 2x + 3y: the Sobel operator gives 8 times the gradient inside, 4 times it at
        // the edges (differences over one pixel instead of two).
        let mut g = Grid::new(6, 5);
        for y in 0..5 {
            for x in 0..6 {
                g.data[y * 6 + x] = (2 * x + 3 * y) as f32;
            }
        }
        let dx = directional_derivative(&g, V2::new(1.0, 0.0));
        let dy = directional_derivative(&g, V2::new(0.0, 1.0));
        assert_eq!(dx.get(2, 2), 16.0);
        assert_eq!(dx.get(0, 2), 8.0);
        assert_eq!(dy.get(2, 2), 24.0);
        assert_eq!(dy.get(2, 4), 12.0);
        let diag = directional_derivative(&g, V2::new(0.6, 0.8));
        assert!((diag.get(3, 2) - (16.0 * 0.6 + 24.0 * 0.8)).abs() < 1e-4);
    }

    #[test]
    fn bilinear_sampling() {
        let mut g = Grid::new(3, 3);
        g.data = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        assert!((g.sample_bilinear(V2::new(0.5, 0.5), -1.0) - 2.0).abs() < 1e-6);
        assert!((g.sample_bilinear(V2::new(1.25, 1.0), -1.0) - 4.25).abs() < 1e-6);
        assert_eq!(g.sample_bilinear(V2::new(2.0, 1.0), -1.0), -1.0);
        assert_eq!(g.sample_bilinear(V2::new(-0.1, 1.0), -1.0), -1.0);
    }
}

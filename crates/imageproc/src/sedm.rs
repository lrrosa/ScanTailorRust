//! Squared euclidean distance maps (`SEDM`) and their peaks.
//!
//! The distances are exact: the separable algorithm of Felzenszwalb and Huttenlocher, which
//! gives the same values as the Meijster et al. algorithm of the original.

use crate::seedfill::seed_fill;
use crate::{BinaryImage, Connectivity};

/// What the distances are measured to (`SEDM::DistType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DistType {
    /// For every black pixel, the distance to the nearest white one; white pixels get 0.
    ToWhite,
    /// For every white pixel, the distance to the nearest black one; black pixels get 0.
    ToBlack,
}

/// Image borders that count as pixels to measure the distance to (`SEDM::Borders`). The borders
/// lie one pixel off the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Borders {
    pub left: bool,
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
}

impl Borders {
    pub const NONE: Borders = Borders {
        left: false,
        top: false,
        right: false,
        bottom: false,
    };
    pub const ALL: Borders = Borders {
        left: true,
        top: true,
        right: true,
        bottom: true,
    };
    /// The left and right borders.
    pub const VERTICAL: Borders = Borders {
        left: true,
        top: false,
        right: true,
        bottom: false,
    };
    /// The top and bottom borders.
    pub const HORIZONTAL: Borders = Borders {
        left: false,
        top: true,
        right: false,
        bottom: true,
    };
}

/// A squared euclidean distance map.
#[derive(Clone, Debug)]
pub struct Sedm {
    width: u32,
    height: u32,
    data: Vec<u32>,
}

impl Sedm {
    /// The infinite distance: there is nothing to measure the distance to.
    pub const INF: u32 = u32::MAX;

    pub fn new(img: &BinaryImage, dist_type: DistType, borders: Borders) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        // A frame of one pixel holds the borders.
        let (pw, ph) = (w + 2, h + 2);
        let mut feature = vec![false; pw * ph];
        for y in 0..h {
            let line = img.line(y as u32);
            for x in 0..w {
                let black = line[x >> 5] & ((1u32 << 31) >> (x & 31)) != 0;
                feature[(y + 1) * pw + x + 1] = match dist_type {
                    DistType::ToWhite => !black,
                    DistType::ToBlack => black,
                };
            }
        }
        for y in 0..ph {
            feature[y * pw] = borders.left;
            feature[y * pw + pw - 1] = borders.right;
        }
        for x in 1..pw - 1 {
            feature[x] |= borders.top;
            feature[(ph - 1) * pw + x] |= borders.bottom;
        }
        let padded = edt(&feature, pw, ph);
        let mut data = Vec::with_capacity(w * h);
        for y in 0..h {
            data.extend_from_slice(&padded[(y + 1) * pw + 1..(y + 1) * pw + 1 + w]);
        }
        Self {
            width: w as u32,
            height: h as u32,
            data,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn data(&self) -> &[u32] {
        &self.data
    }

    pub fn get(&self, x: u32, y: u32) -> u32 {
        self.data[y as usize * self.width as usize + x as usize]
    }

    /// The peaks of the map (`findPeaksDestructive`): plateaus of cells (8-connected) higher
    /// than every cell around them. Cells off the image do not count.
    pub fn find_peaks(&self) -> BinaryImage {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = BinaryImage::new(self.width, self.height);
        if w == 0 || h == 0 {
            return out;
        }
        let at = |x: usize, y: usize| self.data[y * w + x];
        // Candidates: not lower than any neighbor.
        let mut candidates = BinaryImage::new(self.width, self.height);
        for y in 0..h {
            for x in 0..w {
                let v = at(x, y);
                let mut top = true;
                'n: for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                        if at(nx, ny) > v {
                            top = false;
                            break 'n;
                        }
                    }
                }
                if top {
                    candidates.set(x as u32, y as u32, true);
                }
            }
        }
        // A candidate next to an equal cell that is not a candidate lies on the slope of a
        // higher plateau: so does every candidate connected to it.
        let mut not_peaks = BinaryImage::new(self.width, self.height);
        for y in 0..h {
            for x in 0..w {
                if !candidates.get(x as u32, y as u32) {
                    continue;
                }
                let v = at(x, y);
                'n: for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                    for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                        if at(nx, ny) == v && !candidates.get(nx as u32, ny as u32) {
                            not_peaks.set(x as u32, y as u32, true);
                            break 'n;
                        }
                    }
                }
            }
        }
        let not_peaks = seed_fill(&not_peaks, &candidates, Connectivity::Conn8);
        out.or_assign(&candidates);
        out.subtract_assign(&not_peaks);
        out
    }
}

/// The squared distance of every cell of a `w` x `h` grid to the nearest feature cell
/// ([`Sedm::INF`] when there is none).
fn edt(feature: &[bool], w: usize, h: usize) -> Vec<u32> {
    const INF: i64 = i64::MAX / 4;
    let mut grid = vec![INF; w * h];
    // Columns.
    let mut f = vec![0i64; h.max(w)];
    let mut d = vec![0i64; h.max(w)];
    for x in 0..w {
        for y in 0..h {
            f[y] = if feature[y * w + x] { 0 } else { INF };
        }
        dt_1d(&f[..h], &mut d[..h]);
        for y in 0..h {
            grid[y * w + x] = d[y];
        }
    }
    // Rows.
    let mut out = vec![0u32; w * h];
    for y in 0..h {
        f[..w].copy_from_slice(&grid[y * w..y * w + w]);
        dt_1d(&f[..w], &mut d[..w]);
        for x in 0..w {
            out[y * w + x] = if d[x] >= INF {
                Sedm::INF
            } else {
                d[x].min(u32::MAX as i64 - 1) as u32
            };
        }
    }
    out
}

/// One dimensional squared distance transform of the sampled function `f` (Felzenszwalb and
/// Huttenlocher): `d[q] = min over p of (q - p)^2 + f[p]`.
fn dt_1d(f: &[i64], d: &mut [i64]) {
    const INF: i64 = i64::MAX / 4;
    let n = f.len();
    if n == 0 {
        return;
    }
    let finite: Vec<usize> = (0..n).filter(|&p| f[p] < INF).collect();
    if finite.is_empty() {
        d.fill(INF);
        return;
    }
    // Lower envelope of the parabolas rooted at the finite samples.
    let mut v = Vec::with_capacity(finite.len());
    let mut z: Vec<f64> = Vec::with_capacity(finite.len() + 1);
    v.push(finite[0]);
    z.push(f64::NEG_INFINITY);
    z.push(f64::INFINITY);
    let s = |q: usize, p: usize| -> f64 {
        let (q, p) = (q as f64, p as f64);
        ((f[q as usize] as f64 + q * q) - (f[p as usize] as f64 + p * p)) / (2.0 * (q - p))
    };
    for &q in &finite[1..] {
        let mut k = v.len() - 1;
        let mut sq = s(q, v[k]);
        while sq <= z[k] {
            v.pop();
            z.pop();
            k -= 1;
            sq = s(q, v[k]);
        }
        v.push(q);
        z[k + 1] = sq;
        z.push(f64::INFINITY);
    }
    let mut k = 0;
    for (q, dq) in d.iter_mut().enumerate() {
        while z[k + 1] < q as f64 {
            k += 1;
        }
        let p = v[k];
        let dx = q as i64 - p as i64;
        *dq = dx * dx + f[p];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute(img: &BinaryImage, to_black: bool, borders: Borders) -> Vec<u32> {
        let (w, h) = (img.width() as i64, img.height() as i64);
        let mut out = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let mut best = u64::MAX;
                for fy in -1..=h {
                    for fx in -1..=w {
                        let inside = fx >= 0 && fy >= 0 && fx < w && fy < h;
                        let is_feature = if inside {
                            img.get(fx as u32, fy as u32) == to_black
                        } else {
                            (fx == -1 && fy >= 0 && fy < h && borders.left)
                                || (fx == w && fy >= 0 && fy < h && borders.right)
                                || (fy == -1 && fx >= 0 && fx < w && borders.top)
                                || (fy == h && fx >= 0 && fx < w && borders.bottom)
                                || (fx == -1 && borders.left)
                                || (fx == w && borders.right)
                        };
                        if is_feature {
                            let d = ((fx - x) * (fx - x) + (fy - y) * (fy - y)) as u64;
                            best = best.min(d);
                        }
                    }
                }
                out.push(if best == u64::MAX {
                    Sedm::INF
                } else {
                    best as u32
                });
            }
        }
        out
    }

    #[test]
    fn matches_brute_force() {
        let mut img = BinaryImage::new(23, 17);
        for (x, y) in [(3, 4), (10, 10), (11, 10), (20, 2), (0, 16)] {
            img.set(x, y, true);
        }
        for borders in [
            Borders::NONE,
            Borders::ALL,
            Borders::VERTICAL,
            Borders::HORIZONTAL,
        ] {
            let s = Sedm::new(&img, DistType::ToBlack, borders);
            assert_eq!(
                s.data(),
                brute(&img, true, borders).as_slice(),
                "{borders:?}"
            );
            let s = Sedm::new(&img, DistType::ToWhite, borders);
            assert_eq!(
                s.data(),
                brute(&img, false, borders).as_slice(),
                "{borders:?}"
            );
        }
        let empty = BinaryImage::new(5, 5);
        let s = Sedm::new(&empty, DistType::ToBlack, Borders::NONE);
        assert!(s.data().iter().all(|&d| d == Sedm::INF));
    }

    #[test]
    fn peaks_are_regional_maxima() {
        // Two black dots: the distances to them peak at the far corners and midway between.
        let mut img = BinaryImage::new(21, 9);
        img.set(5, 4, true);
        img.set(15, 4, true);
        let peaks = Sedm::new(&img, DistType::ToBlack, Borders::NONE).find_peaks();
        assert!(peaks.get(0, 0) && peaks.get(20, 8));
        assert!(!peaks.get(5, 4) && !peaks.get(3, 4));
        // A black square: the distance to white peaks at its center.
        let mut sq = BinaryImage::new(11, 11);
        sq.fill_rect(crate::Rect::new(2, 2, 7, 7), crate::BWColor::Black);
        let peaks = Sedm::new(&sq, DistType::ToWhite, Borders::NONE).find_peaks();
        assert!(peaks.get(5, 5));
        assert_eq!(peaks.count_black_in(crate::Rect::new(2, 2, 7, 7)), 1);
    }
}

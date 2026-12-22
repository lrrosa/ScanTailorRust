//! Threshold methods of the scantailor-experimental fork
//! (<https://github.com/ImageProcessing-ElectronicPublications/scantailor-experimental>,
//! GPL-3.0-or-later): `src/imageproc/Binarize.cpp` and the threshold maps of
//! `src/imageproc/GrayImage.cpp`. Every function names the original it was ported from.
//!
//! Conventions of these ports:
//! - The fork's methods take a radius `r`. Here they take the window size of the other local
//!   methods and use `r = window / 2` (at least 1): the windows are `2r + 1` pixels wide and the
//!   Gaussian blurs have the standard deviation `r`, as in the fork.
//! - Threshold maps are computed like the fork's: in floating point, clamped to `[0, 255]` (a NaN
//!   becomes 255, as with the fork's conditional expressions) and truncated to a gray level. A
//!   pixel is black when it is darker than its map value.
//! - A positive adjustment (`delta`) makes the strokes thicker, a negative one thinner.
//! - The fork's "bound" options (levels below or above which pixels are always black or white)
//!   are off by default there and are not ported.
//!
//! Deviations from the fork:
//! - Its `grayMapMean()` averages over `[x - r, x + r)` horizontally but `[y - r, y + r]`
//!   vertically; the ports use the symmetric `2r + 1` window of its other maps.
//! - BMTiled's bilinear interpolation truncates the tile coordinate toward zero, which
//!   extrapolates the tile thresholds along the top and left edges only. The port rounds it
//!   down, so the map is constant beyond the outer tile centers on every side.

use rayon::prelude::*;

use super::{binary_from_lines, pack, window_bounds, window_stats_map};
use crate::binary::BinaryImage;
use crate::gauss::gauss_blur;
use crate::gray::GrayImage;
use crate::morphology::{dilate_gray, erode_gray};

/// The fork's radius for a window size (`window = 2r + 1`), at least 1.
fn radius(win: u32) -> usize {
    (win as usize / 2).max(1)
}

/// The window size of a radius.
fn window_of(r: usize) -> u32 {
    (2 * r + 1) as u32
}

/// The fork's `(v < 0) ? 0 : ((v < 255) ? v : 255)` followed by a cast to a gray level: it
/// truncates, and a NaN becomes 255.
#[inline]
pub(crate) fn clip255(v: f64) -> u8 {
    if v < 0.0 {
        0
    } else if v < 255.0 {
        v as u8
    } else {
        255
    }
}

/// A window mean or deviation rounded to a gray level, as `grayMapMean()` and
/// `grayMapDeviation()` store them.
#[inline]
fn round_level(v: f64) -> u8 {
    clip255(v + 0.5)
}

fn words_per_line(w: u32) -> usize {
    (w as usize).div_ceil(32)
}

pub(crate) fn histogram64(gray: &GrayImage) -> [u64; 256] {
    let hist = gray.histogram();
    std::array::from_fn(|i| hist[i] as u64)
}

/// Binarizes with a table of the gray levels that become black.
fn binarize_lut(gray: &GrayImage, black: &[bool; 256]) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = words_per_line(w);
    let lines = (0..h)
        .into_par_iter()
        .map(|y| pack(gray.row(y), wpl, |_, v| black[v as usize]))
        .collect();
    binary_from_lines(w, h, lines)
}

/// Pixels darker than `t` (up to 256) become black (`binarizeUse()`).
fn binarize_below(gray: &GrayImage, t: u32) -> BinaryImage {
    binarize_lut(gray, &std::array::from_fn(|v| (v as u32) < t))
}

/// Pixels darker than `map + delta` become black (`binarizeFromMap()`); `map` is row-major.
fn binarize_with_map(src: &GrayImage, map: &[u8], delta: i32) -> BinaryImage {
    let (w, h) = src.size();
    let wpl = words_per_line(w);
    let wu = w as usize;
    let lines = (0..h)
        .into_par_iter()
        .map(|y| {
            let m = &map[y as usize * wu..(y as usize + 1) * wu];
            pack(src.row(y), wpl, |x, v| {
                (v as i32) < (m[x] as i32).saturating_add(delta)
            })
        })
        .collect();
    binary_from_lines(w, h, lines)
}

/// Binarizes with a threshold computed for every pixel from its value and the mean and standard
/// deviation (0 unless `with_dev`) of the `ws`×`ws` window around it.
fn binarize_by_window(
    gray: &GrayImage,
    ws: u32,
    with_dev: bool,
    threshold: impl Fn(u8, f64, f64) -> u8 + Sync,
) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = words_per_line(w);
    let lines = window_stats_map(gray, ws, ws, with_dev, |y, means, devs| {
        pack(gray.row(y), wpl, |x, v| v < threshold(v, means[x], devs[x]))
    });
    binary_from_lines(w, h, lines)
}

/// Sums of two per-pixel quantities over the `win`×`win` window around every pixel (clipped to
/// the image), with sliding column sums like [`window_stats_map`]. `values(y, a, b)` fills the
/// quantities of row `y`; `f(y, sums_a, sums_b)` receives the window sums of row `y`.
fn window_sums<T: Send>(
    w: usize,
    h: usize,
    win: usize,
    values: impl Fn(usize, &mut [u32], &mut [u32]) + Sync,
    f: impl Fn(usize, &[u64], &[u64]) -> T + Sync,
) -> Vec<T> {
    const BAND: usize = 32;
    let bands: Vec<Vec<T>> = (0..h.div_ceil(BAND))
        .into_par_iter()
        .map(|band| {
            let (y0, y1) = (band * BAND, ((band + 1) * BAND).min(h));
            let (mut col_a, mut col_b) = (vec![0u64; w], vec![0u64; w]);
            let (mut row_a, mut row_b) = (vec![0u32; w], vec![0u32; w]);
            let (mut sums_a, mut sums_b) = (vec![0u64; w], vec![0u64; w]);
            let (mut pre_a, mut pre_b) = (vec![0u64; w + 1], vec![0u64; w + 1]);
            let mut add_row = |y: usize, add: bool, col_a: &mut [u64], col_b: &mut [u64]| {
                values(y, &mut row_a, &mut row_b);
                let cols = col_a.iter_mut().zip(col_b.iter_mut());
                for ((ca, cb), (&a, &b)) in cols.zip(row_a.iter().zip(&row_b)) {
                    if add {
                        *ca += a as u64;
                        *cb += b as u64;
                    } else {
                        *ca -= a as u64;
                        *cb -= b as u64;
                    }
                }
            };
            let (mut top, mut bottom) = window_bounds(y0, h, win);
            for y in top..bottom {
                add_row(y, true, &mut col_a, &mut col_b);
            }
            let mut out = Vec::with_capacity(y1 - y0);
            for y in y0..y1 {
                let (new_top, new_bottom) = window_bounds(y, h, win);
                while bottom < new_bottom {
                    add_row(bottom, true, &mut col_a, &mut col_b);
                    bottom += 1;
                }
                while top < new_top {
                    add_row(top, false, &mut col_a, &mut col_b);
                    top += 1;
                }
                for x in 0..w {
                    pre_a[x + 1] = pre_a[x] + col_a[x];
                    pre_b[x + 1] = pre_b[x] + col_b[x];
                }
                for x in 0..w {
                    let (l, r) = window_bounds(x, w, win);
                    sums_a[x] = pre_a[r] - pre_a[l];
                    sums_b[x] = pre_b[r] - pre_b[l];
                }
                out.push(f(y, &sums_a, &sums_b));
            }
            out
        })
        .collect();
    bands.into_iter().flatten().collect()
}

// ---------------------------------------------------------------------------------------------
// Global methods
// ---------------------------------------------------------------------------------------------

/// Bimodal threshold of a histogram (`grayBiModalTiledValue()`). Starting between the darkest
/// and the lightest level present, the threshold moves to a weighted average of the means of the
/// classes below and above it until it stops changing. The weights are equal for `delta = 0`;
/// a positive `delta` moves the threshold toward the light class (thicker strokes). Pixels
/// below the returned value (0 to 256) are black. An empty histogram gives 128.
pub fn bimodal_threshold(hist: &[u64; 256], delta: i32) -> u32 {
    let Some(first) = hist.iter().position(|&n| n > 0) else {
        return 128;
    };
    let last = hist.iter().rposition(|&n| n > 0).unwrap_or(first);
    let part = (256 + 2 * delta as i64).clamp(0, 512) as u64;
    // Fixed point: the class means are gray levels times 128, the threshold times 256.
    let t_min = (first as u64) << 7;
    let t_max = (last as u64 + 1) << 7;
    let mut t = (part * t_max + (512 - part) * t_min) >> 8;
    // The fork iterates until the threshold repeats; the cap only guards against a cycle.
    for _ in 0..1024 {
        let (mut sum_b, mut n_b, mut sum_w, mut n_w) = (0u64, 0u64, 0u64, 0u64);
        for (level, &n) in hist.iter().enumerate() {
            if ((level as u64) << 8) < t {
                sum_b += n * level as u64;
                n_b += n;
            } else {
                sum_w += n * level as u64;
                n_w += n;
            }
        }
        let mean_b = (sum_b << 7).checked_div(n_b).unwrap_or(t_min);
        let mean_w = (sum_w << 7).checked_div(n_w).unwrap_or(t_max);
        let next = (part * mean_w + (512 - part) * mean_b + 127) >> 8;
        if next == t {
            break;
        }
        t = next;
    }
    ((t + 127) >> 8) as u32
}

/// `binarizeBiModal()`: the global [`bimodal_threshold`] of the image. The fork's menu calls it
/// "Otsu"; it is not ported as a method of its own because [`super::binarize_otsu`] splits the
/// same global histogram, but it ends the Robust, Grain and GrainEM methods.
pub fn binarize_bimodal(gray: &GrayImage, delta: i32) -> BinaryImage {
    binarize_below(gray, bimodal_threshold(&histogram64(gray), delta))
}

/// `grayDominantaValue()`: the start of the busiest range of gray levels, narrowed by halving
/// (ranges of 128 levels, then 64, ..., then 1) over the cumulative histogram.
fn dominant_value(hist: &[u64; 256]) -> usize {
    let mut cumulative = *hist;
    for i in 1..256 {
        cumulative[i] += cumulative[i - 1];
    }
    let mut low = 0usize;
    let mut span = 128usize;
    while span > 0 {
        let (mut best, mut new_low) = (0u64, low);
        for j in low..low + span {
            let below = if j > 0 { cumulative[j] } else { 0 };
            let count = cumulative[j + span] - below;
            if count > best {
                best = count;
                new_low = j;
            }
        }
        low = new_low;
        span >>= 1;
    }
    low
}

/// "Mean" (`binarizeMean()`, the fork's MeanDelta): the distance of every pixel from the
/// dominant gray level is compared with the root mean square of those distances. If most pixels
/// are within that distance, the dominant level is the paper and the pixels farther from it are
/// black; otherwise the pixels near it are black. The adjustment scales the distance by
/// `1 ± 0.02 * delta`, in the direction that thickens the strokes for a positive `delta`.
pub fn binarize_mean(gray: &GrayImage, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let hist = histogram64(gray);
    let dominant = dominant_value(&hist) as f64;
    let dist = |v: usize| (v as f64 - dominant).abs();
    let count: u64 = hist.iter().sum();
    let sum_sq: f64 = hist
        .iter()
        .enumerate()
        .map(|(v, &n)| n as f64 * dist(v) * dist(v))
        .sum();
    let mut threshold = (sum_sq / count as f64).sqrt();
    let near: u64 = hist
        .iter()
        .enumerate()
        .filter(|&(v, _)| dist(v) < threshold)
        .map(|(_, &n)| n)
        .sum();
    let paper_is_dominant = count < 2 * near;
    threshold *= if paper_is_dominant {
        1.0 - delta as f64 * 0.02
    } else {
        1.0 + delta as f64 * 0.02
    };
    binarize_lut(
        gray,
        &std::array::from_fn(|v| (dist(v) < threshold) != paper_is_dominant),
    )
}

// ---------------------------------------------------------------------------------------------
// Local methods
// ---------------------------------------------------------------------------------------------

/// BMTiled (`binarizeBMTiled()`, `grayBiModalTiledMap()`): the image is cut into tiles of
/// `2r + 1` pixels, each gets its [`bimodal_threshold`], and the map is `k` times their bilinear
/// interpolation plus `1 - k` times the threshold of the whole image. `delta` goes to the
/// bimodal thresholds.
pub fn binarize_bmtiled(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let (wu, hu) = (w as usize, h as usize);
    let ws = window_of(radius(win)) as usize;
    let global = bimodal_threshold(&histogram64(gray), delta) as f32;
    let (tiles_w, tiles_h) = (wu.div_ceil(ws), hu.div_ceil(ws));
    let tiles: Vec<f32> = (0..tiles_h)
        .into_par_iter()
        .flat_map_iter(|ty| {
            let mut hists = vec![[0u64; 256]; tiles_w];
            for y in ty * ws..((ty + 1) * ws).min(hu) {
                for (hist, chunk) in hists.iter_mut().zip(gray.row(y as u32).chunks(ws)) {
                    for &v in chunk {
                        hist[v as usize] += 1;
                    }
                }
            }
            // The fork stores the tile thresholds as bytes, where 256 would wrap to 0.
            hists
                .into_iter()
                .map(move |hist| bimodal_threshold(&hist, delta).min(255) as f32)
        })
        .collect();

    // For a pixel coordinate: the two nearest tiles and the weight of the second one.
    let neighbors = |c: usize, tiles: usize| {
        let d = (0.5 + c as f32) / ws as f32 - 0.5;
        let first = d.floor();
        let clamp = |i: f32| (i.max(0.0) as usize).min(tiles - 1);
        (clamp(first), clamp(first + 1.0), d - first)
    };
    let columns: Vec<(usize, usize, f32)> = (0..wu).map(|x| neighbors(x, tiles_w)).collect();
    let k = k as f32;
    let wpl = words_per_line(w);
    let lines = (0..hu)
        .into_par_iter()
        .map(|y| {
            let (y1, y2, dy1) = neighbors(y, tiles_h);
            let dy2 = 1.0 - dy1;
            let row1 = &tiles[y1 * tiles_w..(y1 + 1) * tiles_w];
            let row2 = &tiles[y2 * tiles_w..(y2 + 1) * tiles_w];
            pack(gray.row(y as u32), wpl, |x, v| {
                let (x1, x2, dx1) = columns[x];
                let dx2 = 1.0 - dx1;
                let local = dy2 * (dx2 * row1[x1] + dx1 * row1[x2])
                    + dy1 * (dx2 * row2[x1] + dx1 * row2[x2]);
                v < clip255((k * local + (1.0 - k) * global + 0.5) as f64)
            })
        })
        .collect();
    binary_from_lines(w, h, lines)
}

/// Niblack (`binarizeNiblack()`, `grayNiblackMap()`): `T = mean - k * (stddev - delta)` over the
/// window. Without a negative adjustment, flat paper becomes noisy.
pub fn binarize_niblack(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let k = k as f32 as f64;
    let delta = delta as f64;
    binarize_by_window(gray, window_of(radius(win)), true, |_, mean, dev| {
        clip255(mean - k * (dev - delta))
    })
}

/// `grayWiener()`: the Gaussian mean (standard deviation `r`) plus the pixel's difference from
/// it, scaled by `(variance - noise variance) / variance`, with the variance of the `2r + 1`
/// window; pixels of windows that vary less than the noise get the mean.
pub(crate) fn wiener_filter(gray: &GrayImage, r: usize, noise_sigma: f32) -> GrayImage {
    let mean = gauss_blur(gray, r as f32, r as f32);
    let noise_variance = noise_sigma * noise_sigma;
    let ws = window_of(r);
    let rows: Vec<Vec<u8>> = window_stats_map(gray, ws, ws, true, |y, _, devs| {
        gray.row(y)
            .iter()
            .zip(mean.row(y))
            .zip(devs)
            .map(|((&o, &m), &dev)| {
                let m = m as f32;
                let dev = round_level(dev) as f32;
                let variance = dev * dev;
                let excess = variance - noise_variance;
                let mut out = m;
                if excess > 0.0 {
                    out += (o as f32 - m) * excess / variance;
                }
                ((out + 0.5) as i32).clamp(0, 255) as u8
            })
            .collect()
    });
    GrayImage::from_raw(gray.width(), gray.height(), rows.concat())
}

/// `binarizeGatosBG()`: under every foreground pixel of `fg` (Niblack's result), the background
/// is the rounded average of the background pixels of `src` in a window of `2r + 1` pixels
/// around it. The window grows by that size until it holds some background, up to twice the
/// size of the image; a pixel without any keeps its value, as do the background pixels.
fn gatos_background(src: &GrayImage, fg: &BinaryImage, r: usize) -> Vec<u8> {
    let (w, h) = (src.width() as usize, src.height() as usize);
    let ws = 2 * r + 1;
    let is_fg = |x: usize, y: usize| fg.get(x as u32, y as u32);
    let average = |sum: u64, n: u64| ((sum + n / 2) / n) as u8;

    // The first window, with sliding sums. Pixels without background in it are left for later.
    let rows: Vec<(Vec<u8>, Vec<u32>)> = window_sums(
        w,
        h,
        ws,
        |y, bg_count, bg_sum| {
            let pixels = bg_count.iter_mut().zip(bg_sum.iter_mut());
            for (x, ((count, sum), &v)) in pixels.zip(src.row(y as u32)).enumerate() {
                let bg = !is_fg(x, y);
                *count = bg as u32;
                *sum = if bg { v as u32 } else { 0 };
            }
        },
        |y, n, sum| {
            let mut row = src.row(y as u32).to_vec();
            let mut unresolved = Vec::new();
            for (x, v) in row.iter_mut().enumerate() {
                if is_fg(x, y) {
                    if n[x] > 0 {
                        *v = average(sum[x], n[x]);
                    } else {
                        unresolved.push(x as u32);
                    }
                }
            }
            (row, unresolved)
        },
    );
    let mut background = Vec::with_capacity(w * h);
    let mut unresolved = Vec::new();
    for (y, (row, xs)) in rows.into_iter().enumerate() {
        background.extend_from_slice(&row);
        unresolved.extend(xs.into_iter().map(|x| (x as usize, y)));
    }
    if unresolved.is_empty() {
        return background;
    }

    // Growing windows, with integral images (built only now: this takes a foreground area at
    // least as large as the window, which Niblack hardly ever finds).
    let stride = w + 1;
    let mut counts = vec![0u32; stride * (h + 1)];
    let mut sums = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let (mut n, mut sum) = (0u32, 0u64);
        for x in 0..w {
            if !is_fg(x, y) {
                n += 1;
                sum += src.get(x as u32, y as u32) as u64;
            }
            counts[(y + 1) * stride + x + 1] = counts[y * stride + x + 1] + n;
            sums[(y + 1) * stride + x + 1] = sums[y * stride + x + 1] + sum;
        }
    }
    let window = |c: usize, size: usize, side: usize| {
        let lo = c as i64 - (side as i64 - 1) / 2;
        (
            lo.max(0) as usize,
            ((lo + side as i64).max(0) as usize).min(size),
        )
    };
    let resolved: Vec<u8> = unresolved
        .par_iter()
        .map(|&(x, y)| {
            let mut side = ws;
            while side < 2 * w || side < 2 * h {
                side += ws;
                let (l, r) = window(x, w, side);
                let (t, b) = window(y, h, side);
                let at = |yy: usize, xx: usize| yy * stride + xx;
                let n = counts[at(b, r)] + counts[at(t, l)] - counts[at(t, r)] - counts[at(b, l)];
                if n > 0 {
                    let sum = sums[at(b, r)] + sums[at(t, l)] - sums[at(t, r)] - sums[at(b, l)];
                    return average(sum, n as u64);
                }
            }
            background[y * w + x]
        })
        .collect();
    for (&(x, y), v) in unresolved.iter().zip(resolved) {
        background[y * w + x] = v;
    }
    background
}

/// `grayBGtoMap()`: turns the background estimate into Gatos' threshold map,
/// `background - q * d * (p * sigmoid(background, b) + 1 - p)`, where `d` is the average
/// difference between the background and the foreground and `b` the average background.
fn gatos_threshold_map(src: &GrayImage, background: &mut [u8], q: f32, p: f32) {
    let (sum_diff, n_fg, sum_bg) = src
        .data()
        .par_iter()
        .zip(background.par_iter())
        .fold(
            || (0u64, 0u64, 0u64),
            |(diff, n, bg_sum), (&im, &bg)| {
                if im < bg {
                    (diff + (bg - im) as u64, n + 1, bg_sum)
                } else {
                    (diff, n, bg_sum + bg as u64)
                }
            },
        )
        .reduce(|| (0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
    let total = background.len() as u64;
    if n_fg == 0 || n_fg == total {
        return;
    }
    let d = sum_diff as f32 / n_fg as f32;
    let b = sum_bg as f32 / (total - n_fg) as f32;
    let qd = q * d;
    let (scale, bias) = (qd * p, qd * (1.0 - p));
    let lut: [u8; 256] = std::array::from_fn(|level| {
        let ratio = (level as f32 + 1.0) / (b + 1.0);
        let sigmoid = 1.0 / (1.0 + (-8.0 * ratio + 6.0).exp());
        let threshold = (scale * sigmoid + bias + 0.5) as i32;
        (level as i32).saturating_sub(threshold).clamp(0, 255) as u8
    });
    background
        .par_iter_mut()
        .for_each(|v| *v = lut[*v as usize]);
}

/// Gatos, Pratikakis and Perantonis (`binarizeGatos()`): a Wiener filter (radius 5, noise
/// deviation 3), Niblack with the window and `k`, an estimate of the background under the
/// strokes ([`gatos_background`]), and a threshold below that background which depends on the
/// contrast of the page. `q = 0.6 - 0.4 * delta * 0.02` and `p = 0.2`. The result is the
/// binarization of the filtered image.
pub fn binarize_gatos(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let wiener = wiener_filter(gray, 5, 3.0);
    let niblack = binarize_niblack(&wiener, win, k, 0);
    let mut map = gatos_background(&wiener, &niblack, radius(win));
    let q = 0.6f32;
    let q = q - (1.0 - q) * delta as f32 * 0.02;
    gatos_threshold_map(&wiener, &mut map, q, 0.2);
    binarize_with_map(&wiener, &map, 0)
}

/// N.I.C.K. (`binarizeNick()`, `grayNickMap()`):
/// `T = mean - k * sqrt(stddev^2 + c * mean^2)` with `c = (50 - delta) / 100`. Where the root
/// is undefined (which takes `delta > 50`), the threshold is 255, as in the fork.
pub fn binarize_nick(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let k = k as f32 as f64;
    let c = (50.0 - delta as f64) * 0.01;
    binarize_by_window(gray, window_of(radius(win)), true, |_, mean, dev| {
        clip255(mean - k * (dev * dev + c * mean * mean).sqrt())
    })
}

/// Singh's contrast term of a pixel: `(v - mean) / (256 - (v - mean))`.
#[inline]
fn singh_fraction(v: u8, mean: f64) -> f32 {
    let grad = (v as f64 - mean) as f32;
    grad / (256.0 - grad)
}

/// Singh (`binarizeSingh()`, `graySinghMap()`):
/// `T = mean * (1 - k / 2 * (1 - (frac + delta / 128)))` with the contrast term
/// `frac = (v - mean) / (256 - (v - mean))`.
pub fn binarize_singh(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let k = k as f32;
    let frac_delta = delta as f32 / 128.0;
    binarize_by_window(gray, window_of(radius(win)), false, |v, mean, _| {
        let part = 0.5 * (1.0 - (singh_fraction(v, mean) + frac_delta));
        clip255((mean * (1.0 - k * part) as f64) as f32 as f64)
    })
}

/// Fox (`binarizeFox()`, `grayFoxMap()`): Wolf's formula with Singh's contrast term,
/// `T = (mean - min) * (1 - k / 2 * (1 - (frac / max|frac| + delta / 128))) + min`, where `min`
/// is the darkest level of the image and `max|frac|` the largest contrast term.
pub fn binarize_fox(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let ws = window_of(radius(win));
    let gray_min = gray.darkest() as f32;
    let frac_max = window_stats_map(gray, ws, ws, false, |y, means, _| {
        gray.row(y)
            .iter()
            .zip(means)
            .fold(0f32, |m, (&v, &mean)| m.max(singh_fraction(v, mean).abs()))
    })
    .into_iter()
    .fold(0f32, f32::max);
    let k = k as f32;
    let frac_delta = delta as f32 / 128.0;
    binarize_by_window(gray, ws, false, |v, mean, _| {
        let base = (mean - gray_min as f64) as f32;
        let frac = if frac_max > 0.0 {
            singh_fraction(v, mean) / frac_max
        } else {
            1.0
        };
        let part = 0.5 * (1.0 - (frac + frac_delta));
        clip255((base * (1.0 - k * part) + gray_min) as f64)
    })
}

/// LAAB, local adaptive automatic binarization (`binarizeLAAB()`): with the rounded window mean
/// `m` and `d = (v - m - delta) * (256 - m) / 256`, a pixel is black unless
/// `(0.5 + 0.1 * k) * (256 + d) / (256 - d)` exceeds 1/2. It needs light paper: on darker paper
/// the noise becomes black.
pub fn binarize_laab(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let ws = window_of(radius(win));
    let coef = 0.5 + 0.1 * k as f32;
    let delta = delta as f32;
    let wpl = words_per_line(w);
    let lines = window_stats_map(gray, ws, ws, false, |y, means, _| {
        pack(gray.row(y), wpl, |x, v| {
            let mean = round_level(means[x]) as f32;
            let d = (v as f32 - mean - delta) * (256.0 - mean) / 256.0;
            let ratio = coef * (256.0 + d) / (256.0 - d);
            let c = 1.0 - 2.0 * ratio;
            let ca = c.abs();
            let laab = if ca > 0.0 { 0.5 * (ca - c) / ca } else { 0.0 };
            let white = laab > 0.0;
            !white
        })
    });
    binary_from_lines(w, h, lines)
}

/// LCaM, local contrast and mean (`binarizeLCaM()`, `grayLCaMMap()`):
/// `T = k * (mean + contrast * (256 - v + delta) / 256)`, where `contrast` is the difference
/// between the lightest and the darkest pixel of the window and `mean` is rounded.
pub fn binarize_lcam(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let ws = window_of(radius(win));
    let lightest = erode_gray(gray, (ws, ws), 0);
    let darkest = dilate_gray(gray, (ws, ws), 255);
    let k = k as f32;
    let delta = delta as f32;
    let wpl = words_per_line(w);
    let lines = window_stats_map(gray, ws, ws, false, |y, means, _| {
        let (hi, lo) = (lightest.row(y), darkest.row(y));
        pack(gray.row(y), wpl, |x, v| {
            let mean = round_level(means[x]) as f32;
            let contrast = (hi[x] - lo[x]) as f32;
            let t = k * (mean + contrast * (256.0 - v as f32 + delta) / 256.0);
            v < clip255(t as f64)
        })
    });
    binary_from_lines(w, h, lines)
}

/// WAN (`binarizeWAN()`, `grayWANMap()`): Sauvola's formula over the average of the window mean
/// and the window maximum, `T = (mean + max) / 2 * (1 - k * (1 - (stddev + delta) / 128))`, with
/// the mean and the deviation rounded.
pub fn binarize_wan(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let ws = window_of(radius(win));
    let lightest = erode_gray(gray, (ws, ws), 0);
    let k = k as f32;
    let delta = delta as f32;
    let wpl = words_per_line(w);
    let lines = window_stats_map(gray, ws, ws, true, |y, means, devs| {
        let hi = lightest.row(y);
        pack(gray.row(y), wpl, |x, v| {
            let mean = round_level(means[x]) as f32;
            let dev = round_level(devs[x]) as f32;
            let average = (mean + hi[x] as f32) * 0.5;
            let part = k * (1.0 - (dev + delta) / 128.0);
            v < clip255((average * (1.0 - part)) as f64)
        })
    });
    binary_from_lines(w, h, lines)
}

/// OBBPM (`binarizeOBBPM()`, `grayOBBPMMap()`): with `s` the pixel overlaid on itself
/// (`v^2 / 128` below 128, `255 - (255 - v)^2 / 128` above),
/// `T = mean * (1 - k * (1 - ((s - mean) + delta) / 128)) * (1 + (v + 1) / (s + 1)) / 2`.
pub fn binarize_obbpm(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    let k = k as f32;
    let frac_delta = delta as f32 / 128.0;
    // The fork also computes the window deviation, but does not use it.
    binarize_by_window(gray, window_of(radius(win)), false, |v, mean, _| {
        let o = v as f64;
        let s = if o < 128.0 {
            o * o / 128.0
        } else {
            255.0 - (255.0 - o) * (255.0 - o) / 128.0
        } as f32;
        let frac_s = ((s as f64 - mean) / 128.0) as f32;
        let part = 1.0 - (frac_s + frac_delta);
        let thres = (mean * (1.0 - k * part) as f64) as f32;
        let t = (thres * 0.5) as f64 * (1.0 + (o + 1.0) / (s as f64 + 1.0));
        clip255(t as f32 as f64)
    })
}

/// `grayRobust()`: the "OFF center-surround cells" filter of Robust, `k * robust + (1 - k) * v`
/// with `robust = 255 - (m + 255) * (m - v) / (2m - v)` and `m` the Gaussian blur of radius
/// `r`. It lightens the paper around dark strokes.
pub(crate) fn robust_filter(gray: &GrayImage, r: usize, k: f32) -> GrayImage {
    let blur = gauss_blur(gray, r as f32, r as f32);
    let data = gray
        .data()
        .par_iter()
        .zip(blur.data().par_iter())
        .map(|(&o, &m)| {
            let (o, m) = (o as f32, m as f32);
            let sc = m - o;
            let robust = 255.0 - (m + 255.0) * sc / (m + sc);
            clip255((k * robust + (1.0 - k) * o + 0.5) as f64)
        })
        .collect();
    GrayImage::from_raw(gray.width(), gray.height(), data)
}

/// Robust (`binarizeRobust()`): [`robust_filter`] with the radius and `k`, then the bimodal
/// threshold with `delta`.
pub fn binarize_robust(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let k = k as f32;
    if gray.is_empty() || k == 0.0 {
        return binarize_bimodal(gray, delta);
    }
    binarize_bimodal(&robust_filter(gray, radius(win), k), delta)
}

/// `grayGrain()`: with `B = blur(I)`, the "grain extract" `D = I - B + 127`, `S = blur(D)` and
/// `T = 2D - S` (all clamped), the result is `k * T + (1 - k) * I`: a high-pass filter that
/// flattens the background. Both blurs are Gaussian with the standard deviation `r`.
pub(crate) fn grain_filter(gray: &GrayImage, r: usize, k: f32) -> GrayImage {
    let (w, h) = gray.size();
    let sigma = r as f32;
    let blur = gauss_blur(gray, sigma, sigma);
    let grain: Vec<u8> = gray
        .data()
        .par_iter()
        .zip(blur.data().par_iter())
        .map(|(&o, &b)| (o as i32 - b as i32 + 127).clamp(0, 255) as u8)
        .collect();
    let grain = GrayImage::from_raw(w, h, grain);
    let smooth = gauss_blur(&grain, sigma, sigma);
    let data = gray
        .data()
        .par_iter()
        .zip(grain.data().par_iter())
        .zip(smooth.data().par_iter())
        .map(|((&o, &d), &s)| {
            let t = (2 * d as i32 - s as i32).clamp(0, 255) as f32;
            clip255((k * t + (1.0 - k) * o as f32 + 0.5) as f64)
        })
        .collect();
    GrayImage::from_raw(w, h, data)
}

/// Grain (`binarizeGrain()`): [`grain_filter`] with the radius and `k`, then the bimodal
/// threshold with `delta`.
pub fn binarize_grain(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let k = k as f32;
    if gray.is_empty() || k == 0.0 {
        return binarize_bimodal(gray, delta);
    }
    binarize_bimodal(&grain_filter(gray, radius(win), k), delta)
}

/// `grayEMDenoiser()`: pixels whose neighborhood varies little (the blurred absolute difference
/// from the Gaussian mean is below its bimodal threshold) move toward that mean by `k`.
pub(crate) fn em_denoise(gray: &GrayImage, r: usize, k: f32) -> GrayImage {
    let (w, h) = gray.size();
    let sigma = r as f32;
    let mean = gauss_blur(gray, sigma, sigma);
    let diff: Vec<u8> = gray
        .data()
        .par_iter()
        .zip(mean.data().par_iter())
        .map(|(&o, &m)| o.abs_diff(m))
        .collect();
    let variation = gauss_blur(&GrayImage::from_raw(w, h, diff), sigma, sigma);
    let threshold = bimodal_threshold(&histogram64(&variation), 0);
    let data = gray
        .data()
        .par_iter()
        .zip(mean.data().par_iter())
        .zip(variation.data().par_iter())
        .map(|((&o, &m), &var)| {
            if (var as u32) < threshold {
                clip255((k * m as f32 + (1.0 - k) * o as f32 + 0.5) as f64)
            } else {
                o
            }
        })
        .collect();
    GrayImage::from_raw(w, h, data)
}

/// GrainEM (`binarizeGrainEM()`): [`grain_filter`] with twice the radius, then [`em_denoise`]
/// with the radius (both with `k`), then the bimodal threshold with `delta`.
pub fn binarize_grain_em(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    let k = k as f32;
    if gray.is_empty() || k == 0.0 {
        return binarize_bimodal(gray, delta);
    }
    let r = radius(win);
    let grain = grain_filter(gray, 2 * r, k);
    binarize_bimodal(&em_denoise(&grain, r, k), delta)
}

/// `grayMScaleMap()`. The map starts at the mid-range of the image. Then, for block sizes from
/// about half the image size down to about the radius, the image is covered with blocks of 1.5
/// times the block size every block size; for every block, in row order, the map values under
/// it become `senspos * value + sensinv * mid-range of the block`, with
/// `senspos = 1 / (k + 1)` and `sensinv = k / (k + 1)` (swapped, with `|k|`, for `k < 0`).
///
/// Every update of a pixel depends only on its value and on the block, so the port applies the
/// blocks over each pixel in the fork's order, row by row in parallel.
fn multiscale_map(gray: &GrayImage, r: usize, coef: f32) -> Vec<u8> {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let half = (w + h) >> 1;
    let (mut block, mut levels) = (1usize, 0usize);
    while block < half {
        levels += 1;
        block <<= 1;
    }
    block >>= 1;
    let mut smallest = 1usize;
    while smallest < r && levels > 1 {
        levels -= 1;
        smallest <<= 1;
    }

    let (lo, hi) = gray
        .data()
        .par_iter()
        .fold(|| (255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)))
        .reduce(|| (255, 0), |a, b| (a.0.min(b.0), a.1.max(b.1)));
    let start = ((hi as u32 + lo as u32) as f32 * 0.5 + 0.5) as u8;
    let mut map = vec![start; w * h];

    let (senspos, sensinv) = if coef < 0.0 {
        let s = -coef;
        (s / (s + 1.0), 1.0 / (s + 1.0))
    } else {
        (1.0 / (coef + 1.0), coef / (coef + 1.0))
    };

    for _ in 0..levels {
        let bl = block;
        if bl == 0 {
            break;
        }
        let over = (1.5f32 * bl as f32) as usize;
        let (blocks_h, blocks_w) = (h.div_ceil(bl), w.div_ceil(bl));
        let mids: Vec<f32> = (0..blocks_h)
            .into_par_iter()
            .flat_map_iter(|i| {
                let mut lo = vec![255u8; blocks_w];
                let mut hi = vec![0u8; blocks_w];
                for y in i * bl..(i * bl + over).min(h) {
                    let row = gray.row(y as u32);
                    for (j, (lo, hi)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                        let x0 = j * bl;
                        for &v in &row[x0..(x0 + over).min(w)] {
                            *lo = (*lo).min(v);
                            *hi = (*hi).max(v);
                        }
                    }
                }
                lo.into_iter()
                    .zip(hi)
                    .map(move |(lo, hi)| (hi as u32 + lo as u32) as f32 * 0.5 * sensinv)
            })
            .collect();
        map.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            // The block rows covering `y`: `i * bl <= y < i * bl + over`.
            let first = if y >= over { (y - over) / bl + 1 } else { 0 };
            for i in first..=y / bl {
                for (j, &mid) in mids[i * blocks_w..(i + 1) * blocks_w].iter().enumerate() {
                    let x0 = j * bl;
                    for v in &mut row[x0..(x0 + over).min(w)] {
                        *v = clip255((*v as f32 * senspos + mid + 0.5) as f64);
                    }
                }
            }
        });
        block >>= 1;
    }
    map
}

/// MultiScale (`binarizeMScale()`): the map of [`multiscale_map`]; pixels darker than
/// `map + delta` are black.
pub fn binarize_multiscale(gray: &GrayImage, win: u32, k: f64, delta: i32) -> BinaryImage {
    if gray.is_empty() {
        return BinaryImage::new(gray.width(), gray.height());
    }
    binarize_with_map(gray, &multiscale_map(gray, radius(win), k as f32), delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binarize::binarize_edge_adapt;

    /// A linear congruential generator, for reproducible test images.
    struct Lcg(u32);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0 >> 16
        }
    }

    fn random_image(w: u32, h: u32, seed: u32) -> GrayImage {
        let mut rng = Lcg(seed);
        let data = (0..w * h).map(|_| rng.next() as u8).collect();
        GrayImage::from_raw(w, h, data)
    }

    /// A synthetic text page of 320×240 pixels: lines of "words" of 4 to 8 vertical strokes
    /// (3 pixels wide and apart, 12 tall) every 24 pixels, in ink of level 40, on paper that goes
    /// from `paper.0` (top left) to `paper.1` (bottom right), plus uniform noise of `±noise`.
    /// Returns the image and its ink mask.
    fn text_page(paper: (f64, f64), noise: u32) -> (GrayImage, Vec<bool>) {
        let (w, h) = (320usize, 240usize);
        let mut rng = Lcg(12345);
        let mut ink = vec![false; w * h];
        for y0 in (16..h - 24).step_by(24) {
            let mut x = 16;
            while x + 3 <= w - 16 {
                for _ in 0..4 + rng.next() % 5 {
                    if x + 3 > w - 16 {
                        break;
                    }
                    for y in y0..y0 + 12 {
                        ink[y * w + x..y * w + x + 3].fill(true);
                    }
                    x += 6;
                }
                x += 12;
            }
        }
        let mut g = GrayImage::new(w as u32, h as u32);
        for y in 0..h {
            for x in 0..w {
                let t = (x + y) as f64 / (w + h - 2) as f64;
                let base = if ink[y * w + x] {
                    40.0
                } else {
                    paper.0 + (paper.1 - paper.0) * t
                };
                let n = (rng.next() % (2 * noise + 1)) as f64 - noise as f64;
                g.set(
                    x as u32,
                    y as u32,
                    (base + n).round().clamp(0.0, 255.0) as u8,
                );
            }
        }
        (g, ink)
    }

    /// The share of the ink that is black, and the share of the paper more than 2 pixels away
    /// from any ink that is black.
    fn score(b: &BinaryImage, ink: &[bool]) -> (f64, f64) {
        let (w, h) = (b.width() as i64, b.height() as i64);
        let is_ink =
            |x: i64, y: i64| x >= 0 && y >= 0 && x < w && y < h && ink[(y * w + x) as usize];
        let (mut ink_total, mut ink_found, mut paper_total, mut paper_black) = (0, 0, 0, 0);
        for y in 0..h {
            for x in 0..w {
                let black = b.get(x as u32, y as u32);
                if is_ink(x, y) {
                    ink_total += 1;
                    ink_found += black as u32;
                } else if !(-2..=2).any(|dy| (-2..=2).any(|dx| is_ink(x + dx, y + dy))) {
                    paper_total += 1;
                    paper_black += black as u32;
                }
            }
        }
        (
            ink_found as f64 / ink_total as f64,
            paper_black as f64 / paper_total as f64,
        )
    }

    /// The standard page of the tests: paper from 190 to 240, noise ±4.
    fn page() -> (GrayImage, Vec<bool>) {
        text_page((190.0, 240.0), 4)
    }

    #[track_caller]
    fn assert_finds_text(name: &str, b: &BinaryImage, ink: &[bool], min_recall: f64, max_fp: f64) {
        let (recall, fp) = score(b, ink);
        assert!(
            recall >= min_recall && fp <= max_fp,
            "{name}: found {:.2}% of the ink, blackened {:.3}% of the paper",
            recall * 100.0,
            fp * 100.0
        );
    }

    #[test]
    fn bimodal_threshold_splits_two_peaks() {
        let mut hist = [0u64; 256];
        hist[30] = 300;
        hist[35] = 100;
        hist[210] = 1000;
        hist[220] = 2000;
        let t = bimodal_threshold(&hist, 0);
        assert!(t > 35 && t <= 210, "threshold {t}");
        // Equal weights: halfway between the class means (32 and about 217).
        assert!(t.abs_diff(124) <= 1, "threshold {t}");
        let thicker = bimodal_threshold(&hist, 40);
        let thinner = bimodal_threshold(&hist, -40);
        assert!(thinner < t && t < thicker, "{thinner} {t} {thicker}");
        assert_eq!(bimodal_threshold(&[0; 256], 0), 128);
        // A flat image stays white.
        let mut flat = [0u64; 256];
        flat[200] = 5;
        assert_eq!(bimodal_threshold(&flat, 0), 200);
    }

    #[test]
    fn bimodal_binarization_splits_ink_from_paper() {
        let (g, ink) = page();
        assert_finds_text("bimodal", &binarize_bimodal(&g, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn dominant_value_finds_the_paper() {
        let mut hist = [0u64; 256];
        hist[40] = 500;
        hist[200..=210].fill(100);
        let d = dominant_value(&hist);
        assert!((195..=210).contains(&d), "dominant {d}");
    }

    #[test]
    fn mean_finds_text() {
        let (g, ink) = page();
        assert_finds_text("mean", &binarize_mean(&g, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn bmtiled_finds_text() {
        let (g, ink) = page();
        assert_finds_text(
            "bmtiled",
            &binarize_bmtiled(&g, 31, 0.75, 0),
            &ink,
            0.99,
            0.001,
        );
    }

    #[test]
    fn niblack_finds_text() {
        let (g, ink) = page();
        assert_finds_text(
            "niblack",
            &binarize_niblack(&g, 31, 0.2, -40),
            &ink,
            0.99,
            0.001,
        );
        // Without the adjustment, Niblack turns some of the noise of empty paper black.
        let (_, fp) = score(&binarize_niblack(&g, 31, 0.2, 0), &ink);
        assert!(fp > 0.01, "{fp}");
    }

    #[test]
    fn gatos_finds_text() {
        let (g, ink) = page();
        assert_finds_text("gatos", &binarize_gatos(&g, 31, 0.2, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn gatos_background_grows_its_window_like_the_fork() {
        // Brute-force port of the loop of binarizeGatosBG().
        fn reference(src: &GrayImage, fg: &BinaryImage, r: usize) -> Vec<u8> {
            let (w, h) = (src.width() as i64, src.height() as i64);
            let ws = 2 * r as i64 + 1;
            let mut out = src.data().to_vec();
            for y in 0..h {
                for x in 0..w {
                    if !fg.get(x as u32, y as u32) {
                        continue;
                    }
                    let (mut side, mut n, mut sum) = (0i64, 0u64, 0u64);
                    while n == 0 && (side < 2 * w || side < 2 * h) {
                        side += ws;
                        let (l, t) = (x - (side - 1) / 2, y - (side - 1) / 2);
                        let (r, b) = ((l + side).min(w), (t + side).min(h));
                        (n, sum) = (0, 0);
                        for yy in t.max(0)..b {
                            for xx in l.max(0)..r {
                                if !fg.get(xx as u32, yy as u32) {
                                    n += 1;
                                    sum += src.get(xx as u32, yy as u32) as u64;
                                }
                            }
                        }
                    }
                    if let Some(average) = (sum + n / 2).checked_div(n) {
                        out[(y * w + x) as usize] = average as u8;
                    }
                }
            }
            out
        }

        let src = random_image(70, 50, 7);
        let mut rng = Lcg(99);
        let mut fg = BinaryImage::new(70, 50);
        for y in 0..50 {
            for x in 0..70 {
                let block = (5..45).contains(&x) && (4..40).contains(&y);
                fg.set(x, y, block || rng.next().is_multiple_of(3));
            }
        }
        for r in [1, 2, 4] {
            assert_eq!(
                gatos_background(&src, &fg, r),
                reference(&src, &fg, r),
                "radius {r}"
            );
        }
        // Without any background, everything keeps its value.
        let all = BinaryImage::filled(70, 50, crate::binary::BWColor::Black);
        assert_eq!(gatos_background(&src, &all, 2), src.data());
    }

    #[test]
    fn nick_finds_text() {
        let (g, ink) = page();
        assert_finds_text("nick", &binarize_nick(&g, 31, 0.1, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn singh_finds_text() {
        let (g, ink) = page();
        assert_finds_text("singh", &binarize_singh(&g, 31, 0.3, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn fox_finds_text() {
        let (g, ink) = page();
        assert_finds_text("fox", &binarize_fox(&g, 31, 0.3, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn laab_finds_text() {
        let (g, ink) = page();
        assert_finds_text("laab", &binarize_laab(&g, 51, 0.1, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn lcam_finds_text() {
        let (g, ink) = page();
        assert_finds_text("lcam", &binarize_lcam(&g, 11, 0.75, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn wan_finds_text() {
        let (g, ink) = page();
        assert_finds_text("wan", &binarize_wan(&g, 31, 0.3, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn obbpm_finds_text() {
        let (g, ink) = page();
        assert_finds_text("obbpm", &binarize_obbpm(&g, 31, 0.1, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn edge_adapt_finds_text() {
        let (g, ink) = page();
        let b = binarize_edge_adapt(&g, (11, 11), 0.75, 0);
        assert_finds_text("edgeadapt", &b, &ink, 0.99, 0.001);
    }

    #[test]
    fn robust_finds_text() {
        let (g, ink) = page();
        assert_finds_text(
            "robust",
            &binarize_robust(&g, 21, 0.2, 0),
            &ink,
            0.99,
            0.001,
        );
    }

    #[test]
    fn grain_finds_text() {
        let (g, ink) = page();
        assert_finds_text("grain", &binarize_grain(&g, 31, 0.75, 0), &ink, 0.99, 0.001);
    }

    #[test]
    fn grain_em_finds_text() {
        let (g, ink) = page();
        assert_finds_text(
            "grainem",
            &binarize_grain_em(&g, 11, 0.75, 0),
            &ink,
            0.98,
            0.001,
        );
    }

    #[test]
    fn multiscale_finds_text() {
        let (g, ink) = page();
        assert_finds_text(
            "multiscale",
            &binarize_multiscale(&g, 41, 0.2, 0),
            &ink,
            0.99,
            0.001,
        );
    }

    #[test]
    fn multiscale_map_matches_the_fork_order() {
        // Direct port of grayMScaleMap(), one block after the other.
        fn reference(src: &GrayImage, radius: usize, coef: f32) -> Vec<u8> {
            let (w, h) = (src.width() as usize, src.height() as usize);
            let s = src.data();
            let (mut blsz, mut level) = (1usize, 0usize);
            while blsz < (h + w) >> 1 {
                level += 1;
                blsz <<= 1;
            }
            blsz >>= 1;
            let mut rsz = 1;
            while rsz < radius && level > 1 {
                level -= 1;
                rsz <<= 1;
            }
            let (lo, hi) = (*s.iter().min().unwrap(), *s.iter().max().unwrap());
            let mut g = vec![((hi as u32 + lo as u32) as f32 * 0.5 + 0.5) as u8; w * h];
            let sens = coef.abs();
            let (senspos, sensinv) = if coef < 0.0 {
                (sens / (sens + 1.0), 1.0 / (sens + 1.0))
            } else {
                (1.0 / (sens + 1.0), sens / (sens + 1.0))
            };
            for _ in 0..level {
                let over = (1.5f32 * blsz as f32) as usize;
                for i in 0..h.div_ceil(blsz) {
                    let (y0, y1) = (i * blsz, (i * blsz + over).min(h));
                    for j in 0..w.div_ceil(blsz) {
                        let (x0, x1) = (j * blsz, (j * blsz + over).min(w));
                        let (mut lo, mut hi) = (s[y0 * w + x0], s[y0 * w + x0]);
                        for y in y0..y1 {
                            for &v in &s[y * w + x0..y * w + x1] {
                                lo = lo.min(v);
                                hi = hi.max(v);
                            }
                        }
                        let mid = (hi as u32 + lo as u32) as f32 * 0.5 * sensinv;
                        for y in y0..y1 {
                            for v in &mut g[y * w + x0..y * w + x1] {
                                let t = *v as f32 * senspos + mid + 0.5;
                                *v = if t < 0.0 {
                                    0
                                } else if t < 255.0 {
                                    t as u8
                                } else {
                                    255
                                };
                            }
                        }
                    }
                }
                blsz >>= 1;
            }
            g
        }

        for (w, h, r, coef) in [
            (37, 23, 1, 0.2f32),
            (64, 64, 3, 0.2),
            (100, 7, 10, -0.5),
            (61, 90, 2, 1.5),
            (1, 1, 1, 0.2),
            (5, 3, 20, 0.0),
        ] {
            let src = random_image(w, h, w * 31 + h);
            assert_eq!(
                multiscale_map(&src, r, coef),
                reference(&src, r, coef),
                "{w}x{h}, radius {r}, coef {coef}"
            );
        }
    }

    #[test]
    fn adjustments_thicken_and_thin() {
        // On a page with soft stroke edges, a positive delta adds black pixels and a negative
        // one removes some.
        let g = gauss_blur(&page().0, 1.0, 1.0);
        type Method = fn(&GrayImage, u32, f64, i32) -> BinaryImage;
        let methods: [(&str, Method, u32, f64); 16] = [
            ("mean", |g, _, _, delta| binarize_mean(g, delta), 0, 0.0),
            ("bmtiled", binarize_bmtiled, 31, 0.75),
            ("niblack", binarize_niblack, 31, 0.2),
            ("gatos", binarize_gatos, 31, 0.2),
            ("nick", binarize_nick, 31, 0.1),
            ("singh", binarize_singh, 31, 0.3),
            ("fox", binarize_fox, 31, 0.3),
            ("laab", binarize_laab, 51, 0.1),
            ("lcam", binarize_lcam, 11, 0.75),
            ("wan", binarize_wan, 31, 0.3),
            ("obbpm", binarize_obbpm, 31, 0.1),
            ("robust", binarize_robust, 21, 0.2),
            ("grain", binarize_grain, 31, 0.75),
            ("grainem", binarize_grain_em, 11, 0.75),
            ("multiscale", binarize_multiscale, 41, 0.2),
            (
                "bimodal",
                |g, _, _, delta| binarize_bimodal(g, delta),
                0,
                0.0,
            ),
        ];
        for (name, method, win, k) in methods {
            let base = method(&g, win, k, 0).count_black();
            let thick = method(&g, win, k, 20).count_black();
            let thin = method(&g, win, k, -20).count_black();
            assert!(
                thin <= base && base <= thick,
                "{name}: {thin} {base} {thick}"
            );
            assert!(thin < thick, "{name}: the adjustment does nothing");
        }
    }

    #[test]
    fn every_method_handles_tiny_and_empty_images() {
        type Method = fn(&GrayImage, u32, f64, i32) -> BinaryImage;
        let methods: [Method; 14] = [
            binarize_bmtiled,
            binarize_niblack,
            binarize_gatos,
            binarize_nick,
            binarize_singh,
            binarize_fox,
            binarize_laab,
            binarize_lcam,
            binarize_wan,
            binarize_obbpm,
            binarize_robust,
            binarize_grain,
            binarize_grain_em,
            binarize_multiscale,
        ];
        for (w, h) in [(0, 0), (0, 5), (1, 1), (2, 3), (33, 1), (1, 40)] {
            let g = random_image(w, h, 3);
            for method in methods {
                for win in [1, 3, 200] {
                    let b = method(&g, win, 0.3, 0);
                    assert_eq!(b.size(), (w, h));
                }
            }
            assert_eq!(binarize_mean(&g, 0).size(), (w, h));
            assert_eq!(binarize_bimodal(&g, 0).size(), (w, h));
        }
    }
}

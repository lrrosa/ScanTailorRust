//! Global and local binarization. Port of `imageproc/BinaryThreshold` and `imageproc/Binarize`.
//!
//! The local methods (Sauvola, Wolf, Window, Bradley, Grad, EdgePlus/BlurDiv/EdgeDiv) use the
//! same formulas as ScanTailor Universal. The window statistics are computed with sliding column
//! sums instead of full integral images, so memory stays O(width) per worker thread even for
//! 600 DPI pages, while the results are identical.
//!
//! The other methods come from the scantailor-experimental fork: see [`experimental`].

use rayon::prelude::*;

use crate::binary::BinaryImage;
use crate::gray::GrayImage;

pub mod experimental;
pub mod light;

pub use experimental::{
    bimodal_threshold, binarize_bimodal, binarize_bmtiled, binarize_fox, binarize_gatos,
    binarize_grain, binarize_grain_em, binarize_laab, binarize_lcam, binarize_mean,
    binarize_multiscale, binarize_niblack, binarize_nick, binarize_obbpm, binarize_robust,
    binarize_singh, binarize_wan,
};

/// Otsu threshold from a histogram. Returns a ScanTailor `BinaryThreshold`: pixels with
/// `value < threshold` are black.
pub fn otsu_threshold(hist: &[u32; 256]) -> u8 {
    let mut pixels_by_threshold = [0i64; 256];
    let mut moment_by_threshold = [0i64; 256];
    pixels_by_threshold[0] = hist[0] as i64;
    for i in 1..256 {
        pixels_by_threshold[i] = pixels_by_threshold[i - 1] + hist[i] as i64;
        moment_by_threshold[i] = moment_by_threshold[i - 1] + hist[i] as i64 * i as i64;
    }
    let total_pixels = pixels_by_threshold[255];
    let total_moment = moment_by_threshold[255];
    let mut max_variance = 0.0f64;
    let mut first_best: i32 = -1;
    let mut last_best: i32 = -1;
    for i in 0..256 {
        let below = pixels_by_threshold[i];
        let above = total_pixels - below;
        if below > 0 && above > 0 {
            let moment_below = moment_by_threshold[i];
            let moment_above = total_moment - moment_below;
            let mean_below = moment_below as f64 / below as f64;
            let mean_above = moment_above as f64 / above as f64;
            let diff = mean_below - mean_above;
            let variance = diff * diff * below as f64 * above as f64;
            if variance > max_variance {
                max_variance = variance;
                first_best = i as i32;
                last_best = i as i32;
            } else if variance == max_variance {
                last_best = i as i32;
            }
        }
    }
    // Compensate the "< threshold" vs "<= threshold" difference, then take the middle.
    first_best += 1;
    last_best += 1;
    ((first_best + last_best) >> 1).clamp(0, 255) as u8
}

pub fn otsu_threshold_of(gray: &GrayImage) -> u8 {
    otsu_threshold(&gray.histogram())
}

/// `binarizeOtsu(src, delta)`.
pub fn binarize_otsu(gray: &GrayImage, delta: i32) -> BinaryImage {
    let t = (otsu_threshold_of(gray) as i32)
        .saturating_add(delta)
        .clamp(0, 255) as u8;
    BinaryImage::from_gray(gray, t)
}

/// The threshold filters of ScanTailor Universal's output stage (Otsu, Sauvola, Wolf, Window,
/// Bradley, Grad, EdgePlus, BlurDiv, EdgeDiv) and those added by the scantailor-experimental
/// fork. The names are the ones of the fork's project files.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThresholdMethod {
    /// Global: Otsu's threshold.
    Otsu,
    /// Global: distance from the dominant gray level ("MeanDelta").
    Mean,
    /// Bimodal thresholds of tiles, interpolated and mixed with the global one.
    BmTiled,
    Niblack,
    /// Gatos et al.: Wiener filter, Niblack, background estimation.
    Gatos,
    Sauvola,
    Wolf,
    Window,
    Bradley,
    /// N.I.C.K. (Khurshid et al.).
    Nick,
    Grad,
    Singh,
    /// Wolf with Singh's contrast term.
    Fox,
    /// Local Adaptive Automatic Binarisation.
    Laab,
    /// Local contrast and mean.
    Lcam,
    /// Mustafa and Kader: Sauvola over the average of the mean and the maximum.
    Wan,
    /// Overlay-modified BBPM.
    Obbpm,
    EdgePlus,
    BlurDiv,
    EdgeDiv,
    /// EdgeDiv with the EdgePlus weight estimated from the image.
    EdgeAdapt,
    /// "OFF center-surround cells" filter, then a bimodal threshold.
    Robust,
    /// High-pass "grain extract" filter, then a bimodal threshold.
    Grain,
    /// Grain followed by a denoiser of flat areas.
    GrainEm,
    /// Mid-range of the minimum and maximum over blocks of decreasing size.
    MultiScale,
}

impl ThresholdMethod {
    /// All methods, in the order of the fork's menu.
    pub const ALL: [ThresholdMethod; 25] = [
        ThresholdMethod::Otsu,
        ThresholdMethod::Mean,
        ThresholdMethod::BmTiled,
        ThresholdMethod::Niblack,
        ThresholdMethod::Gatos,
        ThresholdMethod::Sauvola,
        ThresholdMethod::Wolf,
        ThresholdMethod::Window,
        ThresholdMethod::Bradley,
        ThresholdMethod::Nick,
        ThresholdMethod::Grad,
        ThresholdMethod::Singh,
        ThresholdMethod::Fox,
        ThresholdMethod::Laab,
        ThresholdMethod::Lcam,
        ThresholdMethod::Wan,
        ThresholdMethod::Obbpm,
        ThresholdMethod::EdgePlus,
        ThresholdMethod::BlurDiv,
        ThresholdMethod::EdgeDiv,
        ThresholdMethod::EdgeAdapt,
        ThresholdMethod::Robust,
        ThresholdMethod::Grain,
        ThresholdMethod::GrainEm,
        ThresholdMethod::MultiScale,
    ];

    /// The name used on the command line and in project files.
    pub fn name(self) -> &'static str {
        match self {
            ThresholdMethod::Otsu => "otsu",
            ThresholdMethod::Mean => "mean",
            ThresholdMethod::BmTiled => "bmtiled",
            ThresholdMethod::Niblack => "niblack",
            ThresholdMethod::Gatos => "gatos",
            ThresholdMethod::Sauvola => "sauvola",
            ThresholdMethod::Wolf => "wolf",
            ThresholdMethod::Window => "window",
            ThresholdMethod::Bradley => "bradley",
            ThresholdMethod::Nick => "nick",
            ThresholdMethod::Grad => "grad",
            ThresholdMethod::Singh => "singh",
            ThresholdMethod::Fox => "fox",
            ThresholdMethod::Laab => "laab",
            ThresholdMethod::Lcam => "lcam",
            ThresholdMethod::Wan => "wan",
            ThresholdMethod::Obbpm => "obbpm",
            ThresholdMethod::EdgePlus => "edgeplus",
            ThresholdMethod::BlurDiv => "blurdiv",
            ThresholdMethod::EdgeDiv => "edgediv",
            ThresholdMethod::EdgeAdapt => "edgeadapt",
            ThresholdMethod::Robust => "robust",
            ThresholdMethod::Grain => "grain",
            ThresholdMethod::GrainEm => "grainem",
            ThresholdMethod::MultiScale => "multiscale",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|m| m.name().eq_ignore_ascii_case(s))
    }

    /// Whether the window size and the coefficient affect the result: all methods but the two
    /// global ones, Otsu and Mean, which only take the adjustment.
    pub fn uses_window(self) -> bool {
        !matches!(self, ThresholdMethod::Otsu | ThresholdMethod::Mean)
    }

    /// The window size (pixels) and coefficient the method is meant to be used with. For the
    /// methods of ScanTailor Universal these are its defaults, 200 and 0.3; for the others,
    /// the values that scantailor-experimental's "default" button sets (its radius `r` is a
    /// window of `2r + 1` pixels).
    pub fn suggested_window_coef(self) -> (u32, f64) {
        match self {
            ThresholdMethod::BmTiled => (101, 0.75),
            ThresholdMethod::Niblack | ThresholdMethod::Gatos => (201, 0.2),
            ThresholdMethod::Singh | ThresholdMethod::Fox | ThresholdMethod::Wan => (201, 0.3),
            ThresholdMethod::Nick | ThresholdMethod::Obbpm => (201, 0.1),
            ThresholdMethod::Laab => (51, 0.1),
            ThresholdMethod::Lcam | ThresholdMethod::EdgeAdapt | ThresholdMethod::GrainEm => {
                (11, 0.75)
            }
            ThresholdMethod::Robust | ThresholdMethod::MultiScale => (41, 0.2),
            ThresholdMethod::Grain => (31, 0.75),
            ThresholdMethod::Otsu
            | ThresholdMethod::Mean
            | ThresholdMethod::Sauvola
            | ThresholdMethod::Wolf
            | ThresholdMethod::Window
            | ThresholdMethod::Bradley
            | ThresholdMethod::Grad
            | ThresholdMethod::EdgePlus
            | ThresholdMethod::BlurDiv
            | ThresholdMethod::EdgeDiv => (200, 0.3),
        }
    }
}

/// Clipped window bounds `[lo, hi)` around `c`, the way Binarize.cpp computes them.
#[inline]
fn window_bounds(c: usize, size: usize, win: usize) -> (usize, usize) {
    let lower_half = win >> 1;
    let upper_half = win - lower_half;
    (c.saturating_sub(lower_half), (c + upper_half).min(size))
}

/// Calls `f(y, means, deviations)` for every row and collects the results in row order.
/// `means[x]` / `deviations[x]` are the mean and standard deviation of the window centered at
/// `(x, y)` (clipped to the image). Deviations are only computed if `with_dev` is set.
pub fn window_stats_map<T: Send>(
    gray: &GrayImage,
    win_w: u32,
    win_h: u32,
    with_dev: bool,
    f: impl Fn(u32, &[f64], &[f64]) -> T + Sync,
) -> Vec<T> {
    let w = gray.width() as usize;
    let h = gray.height() as usize;
    let (win_w, win_h) = (win_w.max(1) as usize, win_h.max(1) as usize);
    const BAND: usize = 32;
    let nbands = h.div_ceil(BAND);
    let bands: Vec<Vec<T>> = (0..nbands)
        .into_par_iter()
        .map(|b| {
            let y0 = b * BAND;
            let y1 = (y0 + BAND).min(h);
            let mut col_sum = vec![0u64; w];
            let mut col_sq = vec![0u64; w];
            let mut pre_sum = vec![0u64; w + 1];
            let mut pre_sq = vec![0u64; w + 1];
            let mut means = vec![0f64; w];
            let mut devs = vec![0f64; w];
            let (mut top, mut bottom) = window_bounds(y0, h, win_h);
            for r in top..bottom {
                for (x, &v) in gray.row(r as u32).iter().enumerate() {
                    col_sum[x] += v as u64;
                    col_sq[x] += (v as u64) * (v as u64);
                }
            }
            let mut out = Vec::with_capacity(y1 - y0);
            for y in y0..y1 {
                let (nt, nb) = window_bounds(y, h, win_h);
                while bottom < nb {
                    for (x, &v) in gray.row(bottom as u32).iter().enumerate() {
                        col_sum[x] += v as u64;
                        col_sq[x] += (v as u64) * (v as u64);
                    }
                    bottom += 1;
                }
                while top < nt {
                    for (x, &v) in gray.row(top as u32).iter().enumerate() {
                        col_sum[x] -= v as u64;
                        col_sq[x] -= (v as u64) * (v as u64);
                    }
                    top += 1;
                }
                for x in 0..w {
                    pre_sum[x + 1] = pre_sum[x] + col_sum[x];
                    if with_dev {
                        pre_sq[x + 1] = pre_sq[x] + col_sq[x];
                    }
                }
                let rows = (bottom - top) as f64;
                for x in 0..w {
                    let (l, r) = window_bounds(x, w, win_w);
                    let area = rows * (r - l) as f64;
                    let mean = (pre_sum[r] - pre_sum[l]) as f64 / area;
                    means[x] = mean;
                    if with_dev {
                        let sqmean = (pre_sq[r] - pre_sq[l]) as f64 / area;
                        devs[x] = (sqmean - mean * mean).abs().sqrt();
                    }
                }
                out.push(f(y as u32, &means, &devs));
            }
            out
        })
        .collect();
    bands.into_iter().flatten().collect()
}

/// Assembles packed binary lines produced row by row.
fn binary_from_lines(w: u32, h: u32, lines: Vec<Vec<u32>>) -> BinaryImage {
    let mut img = BinaryImage::new(w, h);
    let wpl = img.words_per_line();
    for (y, line) in lines.into_iter().enumerate() {
        img.data_mut()[y * wpl..(y + 1) * wpl].copy_from_slice(&line);
    }
    img
}

fn pack(row: &[u8], wpl: usize, black: impl Fn(usize, u8) -> bool) -> Vec<u32> {
    let mut line = vec![0u32; wpl];
    for (x, &v) in row.iter().enumerate() {
        if black(x, v) {
            line[x >> 5] |= (1u32 << 31) >> (x & 31);
        }
    }
    line
}

/// Sauvola: `T = mean * (1 - k * (1 - (dev/128 + delta/128)))`.
pub fn binarize_sauvola(gray: &GrayImage, win: (u32, u32), k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = (w as usize).div_ceil(32);
    let frac_d = delta as f64 / 128.0;
    let lines = window_stats_map(gray, win.0, win.1, true, |y, means, devs| {
        pack(gray.row(y), wpl, |x, v| {
            let t = means[x] * (1.0 - k * (1.0 - (devs[x] / 128.0 + frac_d)));
            (v as f64) < t
        })
    });
    binary_from_lines(w, h, lines)
}

/// Wolf-Jolion. Pixels darker than `lower_bound` are always black, brighter than `upper_bound`
/// always white.
pub fn binarize_wolf(
    gray: &GrayImage,
    win: (u32, u32),
    lower_bound: u8,
    upper_bound: u8,
    k: f64,
    delta: i32,
) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = (w as usize).div_ceil(32);
    let min_gray = gray.darkest() as f64;
    let max_dev = window_stats_map(gray, win.0, win.1, true, |_, _, devs| {
        devs.iter().copied().fold(0.0f64, f64::max)
    })
    .into_iter()
    .fold(1.0f64, f64::max);
    let frac_d = delta as f64 / 128.0;
    let lines = window_stats_map(gray, win.0, win.1, true, |y, means, devs| {
        pack(gray.row(y), wpl, |x, v| {
            let base = means[x] - min_gray;
            let frac_sn = devs[x] / max_dev;
            let t = base * (1.0 - k * (1.0 - (frac_sn + frac_d))) + min_gray;
            v < lower_bound || (v <= upper_bound && (v as f64) < t)
        })
    });
    binary_from_lines(w, h, lines)
}

/// "Window" method by zvezdochiot (ScanTailor Universal).
pub fn binarize_window(
    gray: &GrayImage,
    win: (u32, u32),
    lower_bound: u8,
    upper_bound: u8,
    k: f64,
    delta: i32,
) -> BinaryImage {
    let (w, h) = gray.size();
    if w == 0 || h == 0 {
        return BinaryImage::new(w, h);
    }
    let wpl = (w as usize).div_ceil(32);
    let total: u64 = gray.data().iter().map(|&v| v as u64).sum();
    let mean_full = total as f64 / (w as f64 * h as f64);
    let (dev_min, dev_max) = window_stats_map(gray, win.0, win.1, true, |_, _, devs| {
        devs.iter()
            .fold((256.0f64, 0.0f64), |(lo, hi), &d| (lo.min(d), hi.max(d)))
    })
    .into_iter()
    .fold((256.0f64, 0.0f64), |(lo, hi), (a, b)| {
        (lo.min(a), hi.max(b))
    });
    let dev_d = if dev_max > dev_min {
        dev_max - dev_min
    } else {
        1.0
    };
    let delta = delta as f64;
    let lines = window_stats_map(gray, win.0, win.1, true, |y, means, devs| {
        pack(gray.row(y), wpl, |x, v| {
            let (mean, dev) = (means[x], devs[x]);
            let md = (mean + 1.0 - delta) / (mean_full + dev + 1.0);
            let kdm = (mean_full + mean_full + 1.0) / (dev + 1.0);
            let kds = (dev - dev_min) / dev_d;
            let kd = 1.0 + kdm * kds;
            let t = mean * (1.0 - k * 3.0 * md / kd);
            v < lower_bound || (v <= upper_bound && (v as f64) < t)
        })
    });
    binary_from_lines(w, h, lines)
}

/// Bradley: `T = mean * (1 - k)`, black if `v < T + delta`.
pub fn binarize_bradley(gray: &GrayImage, win: (u32, u32), k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = (w as usize).div_ceil(32);
    let lines = window_stats_map(gray, win.0, win.1, false, |y, means, _| {
        pack(gray.row(y), wpl, |x, v| {
            let t = if k < 1.0 { means[x] * (1.0 - k) } else { 0.0 };
            (v as f64) < t + delta as f64
        })
    });
    binary_from_lines(w, h, lines)
}

/// Gradient-weighted mean by zvezdochiot.
pub fn binarize_grad(gray: &GrayImage, win: (u32, u32), k: f64, delta: i32) -> BinaryImage {
    let (w, h) = gray.size();
    let wpl = (w as usize).div_ceil(32);
    let gmean_rows: Vec<Vec<u8>> = window_stats_map(gray, win.0, win.1, false, |_, means, _| {
        means
            .iter()
            .map(|&m| (m + 0.5 + delta as f64).clamp(0.0, 255.0) as u8)
            .collect()
    });
    let (sum_g, sum_gi) = gmean_rows
        .par_iter()
        .enumerate()
        .map(|(y, gm)| {
            let mut sg = 0.0;
            let mut sgi = 0.0;
            for (&gi, &m) in gray.row(y as u32).iter().zip(gm) {
                let g = (m as f64 - gi as f64).abs();
                sg += g;
                sgi += gi as f64 * g;
            }
            (sg, sgi)
        })
        .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let gvalue = if sum_g > 0.0 { sum_gi / sum_g } else { 127.5 };
    let mean_grad = gvalue * (1.0 - k);
    let lines: Vec<Vec<u32>> = gmean_rows
        .par_iter()
        .enumerate()
        .map(|(y, gm)| {
            pack(gray.row(y as u32), wpl, |x, v| {
                (v as f64) < mean_grad + gm[x] as f64 * k
            })
        })
        .collect();
    binary_from_lines(w, h, lines)
}

/// EdgePlus (`kep`) and BlurDiv (`kbd`) prefilters followed by Otsu.
pub fn binarize_edge_div(
    gray: &GrayImage,
    win: (u32, u32),
    kep: f64,
    kbd: f64,
    delta: i32,
) -> BinaryImage {
    let (w, h) = gray.size();
    let rows: Vec<Vec<u8>> = window_stats_map(gray, win.0, win.1, false, |y, means, _| {
        gray.row(y)
            .iter()
            .zip(means)
            .map(|(&o, &mean)| {
                let origin = o as f64;
                let mut retval = origin;
                if kep > 0.0 {
                    let edge = (retval + 1.0) / (mean + 1.0) - 0.5;
                    let edgeplus = origin * edge;
                    retval = kep * edgeplus + (1.0 - kep) * origin;
                }
                if kbd > 0.0 {
                    let edgeinv = (mean + 1.0) / (retval + 1.0) - 0.5;
                    let edgenorm = kbd * edgeinv + (1.0 - kbd);
                    retval = if edgenorm > 0.0 {
                        origin / edgenorm
                    } else {
                        origin
                    };
                }
                retval.clamp(0.0, 255.0) as u8
            })
            .collect()
    });
    let filtered = GrayImage::from_raw(w, h, rows.concat());
    binarize_otsu(&filtered, delta)
}

/// EdgeAdapt: [`binarize_edge_div`] with the EdgePlus weight derived from the image, as in the
/// "adapt mode" of scantailor-experimental's `grayEdgeDivInPlace()` (`kep < 0`):
/// `kep = kbd * max(0, 1 - sum(d^2) / sum(d) / 64)` with `d = |pixel - mean|`. Pages with
/// strong contrast get little or no EdgePlus. Like the rest of the EdgeDiv family here, the
/// mean is the window mean of ScanTailor Universal (the fork uses a Gaussian blur of radius
/// `window / 2`) and the final threshold is Otsu's (the fork's is bimodal).
pub fn binarize_edge_adapt(gray: &GrayImage, win: (u32, u32), kbd: f64, delta: i32) -> BinaryImage {
    let (sum_d, sum_d2) = window_stats_map(gray, win.0, win.1, false, |y, means, _| {
        gray.row(y)
            .iter()
            .zip(means)
            .fold((0.0f64, 0.0f64), |(s, s2), (&v, &m)| {
                let d = (v as f64 - m).abs();
                (s + d, s2 + d * d)
            })
    })
    .into_iter()
    .fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let ratio = if sum_d > 0.0 { sum_d2 / sum_d } else { 0.0 };
    let kep = (1.0 - ratio / 64.0).max(0.0) * kbd;
    binarize_edge_div(gray, win, kep, kbd, delta)
}

/// Parameters of the local methods, as in `BlackWhiteOptions`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BinarizeParams {
    pub method: ThresholdMethod,
    /// Threshold adjustment (`thresholdAdjustment`): negative = thinner, positive = thicker.
    pub delta: i32,
    /// Window size in pixels (`thresholdWindowSize`, default 200).
    pub window: u32,
    /// Coefficient (`thresholdCoef`, default 0.3).
    pub coef: f64,
}

impl Default for BinarizeParams {
    fn default() -> Self {
        Self {
            method: ThresholdMethod::Otsu,
            delta: 0,
            window: 200,
            coef: 0.3,
        }
    }
}

/// The least and the most that Otsu's threshold is adjusted to, as in `adjustThreshold()`.
pub const OTSU_BOUNDS: (u8, u8) = (30, 225);

/// Dispatches to the configured method, like `OutputGenerator::binarize()` does.
/// For Otsu the histogram is restricted to `mask` (black = considered) when given, and the
/// adjusted threshold is kept within [`OTSU_BOUNDS`]. The other methods look at the whole image;
/// the mask only whitens the result.
pub fn binarize(
    gray: &GrayImage,
    params: &BinarizeParams,
    mask: Option<&BinaryImage>,
) -> BinaryImage {
    binarize_within(gray, params, mask, OTSU_BOUNDS)
}

/// [`binarize`] with the adjusted threshold of Otsu's method within `bounds`.
pub fn binarize_within(
    gray: &GrayImage,
    params: &BinarizeParams,
    mask: Option<&BinaryImage>,
    bounds: (u8, u8),
) -> BinaryImage {
    let window = params.window.max(1);
    let win = (window, window);
    let k = params.coef;
    let d = params.delta;
    let mut out = match params.method {
        ThresholdMethod::Otsu => {
            let hist = match mask {
                Some(m) => gray.histogram_masked(m),
                None => gray.histogram(),
            };
            let t = (otsu_threshold(&hist) as i32)
                .saturating_add(d)
                .clamp(bounds.0.into(), bounds.1.into()) as u8;
            BinaryImage::from_gray(gray, t)
        }
        ThresholdMethod::Mean => binarize_mean(gray, d),
        ThresholdMethod::BmTiled => binarize_bmtiled(gray, window, k, d),
        ThresholdMethod::Niblack => binarize_niblack(gray, window, k, d),
        ThresholdMethod::Gatos => binarize_gatos(gray, window, k, d),
        ThresholdMethod::Sauvola => binarize_sauvola(gray, win, k, d),
        ThresholdMethod::Wolf => binarize_wolf(gray, win, 1, 254, k, d),
        ThresholdMethod::Window => binarize_window(gray, win, 1, 254, k, d),
        ThresholdMethod::Bradley => binarize_bradley(gray, win, k, d),
        ThresholdMethod::Nick => binarize_nick(gray, window, k, d),
        ThresholdMethod::Grad => binarize_grad(gray, win, k, d),
        ThresholdMethod::Singh => binarize_singh(gray, window, k, d),
        ThresholdMethod::Fox => binarize_fox(gray, window, k, d),
        ThresholdMethod::Laab => binarize_laab(gray, window, k, d),
        ThresholdMethod::Lcam => binarize_lcam(gray, window, k, d),
        ThresholdMethod::Wan => binarize_wan(gray, window, k, d),
        ThresholdMethod::Obbpm => binarize_obbpm(gray, window, k, d),
        ThresholdMethod::EdgePlus => binarize_edge_div(gray, win, k, 0.0, d),
        ThresholdMethod::BlurDiv => binarize_edge_div(gray, win, 0.0, k, d),
        ThresholdMethod::EdgeDiv => binarize_edge_div(gray, win, k, k, d),
        ThresholdMethod::EdgeAdapt => binarize_edge_adapt(gray, win, k, d),
        ThresholdMethod::Robust => binarize_robust(gray, window, k, d),
        ThresholdMethod::Grain => binarize_grain(gray, window, k, d),
        ThresholdMethod::GrainEm => binarize_grain_em(gray, window, k, d),
        ThresholdMethod::MultiScale => binarize_multiscale(gray, window, k, d),
    };
    if let Some(m) = mask {
        out.and_assign(m);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bimodal() -> GrayImage {
        let mut g = GrayImage::filled(64, 64, 220);
        for y in 20..40 {
            for x in 10..50 {
                g.set(x, y, 30);
            }
        }
        g
    }

    #[test]
    fn otsu_splits_bimodal() {
        let t = otsu_threshold_of(&bimodal());
        assert!(t > 30 && t <= 220, "threshold {t}");
        let b = binarize_otsu(&bimodal(), 0);
        assert_eq!(b.count_black(), 20 * 40);
    }

    /// Any adjustment, window and coefficient gives an image, and soon: they come from the
    /// command line and from project files.
    #[test]
    fn every_method_takes_any_setting() {
        let g = bimodal();
        let started = std::time::Instant::now();
        for method in ThresholdMethod::ALL {
            for window in [0, 1, 2, 3, 1000, u32::MAX - 1, u32::MAX] {
                for coef in [0.0, 0.3, -5.0, 1e308, -1e308, f64::INFINITY, f64::NAN] {
                    for delta in [i32::MIN, -255, 0, 255, i32::MAX] {
                        let p = BinarizeParams {
                            method,
                            delta,
                            window,
                            coef,
                        };
                        assert_eq!(binarize(&g, &p, None).size(), (64, 64), "{p:?}");
                    }
                }
            }
        }
        let time = started.elapsed();
        assert!(time.as_secs() < 60, "{time:?}");
        // The largest adjustments are all or nothing, not the other way round.
        for method in [ThresholdMethod::Otsu, ThresholdMethod::MultiScale] {
            let black = |delta| {
                let p = BinarizeParams {
                    method,
                    delta,
                    ..Default::default()
                };
                binarize(&g, &p, None).count_black()
            };
            assert!(black(i32::MAX) >= black(100), "{method:?}");
            assert!(black(i32::MIN) <= black(-100), "{method:?}");
        }
    }

    #[test]
    fn window_stats_match_brute_force() {
        let mut g = GrayImage::new(23, 17);
        for (i, v) in g.data_mut().iter_mut().enumerate() {
            *v = ((i * 37) % 251) as u8;
        }
        let res = window_stats_map(&g, 5, 4, true, |y, m, d| (y, m.to_vec(), d.to_vec()));
        for (y, means, devs) in res {
            for x in 0..23usize {
                let (l, r) = window_bounds(x, 23, 5);
                let (t, b) = window_bounds(y as usize, 17, 4);
                let mut s = 0.0;
                let mut sq = 0.0;
                for yy in t..b {
                    for xx in l..r {
                        let v = g.get(xx as u32, yy as u32) as f64;
                        s += v;
                        sq += v * v;
                    }
                }
                let n = ((r - l) * (b - t)) as f64;
                let mean = s / n;
                let dev = (sq / n - mean * mean).abs().sqrt();
                assert!((means[x] - mean).abs() < 1e-9);
                assert!((devs[x] - dev).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn local_methods_find_text_on_gradient_background() {
        // A dark "glyph" on a background that goes from 120 to 250.
        let mut g = GrayImage::new(200, 100);
        for y in 0..100 {
            for x in 0..200 {
                g.set(x, y, (120 + x * 130 / 200) as u8);
            }
        }
        for y in 40..60 {
            for x in 150..160 {
                g.set(x, y, 40);
            }
        }
        for m in [
            ThresholdMethod::Sauvola,
            ThresholdMethod::Wolf,
            ThresholdMethod::Bradley,
        ] {
            let p = BinarizeParams {
                method: m,
                window: 41,
                coef: 0.3,
                delta: 0,
            };
            let b = binarize(&g, &p, None);
            assert!(b.get(155, 50), "{m:?} missed the glyph");
            assert!(!b.get(20, 10), "{m:?} blackened the background");
        }
    }
}

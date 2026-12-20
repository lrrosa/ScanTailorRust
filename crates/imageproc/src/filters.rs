//! The filters of the output stage of the scantailor-experimental fork
//! (<https://github.com/ImageProcessing-ElectronicPublications/scantailor-experimental>,
//! GPL-3.0-or-later): `OutputGenerator::colored()` of `src/stages/output/OutputGenerator.cpp`,
//! the filters of `src/imageproc/GrayImage.cpp`, `savGolFilter()` and `unPaperFilterInPlace()`.
//! Every function names the original it was ported from.
//!
//! The fork filters the gray of a page before anything else is done to it: each filter with a
//! coefficient other than 0 runs, in a fixed order ([`Filter::ALL`]), on the gray image, and a
//! color page then takes the new brightness ([`transfer_brightness`]). UnPaper runs last, on the
//! colors. Each filter has a size (a radius in pixels, or a number of iterations) and a
//! coefficient from -1 to 1, mostly the weight of the filtered image in a mix with the original:
//! 1 is the filter alone, a negative coefficient goes the other way (Blur/Sharpen).
//!
//! Deviations from the fork:
//! - Retinex clamps its ratio image to 255, where the fork's conversion wraps around (a light
//!   pixel on a darker surround came out dark).
//! - Equalize leaves an image of fewer than 256 pixels as it is (the fork divides by zero).
//! - Smooth solves its least-squares fit with positions centered on the window, which gives the
//!   same kernel with less rounding error; a kernel that cannot be computed (too high a degree
//!   for the window) leaves the image as it is, as does a window larger than the image.
//! - The fork's automatic RIS undefect, which sharpens a page scaled to another resolution, is
//!   not applied: every filter here is off unless asked for.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::binarize::experimental::{
    bimodal_threshold, clip255, em_denoise, grain_filter, histogram64, robust_filter, wiener_filter,
};
use crate::gauss::gauss_blur;
use crate::gray::{GrayImage, RgbImage, qgray};
use crate::scale::scale_to_gray;

/// A filter of the fork's output stage, in the order of its chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Filter {
    /// Contrast curve around the mean level (`grayCurveFilter()`); no size.
    Curve,
    /// Square curve, darker mid-tones (`graySqrFilter()`); no size.
    Sqr,
    /// Sharpening by the difference from the image scaled down by the size and back up
    /// (`grayRISundefect()`).
    #[serde(rename = "ris")]
    RisUndefect,
    /// Deblurring by five iterations against a Gaussian blur (`grayDeBlur5()`).
    Deblur5,
    /// Stretches the levels of the blurred image to the full range (`grayAutoLevel()`).
    AutoLevel,
    /// Overlays of two blurs, evening out the brightness (`grayBalance()`).
    Balance,
    /// Overlay of the inverted blur (`grayOverBlur()`).
    OverBlur,
    /// Ratio of the image to its blur (`grayRetinex()`).
    Retinex,
    /// Subtracts the background, the median of a window (`graySubtractBG()`).
    SubtractBg,
    /// Histogram equalization (`grayEqualize()`).
    Equalize,
    /// Wiener denoiser (`grayWiener()`); the noise sigma is 255 times the squared coefficient.
    Wiener,
    /// K-nearest-neighbors denoiser (`grayKnnDenoiser()`).
    Knn,
    /// Smooths where the neighborhood varies little (`grayEMDenoiser()`).
    Em,
    /// Iterative edge-preserving despeckling of the gray image (`grayDespeckle()`).
    #[serde(rename = "cdespeckle")]
    Despeckle,
    /// Sigma filter (`graySigma()`).
    Sigma,
    /// Gaussian blur; a negative coefficient sharpens (unsharp mask) (`grayBlur()`).
    Blur,
    /// Savitzky-Golay smoothing (`smoothSavGol()`).
    Smooth,
    /// Overlay of the equalized blur, against halftone screens (`grayScreen()`).
    Screen,
    /// EdgePlus and BlurDiv (`grayEdgeDiv()`); a negative coefficient adapts EdgePlus.
    EdgeDiv,
    /// Lightens the paper around dark strokes (`grayRobust()`).
    Robust,
    /// High-pass filter that flattens the background (`grayGrain()`).
    Grain,
    /// Subtracts a Gaussian estimate of the background (`grayBGGauss()`).
    BgGauss,
    /// Comic-like flattening of tones (`grayComix()`).
    Comix,
    /// Engraving-like line pattern (`grayGravure()`).
    Engraving,
    /// 8x8 dot pattern (`grayDots8()`).
    Dots8,
    /// Sets the pixels near the main background color to that color, in iterations
    /// (`unPaperFilterInPlace()`); works on the colors, after the other filters.
    UnPaper,
}

impl Filter {
    pub const ALL: [Filter; 26] = [
        Filter::Curve,
        Filter::Sqr,
        Filter::RisUndefect,
        Filter::Deblur5,
        Filter::AutoLevel,
        Filter::Balance,
        Filter::OverBlur,
        Filter::Retinex,
        Filter::SubtractBg,
        Filter::Equalize,
        Filter::Wiener,
        Filter::Knn,
        Filter::Em,
        Filter::Despeckle,
        Filter::Sigma,
        Filter::Blur,
        Filter::Smooth,
        Filter::Screen,
        Filter::EdgeDiv,
        Filter::Robust,
        Filter::Grain,
        Filter::BgGauss,
        Filter::Comix,
        Filter::Engraving,
        Filter::Dots8,
        Filter::UnPaper,
    ];

    /// The name of the options (command line, project files, MCP server).
    pub fn name(self) -> &'static str {
        match self {
            Filter::Curve => "curve",
            Filter::Sqr => "sqr",
            Filter::RisUndefect => "ris",
            Filter::Deblur5 => "deblur5",
            Filter::AutoLevel => "autolevel",
            Filter::Balance => "balance",
            Filter::OverBlur => "overblur",
            Filter::Retinex => "retinex",
            Filter::SubtractBg => "subtractbg",
            Filter::Equalize => "equalize",
            Filter::Wiener => "wiener",
            Filter::Knn => "knn",
            Filter::Em => "em",
            Filter::Despeckle => "cdespeckle",
            Filter::Sigma => "sigma",
            Filter::Blur => "blur",
            Filter::Smooth => "smooth",
            Filter::Screen => "screen",
            Filter::EdgeDiv => "edgediv",
            Filter::Robust => "robust",
            Filter::Grain => "grain",
            Filter::BgGauss => "bggauss",
            Filter::Comix => "comix",
            Filter::Engraving => "engraving",
            Filter::Dots8 => "dots8",
            Filter::UnPaper => "unpaper",
        }
    }

    /// The name the fork's GUI shows.
    pub fn label(self) -> &'static str {
        match self {
            Filter::Curve => "Curve",
            Filter::Sqr => "Sqr",
            Filter::RisUndefect => "RIS undefect",
            Filter::Deblur5 => "deBlur5",
            Filter::AutoLevel => "Auto Level",
            Filter::Balance => "Balance",
            Filter::OverBlur => "OverBlur",
            Filter::Retinex => "Retinex",
            Filter::SubtractBg => "SubtractBG",
            Filter::Equalize => "Equalize",
            Filter::Wiener => "Wiener denoiser",
            Filter::Knn => "KNN denoiser",
            Filter::Em => "EM denoiser",
            Filter::Despeckle => "Despeckle",
            Filter::Sigma => "Sigma",
            Filter::Blur => "Blur/Sharpen",
            Filter::Smooth => "Smooth",
            Filter::Screen => "Screen",
            Filter::EdgeDiv => "EdgeDiv",
            Filter::Robust => "Robust",
            Filter::Grain => "Grain",
            Filter::BgGauss => "BGGauss",
            Filter::Comix => "Comix",
            Filter::Engraving => "Engraving",
            Filter::Dots8 => "Dots 8x8",
            Filter::UnPaper => "UnPaper",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.to_ascii_lowercase().replace(['-', '_', ' '], "");
        Self::ALL
            .into_iter()
            .find(|f| f.name() == s)
            .or(match s.as_str() {
                "risundefect" => Some(Filter::RisUndefect),
                "despeckle" | "graydespeckle" => Some(Filter::Despeckle),
                "sharpen" => Some(Filter::Blur),
                "gravure" => Some(Filter::Engraving),
                _ => None,
            })
    }

    /// Whether the filter has a size (Curve and Sqr have none).
    pub fn has_size(self) -> bool {
        !matches!(self, Filter::Curve | Filter::Sqr)
    }

    /// Whether the size is a distance in pixels, which an image at another resolution needs
    /// scaled: not the iterations of Despeckle and UnPaper, nor the factor of RIS undefect, nor
    /// the size of Smooth, whose window follows the size of the image.
    pub fn size_is_radius(self) -> bool {
        self.has_size()
            && !matches!(
                self,
                Filter::RisUndefect | Filter::Despeckle | Filter::Smooth | Filter::UnPaper
            )
    }

    /// The fork's default size.
    pub fn default_size(self) -> u32 {
        match self {
            Filter::Curve | Filter::Sqr => 0,
            Filter::RisUndefect => 2,
            Filter::Deblur5 => 3,
            Filter::AutoLevel => 10,
            Filter::Balance => 23,
            Filter::OverBlur => 49,
            Filter::Retinex => 31,
            Filter::SubtractBg => 45,
            Filter::Equalize => 6,
            Filter::Wiener => 3,
            Filter::Knn => 7,
            Filter::Em => 9,
            Filter::Despeckle => 2,
            Filter::Sigma => 29,
            Filter::Blur => 1,
            Filter::Smooth => 1,
            Filter::Screen => 5,
            Filter::EdgeDiv => 13,
            Filter::Robust => 10,
            Filter::Grain => 15,
            Filter::BgGauss => 5,
            Filter::Comix => 6,
            Filter::Engraving => 15,
            Filter::Dots8 => 17,
            Filter::UnPaper => 4,
        }
    }

    /// The range of the size in the fork's GUI.
    pub const SIZES: std::ops::RangeInclusive<u32> = 1..=99;
    /// The range of the coefficient in the fork's GUI.
    pub const COEFS: std::ops::RangeInclusive<f64> = -1.0..=1.0;
}

/// A filter with its size and coefficient. A coefficient of 0 turns it off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FilterSetting {
    pub filter: Filter,
    /// The size; `None` is the default size of the filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    pub coef: f64,
}

impl FilterSetting {
    pub fn new(filter: Filter, size: Option<u32>, coef: f64) -> Self {
        Self { filter, size, coef }
    }

    /// The size used: the one given or the default, within [`Filter::SIZES`] (0 without size).
    pub fn effective_size(&self) -> u32 {
        if !self.filter.has_size() {
            return 0;
        }
        self.size
            .unwrap_or(self.filter.default_size())
            .clamp(*Filter::SIZES.start(), *Filter::SIZES.end())
    }

    /// The coefficient used: within [`Filter::COEFS`], 0 when not a number.
    pub fn effective_coef(&self) -> f32 {
        if self.coef.is_nan() {
            return 0.0;
        }
        self.coef
            .clamp(*Filter::COEFS.start(), *Filter::COEFS.end()) as f32
    }

    pub fn is_on(&self) -> bool {
        self.effective_coef() != 0.0
    }

    /// The setting for an image `factor` times the resolution of the output (a preview): a
    /// radius scaled, at least 1 pixel.
    pub fn scaled(self, factor: f64) -> Self {
        if !self.filter.size_is_radius() || factor == 1.0 || !factor.is_finite() {
            return self;
        }
        let size = (self.effective_size() as f64 * factor).round().max(1.0) as u32;
        Self {
            size: Some(size),
            ..self
        }
    }
}

/// The settings of `filters` that are on, one per filter (the last one given), in the order of
/// the chain.
pub fn active(filters: &[FilterSetting]) -> Vec<FilterSetting> {
    Filter::ALL
        .into_iter()
        .filter_map(|f| filters.iter().rev().find(|s| s.filter == f).copied())
        .filter(FilterSetting::is_on)
        .collect()
}

/// Whether any filter of `filters` but UnPaper is on: whether [`apply_gray`] changes anything.
pub fn any_gray(filters: &[FilterSetting]) -> bool {
    active(filters).iter().any(|s| s.filter != Filter::UnPaper)
}

/// The filters of `filters` but UnPaper, in the order of the chain (`colored()`).
pub fn apply_gray(gray: &mut GrayImage, filters: &[FilterSetting]) {
    if gray.is_empty() {
        return;
    }
    for s in active(filters) {
        let (r, k) = (s.effective_size(), s.effective_coef());
        let out = match s.filter {
            Filter::Curve => Some(curve(gray, k)),
            Filter::Sqr => Some(sqr(gray, k)),
            Filter::RisUndefect => ris_undefect(gray, r as f32, k),
            Filter::Deblur5 => Some(deblur5(gray, r, k)),
            Filter::AutoLevel => Some(auto_level(gray, r, k)),
            Filter::Balance => Some(balance(gray, r, k)),
            Filter::OverBlur => Some(over_blur(gray, r, k)),
            Filter::Retinex => Some(retinex(gray, r, k)),
            Filter::SubtractBg => Some(subtract_bg(gray, r, k)),
            Filter::Equalize => equalize(gray, r, k, false),
            Filter::Wiener => (k * k > 0.0).then(|| wiener_filter(gray, r as usize, 255.0 * k * k)),
            Filter::Knn => (k > 0.0).then(|| knn_denoise(gray, r, k)),
            Filter::Em => Some(em_denoise(gray, r as usize, k)),
            Filter::Despeckle => Some(despeckle(gray, r, k)),
            Filter::Sigma => Some(sigma(gray, r, k)),
            Filter::Blur => Some(blur_mix(gray, r, k)),
            Filter::Smooth => smooth(gray, r).map(|s| mix_images(gray, &s, k)),
            Filter::Screen => screen(gray, r, k),
            Filter::EdgeDiv => Some(edge_div(gray, r, k as f64, k as f64)),
            Filter::Robust => Some(robust_filter(gray, r as usize, k)),
            Filter::Grain => Some(grain_filter(gray, r as usize, k)),
            Filter::BgGauss => Some(bg_gauss(gray, r, k)),
            Filter::Comix => Some(comix(gray, r, k)),
            Filter::Engraving => Some(engraving(gray, r, k)),
            Filter::Dots8 => Some(dots8(gray, r, k)),
            Filter::UnPaper => None,
        };
        if let Some(out) = out {
            *gray = out;
        }
    }
}

/// UnPaper of `filters`, if on: its iterations and coefficient.
pub fn unpaper_of(filters: &[FilterSetting]) -> Option<(u32, f32)> {
    active(filters)
        .into_iter()
        .find(|s| s.filter == Filter::UnPaper && s.effective_coef() > 0.0)
        .map(|s| (s.effective_size(), s.effective_coef()))
}

/// `adjustBrightnessGrayscale()`: each pixel of `rgb` takes the brightness of `brightness`,
/// keeping its color difference, with the weights of the gray of [`qgray`].
pub fn transfer_brightness(rgb: &mut RgbImage, brightness: &GrayImage) {
    if rgb.size() != brightness.size() {
        return;
    }
    let (wr, wb) = (11.0f32 / 32.0, 5.0f32 / 32.0);
    let wg = 1.0 - wr - wb;
    let (wu, wv) = (1.0 - wb, 1.0 - wr);
    rgb.data_mut()
        .par_chunks_mut(3)
        .zip(brightness.data().par_iter())
        .for_each(|(px, &br)| {
            let (r, g, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
            let y = wr * r + wg * g + wb * b;
            let u = (b - y) / wu;
            let v = (r - y) / wv;
            let ny = br as f32;
            let nr = ny + v * wv;
            let nb = ny + u * wu;
            let ng = (ny - nr * wr - nb * wb) / wg;
            px[0] = ((nr + 0.5) as i32).clamp(0, 255) as u8;
            px[1] = ((ng + 0.5) as i32).clamp(0, 255) as u8;
            px[2] = ((nb + 0.5) as i32).clamp(0, 255) as u8;
        });
}

/// UnPaper on a gray image.
pub fn unpaper_gray(gray: &mut GrayImage, iters: u32, coef: f32) {
    let hist = histogram64(gray);
    unpaper(gray.data_mut(), 1, &hist, iters, coef);
}

/// UnPaper on a color image; the background levels are those of the gray ([`qgray`]).
pub fn unpaper_rgb(rgb: &mut RgbImage, iters: u32, coef: f32) {
    let mut hist = [0u64; 256];
    for px in rgb.data().as_chunks::<3>().0 {
        hist[qgray(px[0], px[1], px[2]) as usize] += 1;
    }
    unpaper(rgb.data_mut(), 3, &hist, iters, coef);
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

/// The fork's `(v < 0) ? 0 : ((v < 255) ? v : 255)` followed by a cast to a gray level.
#[inline]
fn clip(v: f32) -> u8 {
    clip255(v as f64)
}

/// `coef * target + (1 - coef) * origin`, rounded and clamped: the last step of most filters.
#[inline]
fn mix(coef: f32, target: f32, origin: f32) -> u8 {
    clip(coef * target + (1.0 - coef) * origin + 0.5)
}

/// The Gaussian blur of the fork's filters: standard deviation `r` both ways.
fn blur(gray: &GrayImage, r: u32) -> GrayImage {
    gauss_blur(gray, r as f32, r as f32)
}

/// A new image of the size of `a`, each pixel `f(a, b)` of the pixels of `a` and `b`.
fn map2(a: &GrayImage, b: &GrayImage, f: impl Fn(u8, u8) -> u8 + Sync) -> GrayImage {
    let data = a
        .data()
        .par_iter()
        .zip(b.data().par_iter())
        .map(|(&x, &y)| f(x, y))
        .collect();
    GrayImage::from_raw(a.width(), a.height(), data)
}

/// A new image of the size of `a`, each pixel `f(a, b, c)`.
fn map3(
    a: &GrayImage,
    b: &GrayImage,
    c: &GrayImage,
    f: impl Fn(u8, u8, u8) -> u8 + Sync,
) -> GrayImage {
    let data = a
        .data()
        .par_iter()
        .zip(b.data().par_iter())
        .zip(c.data().par_iter())
        .map(|((&x, &y), &z)| f(x, y, z))
        .collect();
    GrayImage::from_raw(a.width(), a.height(), data)
}

/// A new image, each pixel `lut` of the one of `gray`.
fn map_lut(gray: &GrayImage, lut: &[u8; 256]) -> GrayImage {
    let data = gray.data().par_iter().map(|&v| lut[v as usize]).collect();
    GrayImage::from_raw(gray.width(), gray.height(), data)
}

/// The fork's "overlay" blend of `overlay` on `base` (as written in its filters).
#[inline]
fn overlay(base: f32, overlay: f32) -> f32 {
    let flip = base > 127.5;
    let (mut r, o) = if flip {
        (255.0 - base, 255.0 - overlay)
    } else {
        (base, overlay)
    };
    r *= o;
    r += r;
    r /= 255.0;
    if flip { 255.0 - r } else { r }
}

/// `grayMix()`: `(1 - coef) * src + coef * over`, rounded and clamped.
fn mix_images(src: &GrayImage, over: &GrayImage, coef: f32) -> GrayImage {
    map2(src, over, |o, v| {
        clip(0.5 + (1.0 - coef) * o as f32 + coef * v as f32)
    })
}

/// `grayGrainExtract()`: the mix of the image with `image - over + 128`.
fn grain_extract(src: &GrayImage, over: &GrayImage, coef: f32) -> GrayImage {
    map2(src, over, |o, v| {
        let grain = o as i32 - v as i32 + 128;
        clip(0.5 + (1.0 - coef) * o as f32 + coef * grain as f32)
    })
}

// ---------------------------------------------------------------------------------------------
// The filters
// ---------------------------------------------------------------------------------------------

/// `grayCurveFilterInPlace()`: with `t` the mean level (times 256), each level `v` moves by
/// `coef` times `(v - t) - (v - t)^2 / (v < t ? -t : 65280 - t)`, which is 0 at black, at `t`
/// and at white: a contrast S-curve (positive) or its inverse (negative) around the mean.
fn curve(gray: &GrayImage, coef: f32) -> GrayImage {
    let icoef = (coef * 256.0 + 0.5) as i64;
    let (w, h) = (gray.width() as u64, gray.height() as u64);
    let sum: u64 = gray.data().par_iter().map(|&v| v as u64).sum();
    let thres = ((sum << 8) / h / w) as i64;
    let mut lut = [0u8; 256];
    for (j, out) in lut.iter_mut().enumerate() {
        let mut val = (j as i64) << 8;
        let mut delta = val - thres;
        let ddiv = if delta < 0 { -thres } else { 65280 - thres };
        let dsqr = if ddiv == 0 { 0 } else { delta * delta / ddiv };
        delta -= dsqr;
        delta *= icoef;
        delta += 128;
        delta >>= 8;
        val += delta;
        val += 128;
        val >>= 8;
        *out = val.clamp(0, 255) as u8;
    }
    map_lut(gray, &lut)
}

/// `graySqrFilterInPlace()`: the mix of each level with its square (`v^2 / 255`).
fn sqr(gray: &GrayImage, coef: f32) -> GrayImage {
    let icoef = (coef * 256.0 + 0.5) as i64;
    let mut lut = [0u8; 256];
    for (j, out) in lut.iter_mut().enumerate() {
        let j = j as i64;
        let mut val = j + 1;
        val *= val;
        val += 255;
        val >>= 8;
        val -= 1;
        val = icoef * val + (256 - icoef) * j;
        val += 128;
        val >>= 8;
        *out = val.clamp(0, 255) as u8;
    }
    map_lut(gray, &lut)
}

/// `grayRISundefectInPlace()`: the image is scaled down by `radius` and back up; each pixel
/// moves away from that by its difference (`target = 2v - ref`).
fn ris_undefect(gray: &GrayImage, radius: f32, coef: f32) -> Option<GrayImage> {
    if radius == 1.0 || radius <= 0.0 {
        return None;
    }
    let (w, h) = gray.size();
    let radius_inv = 1.0 / radius;
    let wr = (1.0 + radius_inv * (w - 1) as f32) as u32;
    let hr = (1.0 + radius_inv * (h - 1) as f32) as u32;
    if (wr == w && hr == h) || wr == 0 || hr == 0 {
        return None;
    }
    let reference = scale_to_gray(&scale_to_gray(gray, wr, hr), w, h);
    Some(map2(gray, &reference, |o, r| {
        let o = o as f32;
        let target = o + (o - r as f32);
        mix(coef, target, o)
    }))
}

/// `grayDeBlur5InPlace()`: five iterations of `iter -= blur(iter) - v - (blur(v) -
/// blur(blur(v)))`, a deconvolution of the Gaussian blur that leaves out what the blur alone
/// would add.
fn deblur5(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let adapt = blur(gray, r);
    let adapt2 = blur(&adapt, r);
    let adapt = map2(&adapt, &adapt2, |a, a2| {
        (a as i32 - a2 as i32 + 128).clamp(0, 255) as u8
    });
    drop(adapt2);
    let mut iter = gray.clone();
    for _ in 0..5 {
        let mean = blur(&iter, r);
        let data = iter
            .data()
            .par_iter()
            .zip(gray.data().par_iter())
            .zip(adapt.data().par_iter())
            .zip(mean.data().par_iter())
            .map(|(((&it, &o), &a), &m)| {
                let delta = (m as i32 - o as i32 - a as i32) + 256 - 128;
                (it as i32 - delta).clamp(0, 255) as u8
            })
            .collect();
        iter = GrayImage::from_raw(gray.width(), gray.height(), data);
    }
    map2(gray, &iter, |o, it| mix(coef, it as f32, o as f32))
}

/// `grayAutoLevelInPlace()`: the levels are stretched so that the darkest and the lightest
/// level of the blurred image (radius 0: of the image) become 0 and 255.
fn auto_level(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = if r > 0 { blur(gray, r) } else { gray.clone() };
    let (gmin, gmax) = mean
        .data()
        .par_iter()
        .fold(
            || (256i32, 0i32),
            |(lo, hi), &v| (lo.min(v as i32), hi.max(v as i32)),
        )
        .reduce(|| (256, 0), |a, b| (a.0.min(b.0), a.1.max(b.1)));
    let a1 = 256.0f32 / (gmax - gmin + 1) as f32;
    let a0 = -a1 * gmin as f32;
    let data = gray
        .data()
        .par_iter()
        .map(|&o| {
            let o = o as f32;
            mix(coef, o * a1 + a0, o)
        })
        .collect();
    GrayImage::from_raw(gray.width(), gray.height(), data)
}

/// `grayBalanceInPlace()`: overlays of the image with blurs of radius `r` and `2r`.
fn balance(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    let mean2 = blur(gray, 2 * r);
    map3(gray, &mean, &mean2, |o, m, m2| {
        let (o, m, m2) = (o as f32, m as f32, m2 as f32);
        let r1 = overlay(255.0 - m, m2);
        let r2 = overlay(255.0 - m2, m);
        let r3 = overlay(o, r1);
        let balanced = clip(overlay(r3, r2) + 0.5);
        mix(coef, balanced as f32, o)
    })
}

/// `grayOverBlurInPlace()`: the overlay of the inverted blur on the image.
fn over_blur(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    map2(gray, &mean, |o, m| {
        let o = o as f32;
        let over = clip(overlay(o, 255.0 - m as f32) + 0.5);
        mix(coef, over as f32, o)
    })
}

/// `grayRetinexInPlace()`: `127.5 * (1 + v) / (1 + blur)`, clamped to 255 (see the module).
fn retinex(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    map2(gray, &mean, |o, m| {
        let frac = (1.0 + o as f32) / (1.0 + m as f32);
        let ret = clip(127.5 * frac + 0.5);
        mix(coef, ret as f32, o as f32)
    })
}

/// `grayMedianInPlace()` with the coefficient 1: the median of the `2r + 1` square window, the
/// image extended by its edge pixels.
fn median(gray: &GrayImage, r: u32) -> GrayImage {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let r = r as i64;
    let size = (2 * r + 1) as u64;
    let half = (size * size).div_ceil(2);
    let clampx = |x: i64| x.clamp(0, w as i64 - 1) as usize;
    let clampy = |y: i64| y.clamp(0, h as i64 - 1) as usize;
    let mut out = vec![0u8; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let rows: Vec<&[u8]> = (y as i64 - r..=y as i64 + r)
            .map(|yy| gray.row(clampy(yy) as u32))
            .collect();
        let mut hist = [0u64; 256];
        for line in &rows {
            for xx in -r..=r {
                hist[line[clampx(xx)] as usize] += 1;
            }
        }
        // Huang's running median: `below` counts the window's values below `med`.
        let (mut med, mut below) = (0usize, 0u64);
        for (x, out) in row.iter_mut().enumerate() {
            if x > 0 {
                let (xl, xr) = (clampx(x as i64 - r - 1), clampx(x as i64 + r));
                for line in &rows {
                    let (vl, vr) = (line[xl] as usize, line[xr] as usize);
                    hist[vl] -= 1;
                    hist[vr] += 1;
                    below = below + (vr < med) as u64 - (vl < med) as u64;
                }
            }
            while below >= half {
                med -= 1;
                below -= hist[med];
            }
            while below + hist[med] < half {
                below += hist[med];
                med += 1;
            }
            *out = med as u8;
        }
    });
    GrayImage::from_raw(w as u32, h as u32, out)
}

/// `graySubtractBGInPlace()`: the median of the window is the background; it is replaced by
/// the middle of its range (`v - median + (min + max) / 2`).
fn subtract_bg(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = median(gray, r);
    let (gmin, gmax) = mean
        .data()
        .par_iter()
        .fold(|| (255u8, 0u8), |(lo, hi), &v| (lo.min(v), hi.max(v)))
        .reduce(|| (255, 0), |a, b| (a.0.min(b.0), a.1.max(b.1)));
    let gm = (gmin as i32 + gmax as i32) >> 1;
    let coef512 = (coef * 512.0 + 0.5) as i32;
    map2(gray, &mean, |o, m| {
        let (o, m) = (o as i32, m as i32);
        let diff = gm + o - m;
        ((coef512 * diff + (512 - coef512) * o + 256) >> 9).clamp(0, 255) as u8
    })
}

/// `grayEqualizeInPlace()`: histogram equalization by the histogram of the blurred image
/// (radius 0: of the image), applied to the image or, with `of_blur`, to the blurred image.
fn equalize(gray: &GrayImage, r: u32, coef: f32, of_blur: bool) -> Option<GrayImage> {
    let mean = if r > 0 { blur(gray, r) } else { gray.clone() };
    let (w, h) = gray.size();
    let szi = (w as u64 * h as u64) >> 8;
    if szi == 0 {
        return None;
    }
    let mut hist = histogram64(&mean);
    for i in 1..256 {
        hist[i] += hist[i - 1];
    }
    let mut lut = [0u8; 256];
    for (l, &c) in lut.iter_mut().zip(&hist) {
        *l = ((c + (szi >> 1)) / szi).min(255) as u8;
    }
    let source = if of_blur { &mean } else { gray };
    Some(map2(gray, source, |o, v| {
        mix(coef, lut[v as usize] as f32, o as f32)
    }))
}

/// `grayKnnDenoiserInPlace()`: each pixel moves toward the means of the windows of radius 1 to
/// `r` around it, weighted by how close they are in distance and in level; the result moves
/// back toward the pixel where few windows are close in level (an edge).
fn knn_denoise(gray: &GrayImage, radius: u32, coef: f32) -> GrayImage {
    const THRESHOLD_WEIGHT: f32 = 0.02;
    const THRESHOLD_LERP: f32 = 0.66;
    const NOISE_LERPC: f32 = 0.16;
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    // Integral image with a leading row and column of zeros.
    let stride = w + 1;
    let mut integral = vec![0u64; stride * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0u64;
        for x in 0..w {
            row_sum += gray.data()[y * w + x] as u64;
            integral[(y + 1) * stride + x + 1] = integral[y * stride + x + 1] + row_sum;
        }
    }
    let radius = radius as i64;
    let noise_area_inv = 1.0 / ((2 * radius + 1) * (2 * radius + 1)) as f32;
    let noise_weight = 1.0 / (coef * coef);
    let pixel_weight = 1.0f32 / 255.0;
    let mut out = vec![0u8; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let y = y as i64;
        for (x, out) in row.iter_mut().enumerate() {
            let x = x as i64;
            let origin = gray.data()[y as usize * w + x as usize] as f32;
            let mut f_count = noise_area_inv;
            let mut sum_weights = 1.0f32;
            let mut color = origin;
            for r in 1..=radius {
                // The fork's window: [y - r, y + r) by [x - r, x + r), within the image.
                let top = (y - r).max(0) as usize;
                let bottom = (y + r).min(h as i64) as usize;
                let left = (x - r).max(0) as usize;
                let right = (x + r).min(w as i64) as usize;
                let area = ((bottom - top) * (right - left)) as f32;
                let sum = integral[bottom * stride + right] + integral[top * stride + left]
                    - integral[top * stride + right]
                    - integral[bottom * stride + left];
                let mean = sum as f32 / area;
                let delta = (origin - mean) * pixel_weight * r as f32;
                let deltasq = delta * delta;
                let r2 = (r * r) as f32;
                let weight_f = (-(r2 * noise_area_inv + deltasq * noise_weight)).exp();
                let weight_r = (r << 3) as f32;
                let weight_fr = weight_f * weight_r;
                color += mean * weight_fr;
                sum_weights += weight_fr;
                if weight_f > THRESHOLD_WEIGHT {
                    f_count += noise_area_inv * weight_r;
                }
            }
            let sum_weights = if sum_weights > 0.0 {
                1.0 / sum_weights
            } else {
                1.0
            };
            color *= sum_weights;
            let lerp_q = if f_count > THRESHOLD_LERP {
                NOISE_LERPC
            } else {
                1.0 - NOISE_LERPC
            };
            color += (origin - color) * lerp_q;
            *out = clip(color + 0.5);
        }
    });
    GrayImage::from_raw(w as u32, h as u32, out)
}

/// `grayDespeckleInPlace()`: `iters` passes that move each pixel along the second derivative
/// across the gradient (toward the paper or the ink it is closer to), by `coef`; a pixel of a
/// flat 3x3 neighborhood takes its mean.
fn despeckle(gray: &GrayImage, iters: u32, coef: f32) -> GrayImage {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    let mut src = gray.clone();
    for _ in 0..iters {
        let s = src.data();
        let mut out = vec![0u8; w * h];
        out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            let y1 = if y > 0 { y - 1 } else { y };
            let y2 = if y + 1 < h { y + 1 } else { y };
            let (l0, l1, l2) = (&s[y1 * w..][..w], &s[y * w..][..w], &s[y2 * w..][..w]);
            for (x, out) in row.iter_mut().enumerate() {
                let x1 = if x > 0 { x - 1 } else { x };
                let x2 = if x + 1 < w { x + 1 } else { x };
                let (pa, pb, pc) = (l0[x1] as i32, l0[x] as i32, l0[x2] as i32);
                let (pd, pe, pf) = (l1[x1] as i32, l1[x] as i32, l1[x2] as i32);
                // The fork's names: H is below on the left, G below, I below on the right.
                let (ph, pg, pi) = (l2[x1] as i32, l2[x] as i32, l2[x2] as i32);
                let d_iy = (ph - pb) * (ph - pb);
                let d_ix = (pf - pd) * (pf - pd);
                let d_ixy = (ph - pb) * (pf - pd);
                let d_i = d_iy + d_ix;
                let pm = (pa + pb + pc + pd + pe + pf + pg + ph + pi + 4) / 9;
                let mut pr = pe;
                if d_i > 0 {
                    let gy = (ph + pb - pe - pe) as f32;
                    let gx = (pf + pd - pe - pe) as f32;
                    let gxy = (pg + pc - pi - pa) as f32;
                    let gd2 = gy * d_ix as f32 + gx * d_iy as f32 - 0.5 * gxy * d_ixy as f32;
                    if (pm > 128 && gd2 > 0.0) || (pm <= 128 && gd2 < 0.0) {
                        pr += (coef * gd2 / d_i as f32 + 0.5) as i32;
                        pr = pr.clamp(0, 255);
                    }
                } else {
                    pr = pm;
                }
                *out = pr as u8;
            }
        });
        src = GrayImage::from_raw(w as u32, h as u32, out);
    }
    src
}

/// `graySigmaInPlace()`: `blur - d * (255 - |d|) / 127.5` with `d = blur - v`.
fn sigma(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    map2(gray, &mean, |o, m| {
        let (o, m) = (o as f32, m as f32);
        let delta = m - o;
        let deltainv = if delta < 0.0 {
            255.0 + delta
        } else {
            255.0 - delta
        };
        let s = delta * deltainv / 127.5;
        mix(coef, m - s, o)
    })
}

/// `grayBlurInPlace()`: the mix with the Gaussian blur; a negative coefficient is an unsharp
/// mask.
fn blur_mix(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    map2(gray, &mean, |o, m| mix(coef, m as f32, o as f32))
}

/// `smoothSavGol()` with the coefficient 1: a Savitzky-Golay filter whose window and degree grow
/// with the size and with the resolution the image would have as a book page 5.41 inches wide
/// (the fork's estimate).
fn smooth(gray: &GrayImage, r: u32) -> Option<GrayImage> {
    let (w, h) = gray.size();
    let min_dim = w.min(h) as f32;
    let dpi = min_dim / 5.41;
    let dpi_kr = dpi / 300.0 * r as f32;
    let window = (2.0 + (1.85 + 3.6 * dpi_kr)) as usize;
    let degree = (1.0 + (2.25 + 0.55 * dpi_kr)) as usize;
    sav_gol(gray, window, degree)
}

/// `savGolFilter()` with the same window and degree both ways: the image is convolved with the
/// one-dimensional kernels of the least-squares fit of a polynomial of `degree` to `window`
/// pixels, first along the rows, then along the columns, the image mirrored at its edges.
pub(crate) fn sav_gol(gray: &GrayImage, window: usize, degree: usize) -> Option<GrayImage> {
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    if window == 0 || degree + 1 > window || window > w || window > h {
        return None;
    }
    let center = window / 2;
    let kernel = sav_gol_kernel(window, center, degree)?;
    let (k_before, k_after) = (center, window - center - 1);
    // Mirrors `line` (without its edge pixels) into `buf`, `before` and `after` wide.
    fn mirrored(line: &[f32], before: usize, after: usize, buf: &mut Vec<f32>) {
        let n = line.len();
        buf.clear();
        buf.extend((1..=before).rev().map(|i| line[i.min(n - 1)]));
        buf.extend_from_slice(line);
        buf.extend((0..after).map(|i| line[n.saturating_sub(2 + i)]));
    }
    // Along the rows.
    let mut temp = vec![0f32; w * h];
    temp.par_chunks_mut(w).enumerate().for_each(|(y, out)| {
        let line: Vec<f32> = gray.row(y as u32).iter().map(|&v| v as f32).collect();
        let mut buf = Vec::with_capacity(w + window);
        mirrored(&line, k_before, k_after, &mut buf);
        for (x, o) in out.iter_mut().enumerate() {
            *o = buf[x..x + window]
                .iter()
                .zip(&kernel)
                .map(|(v, k)| v * k)
                .sum();
        }
    });
    // Along the columns.
    let mut out = vec![0u8; w * h];
    let columns: Vec<Vec<u8>> = (0..w)
        .into_par_iter()
        .map(|x| {
            let line: Vec<f32> = (0..h).map(|y| temp[y * w + x]).collect();
            let mut buf = Vec::with_capacity(h + window);
            mirrored(&line, k_before, k_after, &mut buf);
            (0..h)
                .map(|y| {
                    let sum: f32 = buf[y..y + window]
                        .iter()
                        .zip(&kernel)
                        .map(|(v, k)| v * k)
                        .sum::<f32>()
                        + 0.5;
                    (sum as i32).clamp(0, 255) as u8
                })
                .collect()
        })
        .collect();
    for (x, col) in columns.into_iter().enumerate() {
        for (y, v) in col.into_iter().enumerate() {
            out[y * w + x] = v;
        }
    }
    Some(GrayImage::from_raw(w as u32, h as u32, out))
}

/// `SavGolKernel` in one dimension: the weights that give, from `window` samples, the value at
/// `origin` of the least-squares polynomial of `degree` through them. Positions are centered and
/// scaled for a well-conditioned system; `None` if it cannot be solved.
fn sav_gol_kernel(window: usize, origin: usize, degree: usize) -> Option<Vec<f32>> {
    let n = degree + 1;
    let half = ((window - 1) as f64 / 2.0).max(1.0);
    let pos = |i: usize| (i as f64 - (window - 1) as f64 / 2.0) / half;
    let powers = |t: f64| -> Vec<f64> {
        let mut p = Vec::with_capacity(n);
        let mut v = 1.0;
        for _ in 0..n {
            p.push(v);
            v *= t;
        }
        p
    };
    // Normal equations A^T A c = a0, solved by Gaussian elimination with partial pivoting.
    let mut m = vec![vec![0f64; n + 1]; n];
    for i in 0..window {
        let p = powers(pos(i));
        for (r, row) in m.iter_mut().enumerate() {
            for c in 0..n {
                row[c] += p[r] * p[c];
            }
        }
    }
    let a0 = powers(pos(origin));
    for (row, &b) in m.iter_mut().zip(&a0) {
        row[n] = b;
    }
    for col in 0..n {
        let pivot = (col..n).max_by(|&a, &b| m[a][col].abs().total_cmp(&m[b][col].abs()))?;
        m.swap(col, pivot);
        let p = m[col][col];
        if p.abs() < 1e-12 {
            return None;
        }
        for r in 0..n {
            if r != col {
                let f = m[r][col] / p;
                if f != 0.0 {
                    for c in col..=n {
                        m[r][c] -= f * m[col][c];
                    }
                }
            }
        }
    }
    let coeffs: Vec<f64> = (0..n).map(|r| m[r][n] / m[r][r]).collect();
    let kernel: Vec<f32> = (0..window)
        .map(|i| {
            powers(pos(i))
                .iter()
                .zip(&coeffs)
                .map(|(a, b)| a * b)
                .sum::<f64>() as f32
        })
        .collect();
    kernel.iter().all(|k| k.is_finite()).then_some(kernel)
}

/// `grayScreenInPlace()`: the overlay on the image of the inverse of its equalized blur, which
/// evens out the dots of a halftone screen.
fn screen(gray: &GrayImage, r: u32, coef: f32) -> Option<GrayImage> {
    let eq = equalize(gray, r, 1.0, true)?;
    Some(map2(gray, &eq, |o, e| {
        let o = o as f32;
        mix(coef, overlay(o, 255.0 - e as f32), o)
    }))
}

/// `grayEdgeDivInPlace()`: EdgePlus (`v * (v / blur - 0.5)`, by `kep`), then BlurDiv
/// (`v / (kbd * (blur / v - 0.5) + 1 - kbd)`). A negative `kep` is computed from the image: 1
/// minus the mean squared deviation from the blur over its mean deviation, divided by 64, times
/// `kbd`. The result is truncated, as in the fork.
fn edge_div(gray: &GrayImage, r: u32, kep: f64, kbd: f64) -> GrayImage {
    let mean = blur(gray, r);
    let mut kepw = kep;
    if kep < 0.0 {
        let (kd, kepl) = gray
            .data()
            .par_iter()
            .zip(mean.data().par_iter())
            .map(|(&o, &m)| {
                let d = (o as f64 - m as f64).abs();
                (d, d * d)
            })
            .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
        kepw = if kd > 0.0 { kepl / kd } else { 0.0 };
        kepw /= 64.0;
        kepw = (1.0 - kepw).max(0.0);
        kepw *= kbd;
    }
    map2(gray, &mean, |o, m| {
        let (o, m) = (o as f32, m as f32);
        let mut retval = o;
        if kepw as f32 != 0.0 {
            let edge = ((retval + 1.0) / (m + 1.0)) as f64 - 0.5;
            let edgeplus = (o as f64 * edge) as f32;
            retval = (kepw * edgeplus as f64 + (1.0 - kepw) * o as f64) as f32;
        }
        if kbd as f32 != 0.0 {
            let edgeinv = ((m + 1.0) / (retval + 1.0)) as f64 - 0.5;
            let edgenorm = (kbd * edgeinv + (1.0 - kbd)) as f32;
            retval = if edgenorm as f64 > 0.0 {
                o / edgenorm
            } else {
                o
            };
        }
        clip(retval)
    })
}

/// `grayBGGaussInPlace()`: the background is the blur of the lighter of the image and its blur;
/// the result is `v - background + 127.5`.
fn bg_gauss(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    let lighter = map2(gray, &mean, |o, m| o.max(m));
    let bg = blur(&lighter, r);
    map2(gray, &bg, |o, b| {
        let o = o as f32;
        mix(coef, o - b as f32 + 127.5, o)
    })
}

/// `grayComixInPlace()`: each pixel moves toward the blur, less the blurred absolute deviation
/// from it.
fn comix(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    let mean = blur(gray, r);
    let deviation = map2(gray, &mean, |o, m| o.abs_diff(m));
    let rebound = blur(&deviation, r);
    map3(gray, &mean, &rebound, |o, m, rb| {
        let (o, m, rb) = (o as f32, m as f32, rb as f32);
        let delta = m - o;
        let cre = if delta < 0.0 { delta + rb } else { delta - rb };
        mix(coef, o + cre, o)
    })
}

/// `grayEngravingMap()` with the coefficient 1: lines of the blurred image at every multiple of
/// its mean absolute deviation, as an overlay.
fn engraving_map(gray: &GrayImage, r: u32) -> GrayImage {
    let mean = blur(gray, r);
    if r == 0 {
        return mean;
    }
    let (w, h) = gray.size();
    let total: f64 = gray
        .data()
        .par_iter()
        .zip(mean.data().par_iter())
        .map(|(&o, &m)| (o as f32 - m as f32).abs() as f64)
        .sum();
    let mean_delta = total / w as f64 / h as f64;
    if mean_delta <= 0.0 {
        return mean;
    }
    let data = mean
        .data()
        .par_iter()
        .map(|&m| {
            let m = m as f32;
            let tline = m / mean_delta as f32;
            let mut delta = tline - (tline as i32) as f32;
            delta = if delta < 0.5 {
                0.5 - delta
            } else {
                delta - 0.5
            };
            delta *= delta;
            delta += delta;
            delta += delta;
            let flip = m > 127.5;
            let mut retval = m;
            if flip {
                retval = 255.0 - retval;
                delta = 1.0 - delta;
            }
            retval *= delta;
            retval += retval;
            if flip {
                retval = 255.0 - retval;
            }
            mix(1.0, retval, m)
        })
        .collect();
    GrayImage::from_raw(w, h, data)
}

/// `grayGravureInPlace()`: the grain extract of the engraving map.
fn engraving(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    grain_extract(gray, &engraving_map(gray, r), coef)
}

/// `grayDotsMap()` with the adjustment 0: an 8x8 dither matrix of the bimodal thresholds of the
/// image with 32 adjustments.
fn dots_map(gray: &GrayImage) -> GrayImage {
    const DITHER: [usize; 64] = [
        13, 9, 5, 12, 18, 22, 26, 19, 6, 1, 0, 8, 25, 30, 31, 23, 10, 2, 3, 4, 21, 29, 28, 27, 14,
        7, 11, 15, 17, 24, 20, 16, 18, 22, 26, 19, 13, 9, 5, 12, 25, 30, 31, 23, 6, 1, 0, 8, 21,
        29, 28, 27, 10, 2, 3, 4, 17, 24, 20, 16, 14, 7, 11, 15,
    ];
    let hist = histogram64(gray);
    let thres: Vec<u8> = (0..32)
        .map(|k| {
            let part = (k * 8 - 128).clamp(-128, 128);
            bimodal_threshold(&hist, part).clamp(1, 255) as u8
        })
        .collect();
    let (w, h) = gray.size();
    let mut data = vec![0u8; w as usize * h as usize];
    data.par_chunks_mut(w as usize)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, v) in row.iter_mut().enumerate() {
                *v = thres[DITHER[(y % 8) * 8 + x % 8]];
            }
        });
    GrayImage::from_raw(w, h, data)
}

/// `grayDots8InPlace()`: the grain extract of the dots map of the blurred image.
fn dots8(gray: &GrayImage, r: u32, coef: f32) -> GrayImage {
    grain_extract(gray, &dots_map(&blur(gray, r)), coef)
}

/// `unPaperFilterInPlace()` on pixels of `channels` bytes whose gray levels have the histogram
/// `hist`: the background color starts as the mean of the pixels of the most frequent levels
/// (those more frequent than `1 - coef` times the most frequent one); then, `iters` times, the
/// pixels nearer to it than `coef` times the farthest pixel give a new background color, and
/// are set to it.
fn unpaper(data: &mut [u8], channels: usize, hist: &[u64; 256], iters: u32, coef: f32) {
    if iters == 0 || coef <= 0.0 || data.is_empty() {
        return;
    }
    let coef = coef as f64;
    let hmax = *hist.iter().max().unwrap_or(&0);
    let bgthres = (1.0 - coef) * hmax as f64;
    let gray_of = |px: &[u8]| {
        if channels == 3 {
            qgray(px[0], px[1], px[2])
        } else {
            px[0]
        }
    };
    let mut bg = [0f64; 3];
    let mut count = 0u64;
    let mut sums = [0f64; 3];
    for px in data.chunks_exact(channels) {
        if hist[gray_of(px) as usize] as f64 > bgthres {
            for c in 0..channels {
                sums[c] += px[c] as f64;
            }
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    for c in 0..channels {
        bg[c] = sums[c] / count as f64;
    }
    let dist = |px: &[u8], bg: &[f64; 3]| -> f64 {
        (0..channels)
            .map(|c| {
                let d = px[c] as f64 - bg[c];
                d * d
            })
            .sum()
    };
    for _ in 0..iters {
        let distmax = data
            .par_chunks_exact(channels)
            .map(|px| dist(px, &bg))
            .reduce(|| 0.0, f64::max);
        let distthres = distmax * coef * coef;
        let (sums, count) = data
            .par_chunks_exact(channels)
            .filter(|px| dist(px, &bg) < distthres)
            .map(|px| {
                let mut s = [0f64; 3];
                for c in 0..channels {
                    s[c] = px[c] as f64;
                }
                (s, 1u64)
            })
            .reduce(
                || ([0.0; 3], 0),
                |a, b| {
                    (
                        [a.0[0] + b.0[0], a.0[1] + b.0[1], a.0[2] + b.0[2]],
                        a.1 + b.1,
                    )
                },
            );
        if count == 0 {
            continue;
        }
        for c in 0..channels {
            bg[c] = sums[c] / count as f64;
        }
        let fill: Vec<u8> = (0..channels).map(|c| (bg[c] + 0.5) as u8).collect();
        data.par_chunks_exact_mut(channels).for_each(|px| {
            if dist(px, &bg) < distthres {
                px.copy_from_slice(&fill);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test page: a gradient background with dark strokes and some noise.
    fn page(w: u32, h: u32) -> GrayImage {
        let mut state = 12345u32;
        let mut data = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((state >> 24) % 21) as i32 - 10;
                let bg = 200 + (x * 40 / w) as i32;
                let ink = (x % 17 < 3 && y % 23 > 4) as i32 * 150;
                data.push((bg - ink + noise).clamp(0, 255) as u8);
            }
        }
        GrayImage::from_raw(w, h, data)
    }

    fn setting(filter: Filter, coef: f64) -> FilterSetting {
        FilterSetting::new(filter, None, coef)
    }

    #[test]
    fn a_coefficient_of_zero_changes_nothing() {
        let original = page(64, 48);
        for f in Filter::ALL {
            let mut g = original.clone();
            apply_gray(&mut g, &[setting(f, 0.0)]);
            assert_eq!(g, original, "{}", f.name());
        }
    }

    #[test]
    fn every_filter_runs_on_a_page_and_on_tiny_images() {
        for (w, h) in [(64, 48), (1, 1), (3, 2), (16, 1)] {
            let original = page(w, h);
            for f in Filter::ALL {
                for coef in [-1.0, 0.5, 1.0] {
                    let mut g = original.clone();
                    apply_gray(&mut g, &[setting(f, coef)]);
                    assert_eq!(g.size(), original.size(), "{}", f.name());
                }
            }
        }
    }

    #[test]
    fn filters_change_the_page() {
        let original = page(64, 48);
        for f in Filter::ALL {
            if f == Filter::UnPaper {
                continue;
            }
            // Smooth's window grows with the size of the page: a small one needs a large size.
            let size = (f == Filter::Smooth).then_some(50);
            let mut g = original.clone();
            apply_gray(&mut g, &[FilterSetting::new(f, size, 1.0)]);
            assert_ne!(g, original, "{}", f.name());
        }
    }

    #[test]
    fn the_order_is_the_chain_whatever_the_list() {
        let original = page(64, 48);
        let (a, b) = (setting(Filter::Blur, -0.5), setting(Filter::Sqr, 0.7));
        let mut g1 = original.clone();
        apply_gray(&mut g1, &[a, b]);
        let mut g2 = original.clone();
        apply_gray(&mut g2, &[b, a]);
        assert_eq!(g1, g2);
        // The last setting of a filter wins.
        let mut g3 = original.clone();
        apply_gray(&mut g3, &[setting(Filter::Sqr, 0.2), b, a]);
        assert_eq!(g1, g3);
    }

    #[test]
    fn blur_and_sharpen() {
        let mut g = GrayImage::filled(40, 20, 255);
        for y in 0..20 {
            for x in 20..40 {
                g.set(x, y, 0);
            }
        }
        let mut blurred = g.clone();
        apply_gray(
            &mut blurred,
            &[FilterSetting::new(Filter::Blur, Some(2), 1.0)],
        );
        assert_eq!(blurred, gauss_blur(&g, 2.0, 2.0));
        // Sharpening a soft edge makes it steeper.
        let mut sharpened = blurred.clone();
        apply_gray(
            &mut sharpened,
            &[FilterSetting::new(Filter::Blur, Some(2), -1.0)],
        );
        let steepness = |img: &GrayImage| img.get(18, 10) as i32 - img.get(21, 10) as i32;
        assert!(steepness(&sharpened) > steepness(&blurred));
    }

    #[test]
    fn the_curves_keep_black_and_white() {
        let g = GrayImage::from_raw(256, 1, (0..=255).collect());
        for f in [Filter::Curve, Filter::Sqr] {
            for coef in [-1.0, 1.0] {
                let mut c = g.clone();
                apply_gray(&mut c, &[setting(f, coef)]);
                assert_eq!(
                    (c.get(0, 0), c.get(255, 0)),
                    (0, 255),
                    "{} {coef}",
                    f.name()
                );
                assert!(
                    c.data().windows(2).all(|p| p[0] <= p[1]),
                    "{} {coef}",
                    f.name()
                );
            }
        }
        // Sqr darkens the middle: 128 becomes (129^2 + 255) / 256 - 1.
        let mut c = g.clone();
        apply_gray(&mut c, &[setting(Filter::Sqr, 1.0)]);
        assert_eq!(c.get(128, 0), 65);
    }

    #[test]
    fn the_median_is_the_median() {
        let g = page(23, 17);
        let r = 2i64;
        let m = median(&g, r as u32);
        for y in 0..17i64 {
            for x in 0..23i64 {
                let mut v: Vec<u8> = (-r..=r)
                    .flat_map(|dy| (-r..=r).map(move |dx| (dx, dy)))
                    .map(|(dx, dy)| {
                        g.get((x + dx).clamp(0, 22) as u32, (y + dy).clamp(0, 16) as u32)
                    })
                    .collect();
                v.sort_unstable();
                assert_eq!(m.get(x as u32, y as u32), v[v.len() / 2], "({x}, {y})");
            }
        }
    }

    #[test]
    fn savitzky_golay_keeps_polynomials() {
        let kernel = sav_gol_kernel(11, 5, 3).unwrap();
        assert!((kernel.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        // A ramp is a polynomial of degree 1: unchanged, edges included (mirrored).
        let ramp = GrayImage::from_raw(30, 30, (0..900).map(|i| (i % 30 * 8) as u8).collect());
        let s = sav_gol(&ramp, 7, 2).unwrap();
        for y in 0..30 {
            for x in 3..27 {
                assert_eq!(s.get(x, y), ramp.get(x, y), "({x}, {y})");
            }
        }
        // Too large a window for the image, or too high a degree for the window.
        assert!(sav_gol(&ramp, 31, 2).is_none());
        assert!(sav_gol(&ramp, 5, 5).is_none());
    }

    #[test]
    fn knn_keeps_a_flat_image() {
        let g = GrayImage::filled(20, 20, 180);
        assert_eq!(knn_denoise(&g, 7, 0.5), g);
    }

    #[test]
    fn the_dots_map_repeats_every_eight_pixels() {
        let d = dots_map(&page(64, 48));
        for y in 0..40 {
            for x in 0..56 {
                assert_eq!(d.get(x, y), d.get(x + 8, y + 8));
            }
        }
    }

    #[test]
    fn unpaper_sets_the_paper_to_one_color() {
        let mut rgb = RgbImage::filled(20, 10, [240, 235, 220]);
        rgb.data_mut()[..3].copy_from_slice(&[236, 232, 216]);
        rgb.data_mut()[30..33].copy_from_slice(&[20, 20, 20]);
        let mut filtered = rgb.clone();
        unpaper_rgb(&mut filtered, 4, 0.5);
        assert_eq!(filtered.get(0, 0), [240, 235, 220]);
        assert_eq!(filtered.get(10, 0), [20, 20, 20]);
    }

    #[test]
    fn the_brightness_moves_every_channel() {
        let mut rgb = RgbImage::filled(4, 1, [200, 100, 50]);
        let gray = rgb.to_gray();
        let mut same = rgb.clone();
        transfer_brightness(&mut same, &gray);
        for (a, b) in same.data().iter().zip(rgb.data()) {
            assert!(a.abs_diff(*b) <= 1);
        }
        let darker = GrayImage::from_raw(4, 1, gray.data().iter().map(|v| v - 40).collect());
        transfer_brightness(&mut rgb, &darker);
        let px = rgb.get(0, 0);
        assert!(px[0].abs_diff(160) <= 1 && px[1].abs_diff(60) <= 1 && px[2].abs_diff(10) <= 1);
    }

    #[test]
    fn radii_are_scaled_for_other_resolutions() {
        let s = FilterSetting::new(Filter::SubtractBg, None, 0.5);
        assert_eq!(s.scaled(1.0), s);
        assert_eq!(s.scaled(1.0 / 6.0).size, Some(8));
        assert_eq!(
            FilterSetting::new(Filter::Blur, Some(2), -0.5)
                .scaled(0.1)
                .size,
            Some(1)
        );
        for f in [
            Filter::UnPaper,
            Filter::Despeckle,
            Filter::Smooth,
            Filter::Sqr,
        ] {
            let s = FilterSetting::new(f, None, 0.5);
            assert_eq!(s.scaled(0.25), s, "{}", f.name());
        }
    }

    #[test]
    fn names_parse_back() {
        for f in Filter::ALL {
            assert_eq!(Filter::parse(f.name()), Some(f));
        }
        assert_eq!(Filter::parse("Sharpen"), Some(Filter::Blur));
        assert_eq!(Filter::parse("RIS_undefect"), Some(Filter::RisUndefect));
    }
}

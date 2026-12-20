//! Evening out the widths of the letters of a dewarped page (`WidthCorrection` and
//! `WidthProfile` of ScanTailor OCR, GPL-3.0-or-later).
//!
//! The depth of a dewarped page is a guess: where it is off, letters come out narrower or wider
//! than elsewhere on the page. The widths of the horizontal runs of ink, against the thickness of
//! the strokes (the vertical runs, which the dewarping hardly changes), measured in windows
//! across the page, give how much each part is too narrow or too wide; the correction then moves
//! the horizontal positions of the dewarped page so that each part gets its width back.

use crate::binarize::otsu_threshold_of;
use crate::geom::Rect;
use crate::gray::GrayImage;

/// Width of a measuring window, in inches.
const WINDOW_INCHES: f64 = 0.27;
/// Corrections that change no part by more than this are left out.
const MIN_DEVIATION: f64 = 0.03;
/// The most a part is made wider or narrower.
const MAX_SCALE: f64 = 1.4;
/// The windows measured have to span this much of the width of the page.
const MIN_COVERAGE: f64 = 0.6;
/// Positions in a correction.
const SAMPLES: usize = 65;

/// Redistributes the horizontal positions of a dewarped page: a position from 0 (the left edge
/// of the model) to 1 (the right one) goes to a corrected one, the parts where the letters came
/// out too narrow stretched and those where they came out too wide compressed. It rises from 0
/// to 1, so the page keeps its size; outside 0..1 it changes nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct WidthCorrection {
    /// The corrected positions of 0, 1/(n-1), ..., 1.
    samples: Vec<f64>,
}

impl WidthCorrection {
    /// The correction of `samples`, the corrected positions of evenly spaced ones from 0 to 1;
    /// `None` unless they rise strictly from 0 to 1.
    pub fn new(samples: Vec<f64>) -> Option<Self> {
        let valid = samples.len() >= 2
            && samples[0] == 0.0
            && *samples.last().unwrap() == 1.0
            && samples.windows(2).all(|w| w[1] > w[0]);
        valid.then_some(Self { samples })
    }

    pub fn samples(&self) -> &[f64] {
        &self.samples
    }

    /// Uncorrected position -> corrected one.
    pub fn map(&self, x: f64) -> f64 {
        // Written so that NaN, which fails every comparison, comes back as it is.
        if !(x > 0.0 && x < 1.0) {
            return x;
        }
        let n = self.samples.len() - 1;
        let pos = x * n as f64;
        let i = (pos as usize).min(n - 1);
        let f = pos - i as f64;
        self.samples[i] + (self.samples[i + 1] - self.samples[i]) * f
    }

    /// Corrected position -> uncorrected one.
    pub fn unmap(&self, x: f64) -> f64 {
        if !(x > 0.0 && x < 1.0) {
            return x;
        }
        let n = self.samples.len() - 1;
        // The first sample above x.
        let above = self.samples.partition_point(|&s| s <= x);
        let i = above.saturating_sub(1).min(n - 1);
        let f = (x - self.samples[i]) / (self.samples[i + 1] - self.samples[i]);
        (i as f64 + f) / n as f64
    }
}

/// How wide the letters are about `x` (pixels), against the median of the page: 1 where they
/// are as wide as usual.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WidthSample {
    pub x: f64,
    pub scale: f64,
}

/// The widths of the letters across `area` of `image` (a dewarped page at `dpi`), in windows
/// a quarter of an inch wide; empty when there is too little text to tell.
pub fn measure(image: &GrayImage, area: Rect, dpi: u32) -> Vec<WidthSample> {
    let rect = area.intersect(&Rect::of_size(image.width(), image.height()));
    if rect.is_empty() || dpi == 0 {
        return Vec::new();
    }
    let region = image.crop(rect, 0xff);
    let threshold = otsu_threshold_of(&region);
    let (w, h) = (region.width() as i32, region.height() as i32);
    let dark = |x: i32, y: i32| region.get(x as u32, y as u32) < threshold;
    let max_run = ((dpi as f64 / 24.0).round() as i32).max(4);
    const MIN_RUN: i32 = 2;
    let fits = |len: i32| (MIN_RUN..=max_run).contains(&len);

    // Horizontal runs (their middle and length) and vertical ones (their length), but for
    // those cut by the edges of the area.
    let mut hor: Vec<(i32, i32)> = Vec::new();
    for y in 0..h {
        let mut start = -1;
        for x in 0..=w {
            let dk = x < w && dark(x, y);
            if dk && start < 0 {
                start = x;
            } else if !dk && start >= 0 {
                if start > 0 && x < w && fits(x - start) {
                    hor.push(((start + x) / 2, x - start));
                }
                start = -1;
            }
        }
    }
    let mut ver: Vec<i32> = Vec::new();
    for x in 0..w {
        let mut start = -1;
        for y in 0..=h {
            let dk = y < h && dark(x, y);
            if dk && start < 0 {
                start = y;
            } else if !dk && start >= 0 {
                if start > 0 && y < h && fits(y - start) {
                    ver.push(y - start);
                }
                start = -1;
            }
        }
    }
    let min_runs = 50.max(h as usize / 10);
    if ver.len() < min_runs {
        return Vec::new();
    }
    let thickness = trimmed_mean(&mut ver);

    hor.sort_unstable();
    let window = ((dpi as f64 * WINDOW_INCHES).round() as i32).max(8);
    let step = window / 2;
    let mut candidates = Vec::new();
    let mut counts = Vec::new();
    let mut first = 0;
    let mut x0 = 0;
    while x0 + window <= w {
        while first < hor.len() && hor[first].0 < x0 {
            first += 1;
        }
        let mut lengths: Vec<i32> = hor[first..]
            .iter()
            .take_while(|r| r.0 < x0 + window)
            .map(|r| r.1)
            .collect();
        if lengths.len() >= min_runs {
            let count = lengths.len() as f64;
            candidates.push(WidthSample {
                x: rect.x as f64 + x0 as f64 + window as f64 / 2.0,
                scale: trimmed_mean(&mut lengths) / thickness,
            });
            counts.push(count);
        }
        x0 += step;
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    // Windows of little text are left out.
    let min_count = 0.5 * median(&counts);
    let mut samples: Vec<WidthSample> = candidates
        .into_iter()
        .zip(counts)
        .filter(|&(_, c)| c >= min_count)
        .map(|(s, _)| s)
        .collect();
    let scales: Vec<f64> = samples.iter().map(|s| s.scale).collect();
    let med = median(&scales);
    for s in &mut samples {
        s.scale /= med;
    }
    samples
}

/// The correction that evens out the widths `samples` of a page whose model spans `left` to
/// `left + width` (pixels); `None` when they are too few, span too little of the page, or
/// change too little.
pub fn correction(samples: &[WidthSample], left: f64, width: f64) -> Option<WidthCorrection> {
    let n = samples.len();
    if n < 5 || !(width > 0.0) || samples[n - 1].x - samples[0].x < MIN_COVERAGE * width {
        return None;
    }
    // A median of three, then a smoothing of three.
    let med: Vec<f64> = (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                samples[i].scale
            } else {
                let (a, b, c) = (samples[i - 1].scale, samples[i].scale, samples[i + 1].scale);
                a.min(b).max(a.max(b).min(c))
            }
        })
        .collect();
    let scale: Vec<f64> = (0..n)
        .map(|i| {
            let prev = med[i.saturating_sub(1)];
            let next = med[(i + 1).min(n - 1)];
            ((prev + 2.0 * med[i] + next) / 4.0).clamp(1.0 / MAX_SCALE, MAX_SCALE)
        })
        .collect();
    if scale.iter().all(|s| (s - 1.0).abs() < MIN_DEVIATION) {
        return None;
    }
    let u: Vec<f64> = samples.iter().map(|s| (s.x - left) / width).collect();
    // How much room a position gets: the inverse of how wide its letters came out.
    let density = |pos: f64| {
        if pos <= u[0] {
            return 1.0 / scale[0];
        }
        if pos >= u[n - 1] {
            return 1.0 / scale[n - 1];
        }
        let i = (u.partition_point(|&v| v <= pos).max(1) - 1).min(n - 2);
        let du = u[i + 1] - u[i];
        if du <= 0.0 {
            return 1.0 / scale[i];
        }
        let f = (pos - u[i]) / du;
        1.0 / (scale[i] + (scale[i + 1] - scale[i]) * f)
    };
    const STEPS: usize = 1024;
    let mut integral = vec![0.0; STEPS + 1];
    for i in 1..=STEPS {
        integral[i] = integral[i - 1] + density((i as f64 - 0.5) / STEPS as f64);
    }
    let total = integral[STEPS];
    let mut out: Vec<f64> = (0..SAMPLES)
        .map(|k| integral[k * STEPS / (SAMPLES - 1)] / total)
        .collect();
    out[0] = 0.0;
    out[SAMPLES - 1] = 1.0;
    WidthCorrection::new(out)
}

/// The mean but for the lowest and the highest tenth.
fn trimmed_mean(values: &mut [i32]) -> f64 {
    values.sort_unstable();
    let cut = values.len() / 10;
    let kept = &values[cut..values.len() - cut];
    kept.iter().map(|&v| v as f64).sum::<f64>() / kept.len() as f64
}

fn median(values: &[f64]) -> f64 {
    let mut v = values.to_vec();
    let mid = v.len() / 2;
    v.select_nth_unstable_by(mid, f64::total_cmp);
    v[mid]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_correction_and_its_inverse() {
        let c = WidthCorrection::new(vec![0.0, 0.1, 0.3, 0.6, 1.0]).unwrap();
        for x in [0.0, 0.05, 0.2, 0.5, 0.77, 0.99, 1.0, -0.5, 1.5] {
            assert!((c.unmap(c.map(x)) - x).abs() < 1e-12, "{x}");
        }
        assert_eq!(c.map(0.25), 0.1);
        assert!(WidthCorrection::new(vec![0.0, 0.5, 0.5, 1.0]).is_none());
        assert!(WidthCorrection::new(vec![0.1, 1.0]).is_none());
    }

    /// Rows of "letters" squeezed sideways on the left half: stems 3 pixels wide there and 6 on
    /// the right, joined at the top by bars 4 pixels high (the thickness of the strokes).
    fn page(w: u32, h: u32) -> GrayImage {
        let mut img = GrayImage::filled(w, h, 0xff);
        for row in (20..h - 40).step_by(40) {
            let mut x = 20;
            while x + 60 < w - 20 {
                let s = if x < w / 2 { 3 } else { 6 };
                let gap = 2 * s + 4;
                for y in row..row + 24 {
                    for dx in 0..s {
                        img.set(x + dx, y, 0);
                        img.set(x + s + gap + dx, y, 0);
                    }
                }
                for y in row..row + 4 {
                    for dx in 0..2 * s + gap {
                        img.set(x + dx, y, 0);
                    }
                }
                x += 2 * s + gap + 10;
            }
        }
        img
    }

    #[test]
    fn narrow_letters_get_more_room() {
        let img = page(2000, 600);
        let samples = measure(&img, Rect::of_size(2000, 600), 300);
        assert!(samples.len() >= 5, "{samples:?}");
        let left = samples.iter().filter(|s| s.x < 900.0).map(|s| s.scale);
        let right = samples.iter().filter(|s| s.x > 1100.0).map(|s| s.scale);
        let mean = |v: Vec<f64>| v.iter().sum::<f64>() / v.len() as f64;
        assert!(mean(left.collect()) < mean(right.collect()));
        let c = correction(&samples, 0.0, 2000.0).unwrap();
        // The left half, whose letters are narrow, takes more than half of the page.
        assert!(c.map(0.5) > 0.55, "{}", c.map(0.5));
    }

    #[test]
    fn even_letters_need_no_correction() {
        let mut img = page(2000, 600);
        // The right half as the left one.
        let left = img.crop(Rect::new(0, 0, 1000, 600), 0xff);
        for y in 0..600 {
            for x in 0..1000 {
                img.set(1000 + x, y, left.get(x, y));
            }
        }
        let samples = measure(&img, Rect::of_size(2000, 600), 300);
        assert!(correction(&samples, 0.0, 2000.0).is_none());
    }
}

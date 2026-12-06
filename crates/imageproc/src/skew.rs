//! Skew detection. Port of `imageproc/SkewFinder` (and the parts of `imageproc/Shear` it uses).
//!
//! The image is vertically sheared by candidate angles; the angle that maximizes the sum of
//! squared differences between black-pixel counts of adjacent lines wins.

use crate::binary::{BinaryImage, count_bits_range};
use crate::reduce::reduce_threshold;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Skew {
    /// Skew angle in degrees. Positive means the content appears rotated clockwise on screen
    /// (y axis pointing down), so the page has to be rotated by `-angle` to fix it — which is
    /// exactly what the deskew stage does (`setEffectiveDeskewAngle(-skew.angle())`).
    pub angle: f64,
    /// Confidence, `>= Skew::GOOD_CONFIDENCE` means the result can be trusted.
    pub confidence: f64,
}

impl Skew {
    pub const GOOD_CONFIDENCE: f64 = 2.0;
}

#[derive(Clone, Debug)]
pub struct SkewFinder {
    pub max_angle: f64,
    pub accuracy: f64,
    pub resolution_ratio: f64,
    pub coarse_reduction: u32,
    pub fine_reduction: u32,
}

impl Default for SkewFinder {
    fn default() -> Self {
        Self {
            max_angle: 7.0,
            accuracy: 0.1,
            resolution_ratio: 1.0,
            coarse_reduction: 2,
            fine_reduction: 1,
        }
    }
}

const LOW_SCORE: f64 = 1000.0;

impl SkewFinder {
    pub fn find_skew(&self, image: &BinaryImage) -> Skew {
        assert!(
            (0.0..=45.0).contains(&self.max_angle),
            "SkewFinder: max skew angle is invalid"
        );
        if image.is_empty() {
            return Skew {
                angle: 0.0,
                confidence: 0.0,
            };
        }
        let reduce = |img: &BinaryImage, i: u32| reduce_threshold(img, if i == 0 { 1 } else { 2 });
        let min_reduction = self.coarse_reduction.min(self.fine_reduction);
        let mut coarse = image.clone();
        for i in 0..min_reduction {
            coarse = reduce(&coarse, i);
        }
        let mut fine = coarse.clone();
        for i in min_reduction..self.coarse_reduction {
            coarse = reduce(&coarse, i);
        }

        let coarse_step = 1.0;
        let mut num_coarse_scores = 0usize;
        let mut sum_coarse_scores = 0.0;
        let mut best_coarse_score = 0.0;
        let mut best_coarse_angle = -self.max_angle;
        let mut angle = -self.max_angle;
        while angle <= self.max_angle + 1e-9 {
            let score = self.process(&coarse, angle);
            sum_coarse_scores += score;
            num_coarse_scores += 1;
            if score > best_coarse_score {
                best_coarse_angle = angle;
                best_coarse_score = score;
            }
            angle += coarse_step;
        }

        if self.accuracy >= coarse_step {
            let confidence = if num_coarse_scores > 1 {
                best_coarse_score / sum_coarse_scores * num_coarse_scores as f64
            } else {
                0.0
            };
            return Skew {
                angle: -best_coarse_angle,
                confidence: confidence - 1.0,
            };
        }

        for i in min_reduction..self.fine_reduction {
            fine = reduce(&fine, i);
        }

        let mut angle_plus = best_coarse_angle + 0.5 * coarse_step;
        let mut angle_minus = best_coarse_angle - 0.5 * coarse_step;
        let mut score_plus = self.process(&fine, angle_plus);
        let mut score_minus = self.process(&fine, angle_minus);
        let fine_score1 = score_plus;
        let fine_score2 = score_minus;
        while angle_plus - angle_minus > self.accuracy {
            if score_plus > score_minus {
                angle_minus = 0.5 * (angle_plus + angle_minus);
                score_minus = self.process(&fine, angle_minus);
            } else if score_plus < score_minus {
                angle_plus = 0.5 * (angle_plus + angle_minus);
                score_plus = self.process(&fine, angle_plus);
            } else {
                break;
            }
        }
        let (best_angle, best_score) = if score_plus > score_minus {
            (angle_plus, score_plus)
        } else if score_plus < score_minus {
            (angle_minus, score_minus)
        } else {
            // Deliberate deviation from the original, which returns `angle_minus` on an exact
            // tie: a symmetric score means the optimum lies between the two probes.
            let mid = 0.5 * (angle_plus + angle_minus);
            (mid, self.process(&fine, mid).max(score_plus))
        };
        if best_score <= LOW_SCORE {
            return Skew {
                angle: -best_angle,
                confidence: 0.0,
            };
        }
        let confidence = if num_coarse_scores > 1 {
            best_score / sum_coarse_scores * num_coarse_scores as f64
        } else {
            let num = num_coarse_scores + 2;
            let sum = sum_coarse_scores + fine_score1 + fine_score2;
            best_score / sum * num as f64
        };
        Skew {
            angle: -best_angle,
            confidence: confidence - 1.0,
        }
    }

    fn process(&self, img: &BinaryImage, angle_deg: f64) -> f64 {
        let tg = angle_deg.to_radians().tan();
        let counts = vshear_row_counts(img, tg / self.resolution_ratio, 0.5 * img.width() as f64);
        calc_score(&counts)
    }
}

/// `SkewFinder::calcScore()` on the per-line black pixel counts.
fn calc_score(counts: &[u32]) -> f64 {
    counts
        .windows(2)
        .map(|w| {
            let d = w[1] as f64 - w[0] as f64;
            d * d
        })
        .sum()
}

/// Black pixel count of every line of the image after `vShearFromTo(src, dst, shear, x_origin,
/// WHITE)`, computed without materializing the sheared image.
pub fn vshear_row_counts(src: &BinaryImage, shear: f64, x_origin: f64) -> Vec<u32> {
    let w = src.width() as i64;
    let h = src.height() as i64;
    let mut counts = vec![0u32; h as usize];
    // shift(x) = floor(0.5 + shear * (x + 0.5 - x_origin)); columns with equal shift form blocks.
    let shift_of = |x: i64| (0.5 + shear * (x as f64 + 0.5 - x_origin)).floor() as i64;
    let mut x1 = 0i64;
    while x1 < w {
        let s = shift_of(x1);
        let mut x2 = x1 + 1;
        while x2 < w && shift_of(x2) == s {
            x2 += 1;
        }
        if s.abs() < h {
            for y in 0..h {
                let ty = y + s;
                if ty < 0 || ty >= h {
                    continue;
                }
                counts[ty as usize] += count_bits_range(src.line(y as u32), x1 as u32, x2 as u32);
            }
        }
        x1 = x2;
    }
    counts
}

/// Materialized vertical shear (`vShearFromTo` with a white background).
pub fn vshear(src: &BinaryImage, shear: f64, x_origin: f64) -> BinaryImage {
    let (w, h) = src.size();
    let mut dst = BinaryImage::new(w, h);
    for x in 0..w {
        let s = (0.5 + shear * (x as f64 + 0.5 - x_origin)).floor() as i64;
        for y in 0..h as i64 {
            let sy = y - s;
            if sy >= 0 && sy < h as i64 && src.get(x, sy as u32) {
                dst.set(x, y as u32, true);
            }
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws text-like horizontal strokes rotated by `angle_deg` (clockwise on screen).
    fn lines_image(angle_deg: f64) -> BinaryImage {
        let (w, h) = (900u32, 700u32);
        let mut img = BinaryImage::new(w, h);
        let t = angle_deg.to_radians().tan();
        for line in 0..20 {
            let y0 = 60.0 + line as f64 * 30.0;
            for x in 50..850u32 {
                // Gaps between "words".
                if (x / 40) % 5 == 4 {
                    continue;
                }
                let yc = y0 + (x as f64 - 450.0) * t;
                for dy in 0..6 {
                    let y = (yc + dy as f64).round() as i64;
                    if y >= 0 && (y as u32) < h {
                        img.set(x, y as u32, true);
                    }
                }
            }
        }
        img
    }

    #[test]
    fn finds_known_skew() {
        for angle in [-3.0, 0.0, 1.7, 4.2] {
            let skew = SkewFinder::default().find_skew(&lines_image(angle));
            assert!(
                skew.confidence >= Skew::GOOD_CONFIDENCE,
                "low confidence for {angle}: {skew:?}"
            );
            // Lines descending to the right (clockwise) are reported as a positive skew.
            assert!(
                (skew.angle - angle).abs() < 0.25,
                "angle {angle}: got {skew:?}"
            );
        }
    }

    #[test]
    fn row_counts_match_materialized_shear() {
        let img = lines_image(2.0);
        for shear in [-0.05, 0.0, 0.031] {
            let fast = vshear_row_counts(&img, shear, 450.0);
            assert_eq!(fast, vshear(&img, shear, 450.0).row_counts());
        }
    }
}

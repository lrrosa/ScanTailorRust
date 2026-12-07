//! Every threshold method, with its suggested window and coefficient, on a synthetic scan.

use scantailor_core::imageproc::background::normalize_illumination;
use scantailor_core::imageproc::binarize::binarize;
use scantailor_core::imageproc::{BinaryImage, GrayImage, Rect};
use scantailor_core::{BinarizeParams, ThresholdMethod, sample};

const DPI: u32 = 150;

/// Inches to pixels.
fn px(inches: f64) -> i32 {
    (inches * DPI as f64).round() as i32
}

/// The left page of the sample spread (from the scanner border to the gutter shadow) and its
/// version with the illumination normalized, which is what the black-and-white output
/// binarizes.
fn left_page() -> (GrayImage, GrayImage) {
    let spread = sample::spread(DPI, 0.0, false).to_gray();
    let rect = Rect::from_ltrb(px(0.3), 0, px(5.3), spread.height() as i32);
    let page = spread.crop(rect, 255);
    let (normalized, _) = normalize_illumination(&page, None);
    (page, normalized)
}

/// Whether a page pixel is inside the left text block, grown by `margin` inches.
fn in_text(x: u32, y: u32, margin: f64) -> bool {
    let [l, t, r, b] = sample::LEFT_TEXT;
    let (x, y) = (x as i32 + px(0.3), y as i32);
    x >= px(l - margin) && x < px(r + margin) && y >= px(t - margin) && y < px(b + margin)
}

/// The share of the ink found, and the share of the empty paper (below the specks of the top
/// margin) that turned black.
fn score(page: &GrayImage, bw: &BinaryImage) -> (f64, f64) {
    let (mut ink, mut found, mut paper, mut black) = (0u32, 0u32, 0u32, 0u32);
    for y in 0..page.height() {
        for x in 0..page.width() {
            if in_text(x, y, 0.0) {
                if page.get(x, y) < 80 {
                    ink += 1;
                    found += bw.get(x, y) as u32;
                }
            } else if !in_text(x, y, 0.05) && y as i32 >= px(0.8) {
                paper += 1;
                black += bw.get(x, y) as u32;
            }
        }
    }
    (found as f64 / ink as f64, black as f64 / paper as f64)
}

#[test]
fn every_method_binarizes_the_sample_page() {
    let (page, normalized) = left_page();
    for method in ThresholdMethod::ALL {
        let (window, coef) = method.suggested_window_coef();
        let params = BinarizeParams {
            method,
            delta: 0,
            window,
            coef,
        };
        let bw = binarize(&normalized, &params, None);
        let (recall, fp) = score(&page, &bw);
        // The words of the sample are solid blocks, taller than LCaM's window: it only finds
        // their edges, where the window sees some contrast.
        let min_recall = if method == ThresholdMethod::Lcam {
            0.75
        } else {
            0.99
        };
        assert!(
            recall >= min_recall && fp <= 0.001,
            "{} (window {window}, coef {coef}): found {:.2}% of the ink, blackened {:.3}% of \
             the paper",
            method.name(),
            recall * 100.0,
            fp * 100.0
        );
    }
}

#[test]
fn method_names_are_the_serialized_names() {
    for method in ThresholdMethod::ALL {
        let json = serde_json::to_string(&method).unwrap();
        assert_eq!(json, format!("\"{}\"", method.name()));
        assert_eq!(
            serde_json::from_str::<ThresholdMethod>(&json).unwrap(),
            method
        );
        assert_eq!(ThresholdMethod::parse(method.name()), Some(method));
        assert_eq!(
            ThresholdMethod::parse(&method.name().to_uppercase()),
            Some(method)
        );
    }
    let mut names: Vec<&str> = ThresholdMethod::ALL.iter().map(|m| m.name()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), ThresholdMethod::ALL.len());
}

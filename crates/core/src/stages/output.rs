//! Stage 6, "Output". Port of the non-dewarping path of `OutputGenerator`.

use rayon::prelude::*;
use scantailor_imageproc::background::{estimate_background, raise_above_background};
use scantailor_imageproc::despeckle::despeckle_in_place;
use scantailor_imageproc::{
    Affine2, BWColor, BinarizeParams, BinaryImage, DespeckleLevel, GrayImage, PointF, Rect,
    RgbImage,
};

use crate::accel::Accelerator;
use crate::io::{OutputImage, SourceImage};
use crate::params::ColorMode;

/// Everything needed to render one output page.
#[derive(Clone, Debug)]
pub struct RenderJob {
    /// Original image pixels -> output pixels.
    pub orig_to_out: Affine2,
    pub size: (u32, u32),
    /// Content box in output pixels; `None` for a blank page.
    pub content: Option<Rect>,
    /// Page outline in output pixels.
    pub outline: Vec<PointF>,
    /// Output resolution (x, y).
    pub dpi: (u32, u32),
    pub color_mode: ColorMode,
    pub binarize: BinarizeParams,
    pub despeckle: Option<DespeckleLevel>,
    pub white_margins: bool,
    pub normalize_illumination: bool,
}

/// What `RenderParams` derives from the color mode: (white margins, normalize illumination,
/// binarize).
fn render_flags(job: &RenderJob) -> (bool, bool, bool) {
    match job.color_mode {
        ColorMode::BlackAndWhite => (true, true, true),
        ColorMode::ColorGrayscale => (
            job.white_margins,
            job.white_margins && job.normalize_illumination,
            false,
        ),
        // Without picture zones a mixed page is rendered like a color one with white margins.
        // As in Universal (and the original's PR #151), its illumination is evened out only when
        // the color options ask for it: the pictures would lose their tones otherwise.
        ColorMode::Mixed => (true, job.white_margins && job.normalize_illumination, false),
    }
}

pub fn render(accel: &Accelerator, src: &SourceImage, job: &RenderJob) -> OutputImage {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let inv = job.orig_to_out.inverse().unwrap_or(Affine2::IDENTITY);
    let content = job
        .content
        .map(|r| r.intersect(&Rect::of_size(w, h)))
        .filter(|r| !r.is_empty());
    let (white_margins, normalize, binarize) = render_flags(job);

    if binarize {
        let Some(content) = content else {
            return OutputImage::Bilevel(BinaryImage::new(w, h));
        };
        let gray = accel.warp_gray(&src.gray, &inv, w, h, 0xff);
        let gray = if normalize {
            let surface = estimate_background(&gray, Some(&job.outline));
            accel.normalize_illumination(&gray, &surface)
        } else {
            gray
        };
        let mut mask = BinaryImage::new(w, h);
        mask.fill_rect(content, BWColor::Black);
        let mut bw = accel.binarize(&gray, &job.binarize, Some(&mask));
        if let Some(level) = job.despeckle {
            despeckle_in_place(&mut bw, job.dpi, level);
        }
        return OutputImage::Bilevel(bw);
    }

    match &src.color {
        Some(color) => {
            let mut rgb = accel.warp_rgb(color, &inv, w, h, [0xff; 3]);
            if normalize {
                let surface = estimate_background(&rgb.to_gray(), Some(&job.outline));
                let bg = surface.render(w, h);
                normalize_rgb(&mut rgb, &bg);
            }
            if white_margins {
                whiten_outside_rgb(&mut rgb, content);
            }
            OutputImage::Rgb(rgb)
        }
        None => {
            let mut gray = accel.warp_gray(&src.gray, &inv, w, h, 0xff);
            if normalize {
                let surface = estimate_background(&gray, Some(&job.outline));
                gray = accel.normalize_illumination(&gray, &surface);
            }
            if white_margins {
                whiten_outside_gray(&mut gray, content);
            }
            OutputImage::Gray(gray)
        }
    }
}

/// `RaiseAboveBackground` applied to every channel.
fn normalize_rgb(rgb: &mut RgbImage, bg: &GrayImage) {
    let w = rgb.width() as usize;
    rgb.data_mut()
        .par_chunks_mut(w * 3)
        .zip(bg.data().par_chunks(w))
        .for_each(|(row, bg_row)| {
            for (px, &b) in row.as_chunks_mut::<3>().0.iter_mut().zip(bg_row) {
                for c in px {
                    *c = raise_above_background(*c, b);
                }
            }
        });
}

fn whiten_outside_gray(img: &mut GrayImage, content: Option<Rect>) {
    let w = img.width() as usize;
    img.data_mut()
        .par_chunks_mut(w)
        .enumerate()
        .for_each(|(y, row)| match content {
            Some(r) if (y as i32) >= r.y && (y as i32) < r.bottom() => {
                row[..r.x as usize].fill(0xff);
                row[r.right() as usize..].fill(0xff);
            }
            _ => row.fill(0xff),
        });
}

fn whiten_outside_rgb(img: &mut RgbImage, content: Option<Rect>) {
    let w = img.width() as usize;
    img.data_mut()
        .par_chunks_mut(w * 3)
        .enumerate()
        .for_each(|(y, row)| match content {
            Some(r) if (y as i32) >= r.y && (y as i32) < r.bottom() => {
                row[..r.x as usize * 3].fill(0xff);
                row[r.right() as usize * 3..].fill(0xff);
            }
            _ => row.fill(0xff),
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A gray page whose paper darkens from left to right, with a dark block in the middle.
    fn uneven_page() -> SourceImage {
        let (w, h) = (300u32, 200u32);
        let mut data = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let ink = (120..180).contains(&x) && (80..120).contains(&y);
                data.push(if ink { 30 } else { 240 - (x * 80 / w) as u8 });
            }
        }
        SourceImage {
            path: "uneven.png".into(),
            gray: GrayImage::from_raw(w, h, data),
            color: None,
            dpi_from_file: None,
            ignored_file_dpi: None,
        }
    }

    fn job(src: &SourceImage, color_mode: ColorMode, normalize: bool) -> RenderJob {
        let (w, h) = src.gray.size();
        let (fw, fh) = (w as f64, h as f64);
        RenderJob {
            orig_to_out: Affine2::IDENTITY,
            size: (w, h),
            content: Some(Rect::of_size(w, h)),
            outline: vec![
                PointF::new(0.0, 0.0),
                PointF::new(fw, 0.0),
                PointF::new(fw, fh),
                PointF::new(0.0, fh),
            ],
            dpi: (300, 300),
            color_mode,
            binarize: BinarizeParams::default(),
            despeckle: None,
            white_margins: true,
            normalize_illumination: normalize,
        }
    }

    /// The left-to-right difference of the paper, on a row without ink.
    fn paper_slope(img: &GrayImage) -> i32 {
        let row = img.row(10);
        row[2] as i32 - row[row.len() - 3] as i32
    }

    #[test]
    fn mixed_mode_evens_the_illumination_only_when_asked() {
        let src = uneven_page();
        let accel = Accelerator::cpu();
        let render_gray = |mode, normalize| match render(&accel, &src, &job(&src, mode, normalize))
        {
            OutputImage::Gray(g) => g,
            other => panic!("expected a gray image, got {}", other.kind()),
        };
        // Without the option, a mixed page keeps its illumination, like a color page.
        let plain = render_gray(ColorMode::Mixed, false);
        assert_eq!(plain, render_gray(ColorMode::ColorGrayscale, false));
        assert!(paper_slope(&plain) > 60, "slope {}", paper_slope(&plain));
        // With it, the paper is evened out.
        let even = render_gray(ColorMode::Mixed, true);
        assert_eq!(even, render_gray(ColorMode::ColorGrayscale, true));
        assert!(
            paper_slope(&even).abs() < 20,
            "slope {}",
            paper_slope(&even)
        );
    }
}

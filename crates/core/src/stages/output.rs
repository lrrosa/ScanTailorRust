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
        ColorMode::Mixed => (true, true, false),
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

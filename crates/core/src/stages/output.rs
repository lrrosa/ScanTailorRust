//! Stage 6, "Output". Port of the non-dewarping path of `OutputGenerator`.

use rayon::prelude::*;
use scantailor_imageproc::background::{estimate_background, raise_above_background};
use scantailor_imageproc::despeckle::despeckle_in_place;
use scantailor_imageproc::rasterize::{fill_polygon, polygon_row_spans};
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
    /// Areas filled with a color (output pixels, RGB).
    pub fill_zones: Vec<(Vec<PointF>, [u8; 3])>,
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
        let mut gray = accel.warp_gray(&src.gray, &inv, w, h, 0xff);
        // Filled before the illumination and the threshold are estimated, as in the original.
        fill_zones_gray(&mut gray, &job.fill_zones);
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
        for (poly, color) in &job.fill_zones {
            let black = luma(*color) < 128;
            let color = if black {
                BWColor::Black
            } else {
                BWColor::White
            };
            fill_polygon(&mut bw, color, poly);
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
            fill_zones_rgb(&mut rgb, &job.fill_zones);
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
            fill_zones_gray(&mut gray, &job.fill_zones);
            OutputImage::Gray(gray)
        }
    }
}

fn luma(c: [u8; 3]) -> u8 {
    ((c[0] as u32 * 299 + c[1] as u32 * 587 + c[2] as u32 * 114 + 500) / 1000) as u8
}

/// The pixels of each zone's polygon: for each row, the spans `[x0, x1)`.
fn zone_spans(poly: &[PointF], w: u32, h: u32) -> Vec<(u32, Vec<(u32, u32)>)> {
    let top = poly
        .iter()
        .map(|p| p.y)
        .fold(f64::INFINITY, f64::min)
        .floor()
        .max(0.0) as u32;
    let bottom = poly
        .iter()
        .map(|p| p.y)
        .fold(f64::NEG_INFINITY, f64::max)
        .ceil()
        .min(h as f64)
        .max(0.0) as u32;
    (top..bottom)
        .map(|y| (y, polygon_row_spans(poly, y, w)))
        .filter(|(_, s)| !s.is_empty())
        .collect()
}

fn fill_zones_gray(img: &mut GrayImage, zones: &[(Vec<PointF>, [u8; 3])]) {
    let (w, h) = img.size();
    for (poly, color) in zones {
        let v = luma(*color);
        for (y, spans) in zone_spans(poly, w, h) {
            let row = &mut img.data_mut()[(y * w) as usize..((y + 1) * w) as usize];
            for (x0, x1) in spans {
                row[x0 as usize..x1 as usize].fill(v);
            }
        }
    }
}

fn fill_zones_rgb(img: &mut RgbImage, zones: &[(Vec<PointF>, [u8; 3])]) {
    let (w, h) = (img.width(), img.height());
    for (poly, color) in zones {
        for (y, spans) in zone_spans(poly, w, h) {
            let row = &mut img.data_mut()[(y * w * 3) as usize..((y + 1) * w * 3) as usize];
            for (x0, x1) in spans {
                for px in row[x0 as usize * 3..x1 as usize * 3].as_chunks_mut::<3>().0 {
                    px.copy_from_slice(color);
                }
            }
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
            page: None,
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
            fill_zones: Vec::new(),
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

    #[test]
    fn fill_zones_cover_the_ink() {
        // The dark block of the page is at x 120..180, y 80..120.
        let src = uneven_page();
        let accel = Accelerator::cpu();
        let block = [
            PointF::new(110.0, 70.0),
            PointF::new(190.0, 70.0),
            PointF::new(190.0, 130.0),
            PointF::new(110.0, 130.0),
        ];
        let mut j = job(&src, ColorMode::BlackAndWhite, true);
        let OutputImage::Bilevel(bw) = render(&accel, &src, &j) else {
            panic!("expected a bilevel image")
        };
        assert!(bw.get(150, 100), "the block is ink");
        j.fill_zones = vec![(block.to_vec(), [255; 3])];
        let OutputImage::Bilevel(bw) = render(&accel, &src, &j) else {
            panic!("expected a bilevel image")
        };
        assert_eq!(bw.count_black_in(Rect::new(110, 70, 80, 60)), 0);

        let mut j = job(&src, ColorMode::ColorGrayscale, false);
        j.fill_zones = vec![(block.to_vec(), [0, 0, 0])];
        let OutputImage::Gray(g) = render(&accel, &src, &j) else {
            panic!("expected a gray image")
        };
        assert_eq!((g.get(110, 70), g.get(189, 129)), (0, 0));
        assert!(g.get(109, 70) > 0 && g.get(190, 129) > 0);
    }
}

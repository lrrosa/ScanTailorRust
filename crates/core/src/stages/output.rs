//! Stage 6, "Output". Port of the non-dewarping path of `OutputGenerator`.
//!
//! Two additions to the illumination of color and grayscale pages: the background of each
//! color channel is evened out on its own, so that cream or yellowed paper comes out white
//! (the original divides the three by the gray background, which keeps the tint); and a page
//! whose background is dark, such as a dark cover, is left as it is, as there is no paper to
//! make white.
//!
//! In the automatic color mode the mode of each page is chosen from the colors of its content
//! ([`crate::stages::color`]); a page with no color is written in gray.

use rayon::prelude::*;
use scantailor_imageproc::background::{estimate_background, raise_above_background};
use scantailor_imageproc::filters::{self, FilterSetting};
use scantailor_imageproc::polynomial::PolynomialSurface;
use scantailor_imageproc::rasterize::{fill_polygon, polygon_row_spans};
use scantailor_imageproc::speckles::remove_specks;
use scantailor_imageproc::{
    Affine2, BWColor, BinarizeParams, BinaryImage, DespeckleLevel, GrayImage, PointF, Rect,
    RgbImage,
};

use crate::accel::Accelerator;
use crate::io::{OutputImage, SourceImage};
use crate::params::ColorMode;
use crate::stages::color::{self, ColorDetection, PageColors};
use crate::stages::dewarp::{DewarpJob, Dewarping};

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
    /// The filters of scantailor-experimental that are on, in the order they run (see
    /// [`crate::params::OutputOptions::filters`]).
    pub filters: Vec<FilterSetting>,
    /// The dewarping, `None` when it is off. Kept last: the stamps of the output files leave out
    /// `None`.
    pub dewarp: Option<DewarpJob>,
}

/// What `RenderParams` derives from the color mode `mode` (never automatic): (white margins,
/// normalize illumination, binarize).
fn render_flags(mode: ColorMode, job: &RenderJob) -> (bool, bool, bool) {
    match mode {
        ColorMode::BlackAndWhite => (true, true, true),
        ColorMode::ColorGrayscale => (
            job.white_margins,
            job.white_margins && job.normalize_illumination,
            false,
        ),
        // Without picture zones a mixed page is rendered like a color one with white margins.
        // As in Universal (and the original's PR #151), its illumination is evened out only when
        // the color options ask for it: the pictures would lose their tones otherwise.
        ColorMode::Mixed | ColorMode::Auto => {
            (true, job.white_margins && job.normalize_illumination, false)
        }
    }
}

/// The page of `job`.
pub fn render(accel: &Accelerator, src: &SourceImage, job: &RenderJob) -> OutputImage {
    render_with_colors(accel, src, job).0
}

/// The page of `job`, and in the automatic color mode the colors found on it (`None` for a
/// blank page, which is black and white).
pub fn render_with_colors(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
) -> (OutputImage, Option<ColorDetection>) {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let inv = job.orig_to_out.inverse().unwrap_or(Affine2::IDENTITY);
    let content = job
        .content
        .map(|r| r.intersect(&Rect::of_size(w, h)))
        .filter(|r| !r.is_empty());
    let detection = match job.color_mode {
        ColorMode::Auto => content.map(|c| detect_colors(accel, src, job, &inv, c)),
        _ => None,
    };
    let (mode, in_color) = match (job.color_mode, detection.as_ref().map(|d| d.colors)) {
        (ColorMode::Auto, None | Some(PageColors::BlackAndWhite)) => {
            (ColorMode::BlackAndWhite, false)
        }
        (ColorMode::Auto, Some(PageColors::Grayscale)) => (ColorMode::ColorGrayscale, false),
        (ColorMode::Auto, Some(PageColors::Mixed)) => (ColorMode::Mixed, false),
        (ColorMode::Auto, Some(PageColors::Color)) => (ColorMode::ColorGrayscale, true),
        (mode, _) => (mode, true),
    };
    let dewarping = job
        .dewarp
        .zip(content)
        .and_then(|(d, c)| Dewarping::find(accel, src, d, &job.orig_to_out, (w, h), job.dpi, c));
    let image = render_in(
        accel,
        src,
        job,
        mode,
        in_color,
        &inv,
        content,
        dewarping.as_ref(),
    );
    (image, detection)
}

/// The gray page without its colors: through the dewarping, if there is one and it works.
fn page_gray(
    accel: &Accelerator,
    src: &SourceImage,
    inv: &Affine2,
    (w, h): (u32, u32),
    dewarping: Option<&Dewarping>,
) -> GrayImage {
    dewarping
        .and_then(|d| d.gray(&src.gray, w, h))
        .unwrap_or_else(|| accel.warp_gray(&src.gray, inv, w, h, 0xff))
}

/// The color page: through the dewarping, if there is one and it works.
fn page_rgb(
    accel: &Accelerator,
    color: &RgbImage,
    inv: &Affine2,
    (w, h): (u32, u32),
    dewarping: Option<&Dewarping>,
) -> RgbImage {
    dewarping
        .and_then(|d| d.rgb(color, w, h))
        .unwrap_or_else(|| accel.warp_rgb(color, inv, w, h, [0xff; 3]))
}

/// The colors of the content `content` of the page of `job` (output pixels), looked at in a
/// small image of it; `inv` maps output pixels to original ones.
fn detect_colors(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    inv: &Affine2,
    content: Rect,
) -> ColorDetection {
    let s = color::analysis_scale(content.w as u32, content.h as u32);
    let (w, h) = (
        ((content.w as f64 * s).round() as u32).max(1),
        ((content.h as f64 * s).round() as u32).max(1),
    );
    let to_out = Affine2::scale(1.0 / s, 1.0 / s)
        .then(&Affine2::translate(content.x as f64, content.y as f64));
    let to_src = to_out.then(inv);
    // A stain or a stamp filled over does not count.
    let zones: Vec<(Vec<PointF>, [u8; 3])> = job
        .fill_zones
        .iter()
        .map(|(poly, c)| {
            let poly = poly
                .iter()
                .map(|p| PointF::new((p.x - content.x as f64) * s, (p.y - content.y as f64) * s))
                .collect();
            (poly, *c)
        })
        .collect();
    match &src.color {
        Some(rgb) => {
            let mut small = accel.warp_rgb(rgb, &to_src, w, h, [0xff; 3]);
            fill_zones_rgb(&mut small, &zones);
            color::detect(Some(&small), &small.to_gray())
        }
        None => {
            let mut small = accel.warp_gray(&src.gray, &to_src, w, h, 0xff);
            fill_zones_gray(&mut small, &zones);
            color::detect(None, &small)
        }
    }
}

/// The page of `job` in the color mode `mode` (never automatic), from the colors of the source
/// if `in_color`, else from its gray; through `dewarping` if there is one.
#[allow(clippy::too_many_arguments)]
fn render_in(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    mode: ColorMode,
    in_color: bool,
    inv: &Affine2,
    content: Option<Rect>,
    dewarping: Option<&Dewarping>,
) -> OutputImage {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let inv = *inv;
    let (white_margins, normalize, binarize) = render_flags(mode, job);
    // The content box and the fill zones go where the dewarping takes them.
    let dewarped_job;
    let (job, content) = match dewarping {
        Some(d) => {
            dewarped_job = RenderJob {
                fill_zones: job
                    .fill_zones
                    .iter()
                    .map(|(poly, c)| (poly.iter().map(|&p| d.map_point(p)).collect(), *c))
                    .collect(),
                ..job.clone()
            };
            (
                &dewarped_job,
                content
                    .map(|c| d.map_rect(c, w, h))
                    .filter(|r| !r.is_empty()),
            )
        }
        None => (job, content),
    };

    if binarize {
        let Some(content) = content else {
            return OutputImage::Bilevel(BinaryImage::new(w, h));
        };
        let mut gray = page_gray(accel, src, &inv, (w, h), dewarping);
        // Filled before the illumination and the threshold are estimated, as in the original.
        fill_zones_gray(&mut gray, &job.fill_zones);
        filters::apply_gray(&mut gray, &job.filters);
        let mut gray = if normalize {
            let surface = estimate_background(&gray, Some(&job.outline));
            accel.normalize_illumination(&gray, &surface)
        } else {
            gray
        };
        if let Some((iters, coef)) = filters::unpaper_of(&job.filters) {
            filters::unpaper_gray(&mut gray, iters, coef);
        }
        let mut mask = BinaryImage::new(w, h);
        mask.fill_rect(content, BWColor::Black);
        let mut bw = accel.binarize(&gray, &job.binarize, Some(&mask));
        if let Some(level) = job.despeckle {
            remove_specks(&mut bw, job.dpi, level);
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

    match src.color.as_ref().filter(|_| in_color) {
        Some(color) => {
            let mut rgb = page_rgb(accel, color, &inv, (w, h), dewarping);
            if filters::any_gray(&job.filters) {
                let mut gray = rgb.to_gray();
                filters::apply_gray(&mut gray, &job.filters);
                filters::transfer_brightness(&mut rgb, &gray);
            }
            if normalize {
                let surface = estimate_background(&rgb.to_gray(), Some(&job.outline));
                if is_light(&surface) {
                    let channels: [PolynomialSurface; 3] = std::array::from_fn(|c| {
                        estimate_background(&channel(&rgb, c), Some(&job.outline))
                    });
                    let bg = surface.render(w, h);
                    let channel_bg = channels.map(|s| s.render(w, h));
                    normalize_rgb(&mut rgb, &bg, &channel_bg);
                }
            }
            if let Some((iters, coef)) = filters::unpaper_of(&job.filters) {
                filters::unpaper_rgb(&mut rgb, iters, coef);
            }
            if white_margins {
                whiten_outside_rgb(&mut rgb, content);
            }
            fill_zones_rgb(&mut rgb, &job.fill_zones);
            OutputImage::Rgb(rgb)
        }
        None => {
            let mut gray = page_gray(accel, src, &inv, (w, h), dewarping);
            filters::apply_gray(&mut gray, &job.filters);
            if normalize {
                let surface = estimate_background(&gray, Some(&job.outline));
                if is_light(&surface) {
                    gray = accel.normalize_illumination(&gray, &surface);
                }
            }
            if let Some((iters, coef)) = filters::unpaper_of(&job.filters) {
                filters::unpaper_gray(&mut gray, iters, coef);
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

/// Below this median level the background of a page is not paper: its illumination is left as
/// it is.
const MIN_PAPER_LEVEL: u8 = 128;

/// Whether the background `surface` is light, as paper is (its median over the page).
fn is_light(surface: &PolynomialSurface) -> bool {
    let mut levels = surface.render(32, 32).into_raw();
    levels.sort_unstable();
    levels[levels.len() / 2] >= MIN_PAPER_LEVEL
}

/// Channel `c` (0 red, 1 green, 2 blue) of `rgb`.
fn channel(rgb: &RgbImage, c: usize) -> GrayImage {
    let data = rgb.data().iter().skip(c).step_by(3).copied().collect();
    GrayImage::from_raw(rgb.width(), rgb.height(), data)
}

/// How far the background of a channel may lie from the gray one, as a fraction of it: the tint
/// of paper that is nearly white (cream, yellowed) is removed, while a page of colored paper
/// keeps most of its color.
const MAX_TINT: f64 = 0.15;

/// `RaiseAboveBackground` applied to every channel, each with its own background `channel_bg`,
/// kept within [`MAX_TINT`] of the gray one `bg`.
fn normalize_rgb(rgb: &mut RgbImage, bg: &GrayImage, channel_bg: &[GrayImage; 3]) {
    let w = rgb.width() as usize;
    let [r, g, b] = channel_bg;
    rgb.data_mut()
        .par_chunks_mut(w * 3)
        .enumerate()
        .for_each(|(y, row)| {
            let line = y * w..(y + 1) * w;
            let gray = &bg.data()[line.clone()];
            let rows = [
                &r.data()[line.clone()],
                &g.data()[line.clone()],
                &b.data()[line],
            ];
            for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let level = gray[x] as f64;
                let (lo, hi) = (
                    level * (1.0 - MAX_TINT),
                    (level * (1.0 + MAX_TINT)).min(255.0),
                );
                for (c, v) in px.iter_mut().enumerate() {
                    let b = (rows[c][x] as f64).clamp(lo, hi).round() as u8;
                    *v = raise_above_background(*v, b);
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
            filters: Vec::new(),
            dewarp: None,
        }
    }

    /// The left-to-right difference of the paper, on a row without ink.
    fn paper_slope(img: &GrayImage) -> i32 {
        let row = img.row(10);
        row[2] as i32 - row[row.len() - 3] as i32
    }

    /// A color scan of lines of text, with a red block if `red`.
    fn color_page(red: bool) -> SourceImage {
        let (w, h) = (400u32, 300u32);
        let mut rgb = RgbImage::filled(w, h, [235; 3]);
        for line in 0..10 {
            for y in 20 + line * 25..28 + line * 25 {
                let row = rgb.row_mut(y);
                for x in (30..370).filter(|x| (x - 30) % 40 < 30) {
                    row[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&[20; 3]);
                }
            }
        }
        if red {
            for y in 100..200 {
                for px in rgb.row_mut(y)[150 * 3..300 * 3].as_chunks_mut::<3>().0 {
                    *px = [220, 60, 40];
                }
            }
        }
        SourceImage {
            path: "page.png".into(),
            page: None,
            gray: rgb.to_gray(),
            color: Some(rgb),
            dpi_from_file: None,
            ignored_file_dpi: None,
        }
    }

    #[test]
    fn the_automatic_mode_chooses_from_the_colors_of_the_page() {
        let accel = Accelerator::cpu();
        let text = color_page(false);
        let (out, d) = render_with_colors(&accel, &text, &job(&text, ColorMode::Auto, false));
        assert_eq!(d.map(|d| d.colors), Some(PageColors::BlackAndWhite));
        assert_eq!(out.kind(), "bilevel");

        let red = color_page(true);
        let (out, d) = render_with_colors(&accel, &red, &job(&red, ColorMode::Auto, false));
        assert_eq!(d.map(|d| d.colors), Some(PageColors::Color));
        assert_eq!(out.kind(), "color");

        // A blank page is black and white, without a look at its colors.
        let mut blank = job(&red, ColorMode::Auto, false);
        blank.content = None;
        let (out, d) = render_with_colors(&accel, &red, &blank);
        assert!(d.is_none());
        assert_eq!(out.kind(), "bilevel");

        // Another mode is not detected.
        let (_, d) = render_with_colors(&accel, &red, &job(&red, ColorMode::BlackAndWhite, false));
        assert!(d.is_none());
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

    #[test]
    fn filters_change_pages_of_every_mode() {
        let accel = Accelerator::cpu();
        let sqr = vec![FilterSetting::new(filters::Filter::Sqr, None, 1.0)];

        // Gray: Sqr darkens the gray paper on the right (163 to 104).
        let src = uneven_page();
        let mut j = job(&src, ColorMode::ColorGrayscale, false);
        let OutputImage::Gray(plain) = render(&accel, &src, &j) else {
            panic!("expected a gray image")
        };
        j.filters = sqr.clone();
        let OutputImage::Gray(g) = render(&accel, &src, &j) else {
            panic!("expected a gray image")
        };
        assert!(g.get(290, 10) + 40 < plain.get(290, 10));

        // Color: the red block is darker and still red.
        let src = color_page(true);
        let mut j = job(&src, ColorMode::ColorGrayscale, false);
        let OutputImage::Rgb(plain) = render(&accel, &src, &j) else {
            panic!("expected a color image")
        };
        j.filters = sqr;
        let OutputImage::Rgb(rgb) = render(&accel, &src, &j) else {
            panic!("expected a color image")
        };
        let ([r0, g0, _], [r, g, b]) = (plain.get(200, 150), rgb.get(200, 150));
        assert!(
            r < r0 && g < g0 && r > g + 100 && r > b + 100,
            "{:?}",
            [r, g, b]
        );

        // Black and white: blurring the source thickens nothing but rounds the corners of the
        // block.
        let src = uneven_page();
        let mut j = job(&src, ColorMode::BlackAndWhite, false);
        let OutputImage::Bilevel(plain) = render(&accel, &src, &j) else {
            panic!("expected a bilevel image")
        };
        j.filters = vec![FilterSetting::new(filters::Filter::Blur, Some(6), 1.0)];
        let OutputImage::Bilevel(bw) = render(&accel, &src, &j) else {
            panic!("expected a bilevel image")
        };
        assert!(plain.get(120, 80) && !bw.get(120, 80));
        assert!(bw.get(150, 100));
    }
}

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
//!
//! The mixed mode is the original's: the pictures of the page are found
//! ([`scantailor_imageproc::pictures`]), the picture zones of the page add or take away some,
//! and the rest is binarized as a black-and-white page is. Unlike the original, a mixed page on
//! which no picture is found is written in black and white.

use anyhow::Result;
use rayon::prelude::*;
use scantailor_imageproc::background::{estimate_background, raise_above_background};
use scantailor_imageproc::binarize::{OTSU_BOUNDS, light};
use scantailor_imageproc::conncomp::ConnectivityMap;
use scantailor_imageproc::dewarp::geom::V2;
use scantailor_imageproc::dewarp::model::DistortionModel;
use scantailor_imageproc::filters::{self, FilterSetting};
use scantailor_imageproc::pictures;
use scantailor_imageproc::polynomial::PolynomialSurface;
use scantailor_imageproc::rasterize::{fill_polygon, polygon_row_spans};
use scantailor_imageproc::smooth;
use scantailor_imageproc::speckles::remove_specks;
use scantailor_imageproc::textcolor;
use scantailor_imageproc::{
    Affine2, BWColor, BinarizeParams, BinaryImage, Connectivity, DespeckleLevel, GrayImage, PointF,
    Rect, RgbImage,
};

use crate::accel::Accelerator;
use crate::io::{OutputImage, SourceImage};
use crate::memory;
use crate::params::{
    ColorMode, DewarpCurves, OutputOptions, PictureShape, PictureZoneKind, TextColor,
};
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
    /// The strength of the morphology of the text, from 0 to 1, or none.
    pub morphology: Option<f64>,
    pub white_margins: bool,
    pub normalize_illumination: bool,
    /// Areas filled with a color (output pixels, RGB).
    pub fill_zones: Vec<(Vec<PointF>, [u8; 3])>,
    /// The filters of scantailor-experimental that are on, in the order they run (see
    /// [`crate::params::OutputOptions::filters`]).
    pub filters: Vec<FilterSetting>,
    /// The dewarping, `None` when it is off. Kept after the older fields: the stamps of the
    /// output files leave out `None`.
    pub dewarp: Option<DewarpJob>,
    /// The pictures of a page that is mixed or may be (automatic mode), `None` for the others;
    /// left out of the stamps when `None`, like `dewarp`.
    pub pictures: Option<PictureJob>,
    /// The colors of the text and the posterizing, `None` when the text is black and nothing
    /// is posterized; left out of the stamps when `None`.
    pub palette: Option<PaletteJob>,
    /// The areas with a threshold or a despeckling of their own, in their order; left out of the
    /// stamps when there are none.
    pub bw_zones: Vec<BwArea>,
}

/// The bounds of Otsu's threshold in an area with an adjustment of its own.
const AREA_BOUNDS: (u8, u8) = (5, 250);

/// An area of the black-and-white text of a page made with other settings than the rest
/// ([`crate::project::BwZone`]).
#[derive(Clone, Debug, PartialEq)]
pub struct BwArea {
    /// Its corners, output pixels.
    pub polygon: Vec<PointF>,
    /// The adjustment of the threshold, which is still that of the whole page; `None` for the one
    /// of the page.
    pub delta: Option<i32>,
    pub despeckle: Option<DespeckleLevel>,
}

/// The colors of the text of a page and its posterizing
/// ([`crate::params::OutputOptions::text_color`], [`crate::params::OutputOptions::posterize`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteJob {
    pub text: TextColor,
    /// The colors of [`TextColor::Reduced`].
    pub colors: u8,
    /// Of a color or grayscale page, or of the text in [`TextColor::Original`].
    pub posterize: Option<textcolor::Posterize>,
}

impl PaletteJob {
    /// What `options` do to a page in the color mode `mode`: `None` if nothing, so that the
    /// stamps of the other pages stay.
    pub fn of(options: &OutputOptions, mode: ColorMode) -> Option<Self> {
        let text = match mode {
            ColorMode::ColorGrayscale => TextColor::Black,
            _ => options.text_color,
        };
        let posterize = options
            .posterize
            .filter(|_| {
                matches!(mode, ColorMode::ColorGrayscale | ColorMode::Auto)
                    || text == TextColor::Original
            })
            .map(|p| p.to_params());
        (!text.is_black() || posterize.is_some()).then_some(Self {
            text,
            colors: options
                .text_colors
                .clamp(textcolor::MIN_KMEANS_COLORS, textcolor::MAX_KMEANS_COLORS),
            posterize,
        })
    }

    /// The colors of the text, if it is not black.
    fn text(palette: Option<Self>) -> Option<Self> {
        palette.filter(|p| !p.text.is_black())
    }
}

/// How the pictures of a mixed page are found ([`crate::params::OutputOptions::picture_shape`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PictureJob {
    pub shape: PictureShape,
    pub higher_sensitivity: bool,
    /// The sensitivity of the boxes of [`PictureShape::Rectangular`] when below 100, else none.
    pub box_sensitivity: Option<u8>,
    /// The picture zones of the page in output pixels, in their order.
    pub zones: Vec<(Vec<PointF>, PictureZoneKind)>,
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
        // The pictures of a mixed page as on a color one with white margins. As in Universal
        // (and the original's PR #151), their illumination is evened out only when the color
        // options ask for it: they would lose their tones otherwise. Its text is binarized as on
        // a black-and-white page.
        ColorMode::Mixed | ColorMode::Auto => {
            (true, job.white_margins && job.normalize_illumination, false)
        }
    }
}

/// The page of `job`.
pub fn render(accel: &Accelerator, src: &SourceImage, job: &RenderJob) -> OutputImage {
    render_with_colors(accel, src, job).0
}

/// The bytes that a page takes for each of its pixels, `in_color` or gray: those of the finished
/// page, and those in memory at the same time while it is made and written to its file.
/// Measured; text in black and white needs many, for the labels of its specks and letters, and a
/// page in color about as many, with the bytes of its file.
fn bytes_per_pixel(mode: ColorMode, in_color: bool) -> (u64, u64) {
    const MOST: u64 = 18;
    let tone = if in_color { 3 } else { 1 };
    match mode {
        ColorMode::BlackAndWhite => (1, MOST),
        ColorMode::ColorGrayscale if !in_color => (tone, 5),
        ColorMode::ColorGrayscale | ColorMode::Mixed | ColorMode::Auto => (tone, MOST),
    }
}

/// The memory it takes to make a page of `size` pixels in the color mode `mode`, from an image
/// in color or gray.
pub(crate) fn working_memory(size: [u32; 2], mode: ColorMode, in_color: bool) -> u64 {
    let (_, working) = bytes_per_pixel(mode, in_color);
    (u64::from(size[0]) * u64::from(size[1])).saturating_mul(working)
}

/// Checks that there is memory to make the page of `job` from `src`: its content box, the
/// margins, the largest page and the resolution can give it any size.
pub fn check_memory(src: &SourceImage, job: &RenderJob) -> Result<()> {
    let (bytes, working) = bytes_per_pixel(job.color_mode, src.color.is_some());
    memory::check(
        "a page",
        (job.size.0.into(), job.size.1.into()),
        bytes,
        working,
        "see its content box, its margins and the resolution of the output",
    )
}

/// The page of `job`, and in the automatic color mode the colors found on it (`None` for a
/// blank page, which is black and white). For a page that may have any size, first
/// [`check_memory`].
pub fn render_with_colors(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
) -> (OutputImage, Option<ColorDetection>) {
    let page = render_page(accel, src, job);
    (page.image, page.colors)
}

/// A page and what was found on it to make it.
pub struct RenderedPage {
    pub image: OutputImage,
    /// In the automatic color mode, the colors of the page; `None` for a blank one.
    pub colors: Option<ColorDetection>,
    /// The dewarping the page was made with, which takes its zones along; `None` without one,
    /// or when it found no curves.
    pub dewarping: Option<Dewarping>,
}

/// The page of `job` as [`render_with_colors`] makes it, with its dewarping.
pub fn render_page(accel: &Accelerator, src: &SourceImage, job: &RenderJob) -> RenderedPage {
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
    let dewarping =
        job.dewarp.as_ref().zip(content).and_then(|(d, c)| {
            Dewarping::find(accel, src, d, &job.orig_to_out, (w, h), job.dpi, c)
        });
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
    RenderedPage {
        image,
        colors: detection,
        dewarping,
    }
}

/// The pictures the mixed mode finds on the page of `job` by itself, without its picture zones
/// and its dewarping: boxes for [`PictureShape::Rectangular`], else their outlines, as polygons
/// in output pixels. To make zones of them, which can be edited.
pub fn found_pictures(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    shape: PictureShape,
    higher_sensitivity: bool,
    box_sensitivity: Option<u8>,
) -> Vec<Vec<PointF>> {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let Some(content) = job
        .content
        .map(|r| r.intersect(&Rect::of_size(w, h)))
        .filter(|r| !r.is_empty())
    else {
        return Vec::new();
    };
    let inv = job.orig_to_out.inverse().unwrap_or(Affine2::IDENTITY);
    let (_, mut gray) = bw_page(accel, src, job, &inv, content, None);
    whiten_outside_gray(&mut gray, Some(content));
    let mut mask = pictures::picture_mask(&gray, job.dpi, higher_sensitivity);
    drop(gray);
    let mut inside = BinaryImage::new(w, h);
    inside.fill_rect(content, BWColor::Black);
    mask.and_assign(&inside);
    match shape {
        PictureShape::Rectangular => pictures::rect_areas(&mask, full_or(box_sensitivity))
            .into_iter()
            .filter(|r| !r.is_empty())
            .map(|r| {
                let r = r.to_f();
                vec![
                    PointF::new(r.x, r.y),
                    PointF::new(r.right(), r.y),
                    PointF::new(r.right(), r.bottom()),
                    PointF::new(r.x, r.bottom()),
                ]
            })
            .collect(),
        // Cells of about half a millimeter.
        _ => pictures::outlines(&mask, (job.dpi.0.max(job.dpi.1) / 50).max(1)),
    }
}

/// The curves the dewarping of `job` straightens (original image pixels), to set them by hand:
/// those of the page in the manual mode, else points along those it finds, or the top and the
/// bottom of the content box when it finds none. `None` without a dewarping or content.
pub fn dewarp_curves(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
) -> Option<DewarpCurves> {
    let d = job.dewarp.as_ref()?;
    if let Some(c) = &d.curves {
        return Some(c.clone());
    }
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let content = job.content?.intersect(&Rect::of_size(w, h));
    if content.is_empty() {
        return None;
    }
    let model = match Dewarping::find(accel, src, d, &job.orig_to_out, (w, h), job.dpi, content) {
        Some(found) => found.model,
        None => {
            let out_to_orig = job.orig_to_out.inverse()?;
            let to_orig = |p: V2| V2::from(out_to_orig.map(p.into()));
            let flat = DistortionModel::flat(&content.to_f());
            DistortionModel::new(flat.top.mapped(to_orig), flat.bottom.mapped(to_orig))
        }
    };
    Some(DewarpCurves::of_model(&model))
}

/// The polygons `polygons` of the page of `job` (output pixels) where its dewarping takes them:
/// as they are when it has none, or finds no curves.
pub fn dewarped_polygons(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    polygons: &[Vec<PointF>],
) -> Vec<Vec<PointF>> {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let content = job
        .content
        .map(|r| r.intersect(&Rect::of_size(w, h)))
        .filter(|r| !r.is_empty());
    let dewarping =
        job.dewarp.as_ref().zip(content).and_then(|(d, c)| {
            Dewarping::find(accel, src, d, &job.orig_to_out, (w, h), job.dpi, c)
        });
    match dewarping {
        Some(d) => polygons
            .iter()
            .map(|p| p.iter().map(|&c| d.map_point(c)).collect())
            .collect(),
        None => polygons.to_vec(),
    }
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
    // The content box and the zones go where the dewarping takes them.
    let dewarped_job;
    let (job, content) = match dewarping {
        Some(d) => {
            let map = |poly: &[PointF]| poly.iter().map(|&p| d.map_point(p)).collect();
            dewarped_job = RenderJob {
                fill_zones: job
                    .fill_zones
                    .iter()
                    .map(|(poly, c)| (map(poly), *c))
                    .collect(),
                pictures: job.pictures.as_ref().map(|p| PictureJob {
                    zones: p.zones.iter().map(|(poly, k)| (map(poly), *k)).collect(),
                    ..p.clone()
                }),
                bw_zones: job
                    .bw_zones
                    .iter()
                    .map(|z| BwArea {
                        polygon: map(&z.polygon),
                        ..z.clone()
                    })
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
        let (bw, mut gray) = bw_page(accel, src, job, &inv, content, dewarping);
        // Colored text in the black-and-white mode, not on a page the automatic one makes
        // black and white: it has no colors.
        let palette = PaletteJob::text(job.palette).filter(|_| mode == job.color_mode);
        let Some(palette) = palette else {
            return OutputImage::Bilevel(bw);
        };
        let tone = match src.color.as_ref().filter(|_| in_color) {
            Some(_) => tone_page(
                accel,
                src,
                job,
                true,
                &inv,
                Some(content),
                dewarping,
                (true, true),
            ),
            None => {
                whiten_outside_gray(&mut gray, Some(content));
                OutputImage::Gray(gray)
            }
        };
        return color_text(&bw, &tone, &palette, job.dpi);
    }
    if mode == ColorMode::Mixed {
        // The text in black and white, the pictures as on a color or grayscale page.
        let Some(content) = content else {
            return OutputImage::Bilevel(BinaryImage::new(w, h));
        };
        let (bw, mut gray) = bw_page(accel, src, job, &inv, content, dewarping);
        whiten_outside_gray(&mut gray, Some(content));
        let pictures = job.pictures.clone().unwrap_or_default();
        let mask = picture_mask(&pictures, &gray, job.dpi, content);
        drop(gray);
        let palette = PaletteJob::text(job.palette);
        // A page without pictures is black and white.
        let pictures = mask.count_black() > 0;
        if !pictures && palette.is_none() {
            return OutputImage::Bilevel(bw);
        }
        let tone = tone_page(
            accel,
            src,
            job,
            in_color,
            &inv,
            Some(content),
            dewarping,
            (white_margins, normalize),
        );
        let text = palette.map(|p| color_text(&bw, &tone, &p, job.dpi));
        if !pictures {
            return text.unwrap_or(OutputImage::Bilevel(bw));
        }
        return combine_mixed(tone, &bw, text.as_ref(), &mask);
    }
    let mut image = tone_page(
        accel,
        src,
        job,
        in_color,
        &inv,
        content,
        dewarping,
        (white_margins, normalize),
    );
    if let Some(p) = job.palette.and_then(|p| p.posterize) {
        posterize_image(&mut image, p);
    }
    image
}

/// The text `text` (black) in its colors on `tone`, the page in color or gray, as `palette`
/// wants them; white elsewhere.
fn color_text(
    text: &BinaryImage,
    tone: &OutputImage,
    palette: &PaletteJob,
    dpi: (u32, u32),
) -> OutputImage {
    let noise = textcolor::DEFAULT_NOISE_REDUCTION;
    let letters = textcolor::max_letter_pixels(dpi);
    let mut colored = match tone {
        OutputImage::Bilevel(_) => return OutputImage::Bilevel(text.clone()),
        OutputImage::Rgb(rgb) => OutputImage::Rgb(match palette.text {
            TextColor::Reduced => {
                let segments = textcolor::segment_labels(text, rgb, dpi, noise);
                textcolor::reduce_text_colors(rgb, text, &segments, palette.colors, true, letters)
            }
            _ => textcolor::segment(text, rgb, dpi, noise),
        }),
        OutputImage::Gray(gray) => OutputImage::Gray(match palette.text {
            TextColor::Reduced => {
                let segments = ConnectivityMap::new(text, Connectivity::Conn8).labels;
                let rgb = rgb_of_gray(gray);
                textcolor::reduce_text_colors(&rgb, text, &segments, palette.colors, true, letters)
                    .to_gray()
            }
            _ => textcolor::segment_gray(text, gray),
        }),
    };
    if palette.text == TextColor::Original
        && let Some(p) = palette.posterize
    {
        posterize_image(&mut colored, p);
    }
    colored
}

fn rgb_of_gray(gray: &GrayImage) -> RgbImage {
    let (w, h) = gray.size();
    RgbImage::from_raw(w, h, gray.data().iter().flat_map(|&v| [v; 3]).collect())
}

/// `image` posterized (a gray one as gray).
fn posterize_image(image: &mut OutputImage, p: textcolor::Posterize) {
    match image {
        OutputImage::Bilevel(_) => {}
        OutputImage::Rgb(rgb) => textcolor::posterize(rgb, p),
        OutputImage::Gray(gray) => {
            let mut rgb = rgb_of_gray(gray);
            textcolor::posterize(&mut rgb, p);
            *gray = rgb.to_gray();
        }
    }
}

/// The page in black and white, and the gray it is made from (illumination evened out,
/// filtered); `content` is the area of ink.
fn bw_page(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    inv: &Affine2,
    content: Rect,
    dewarping: Option<&Dewarping>,
) -> (BinaryImage, GrayImage) {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    let mut gray = page_gray(accel, src, inv, (w, h), dewarping);
    // Filled before the illumination and the threshold are estimated, as in the original.
    fill_zones_gray(&mut gray, &job.fill_zones);
    filters::apply_gray(&mut gray, &job.filters);
    let surface = estimate_background(&gray, Some(&job.outline));
    let mut gray = accel.normalize_illumination(&gray, &surface);
    if let Some((iters, coef)) = filters::unpaper_of(&job.filters) {
        filters::unpaper_gray(&mut gray, iters, coef);
    }
    let mut mask = BinaryImage::new(w, h);
    mask.fill_rect(content, BWColor::Black);
    // The morphology binarizes a smoothed copy: the gray stays for the pictures.
    let dpi = job.dpi.0.min(job.dpi.1);
    let smoothed = job
        .morphology
        .map(|coef| smooth::smooth_gray(&gray, coef, dpi));
    let made_with = |delta: Option<i32>, despeckle: Option<DespeckleLevel>| {
        let params = BinarizeParams {
            delta: delta.unwrap_or(job.binarize.delta),
            ..job.binarize
        };
        // An area given an adjustment gets it all: pencil and faint stamps are almost as light as
        // the paper.
        let bounds = match delta {
            Some(_) => AREA_BOUNDS,
            None => OTSU_BOUNDS,
        };
        let from = smoothed.as_ref().unwrap_or(&gray);
        let mut bw = accel.binarize_within(from, &params, Some(&mask), bounds);
        if let Some(coef) = job.morphology {
            smooth::smooth_edges(&mut bw, coef, dpi);
        }
        if let Some(level) = despeckle {
            remove_specks(&mut bw, job.dpi, level);
        }
        bw
    };
    let mut bw = made_with(None, job.despeckle);
    // The areas with settings of their own come from the whole page made with them: the same
    // global threshold, and the specks at their edges judged with all that is around.
    let mut kinds: Vec<(Option<i32>, Option<DespeckleLevel>, BinaryImage)> = Vec::new();
    for zone in &job.bw_zones {
        let known = kinds
            .iter()
            .position(|k| (k.0, k.1) == (zone.delta, zone.despeckle));
        let n = known.unwrap_or_else(|| {
            let page = made_with(zone.delta, zone.despeckle);
            kinds.push((zone.delta, zone.despeckle, page));
            kinds.len() - 1
        });
        let mut area = BinaryImage::new(w, h);
        fill_polygon(&mut area, BWColor::Black, &zone.polygon);
        bw.subtract_assign(&area);
        area.and_assign(&kinds[n].2);
        bw.or_assign(&area);
    }
    drop(kinds);
    drop(smoothed);
    for (poly, color) in &job.fill_zones {
        let black = luma(*color) < 128;
        let color = if black {
            BWColor::Black
        } else {
            BWColor::White
        };
        fill_polygon(&mut bw, color, poly);
    }
    (bw, gray)
}

/// The adjustment of the threshold with which the letters of a page do not break
/// ([`scantailor_imageproc::binarize::light`]), from its gray at `dpi`, with its outline and its
/// content there. At the same resolution for every page, whatever that of the output.
pub fn light_print_adjustment(
    accel: &Accelerator,
    gray: &GrayImage,
    outline: &[PointF],
    content: Rect,
    dpi: u32,
) -> i32 {
    let surface = estimate_background(gray, Some(outline));
    let even = accel.normalize_illumination(gray, &surface);
    light::light_print_adjustment(&even, content, dpi)
}

/// The page in color, from the colors of the source if `in_color`, else in gray.
#[allow(clippy::too_many_arguments)]
fn tone_page(
    accel: &Accelerator,
    src: &SourceImage,
    job: &RenderJob,
    in_color: bool,
    inv: &Affine2,
    content: Option<Rect>,
    dewarping: Option<&Dewarping>,
    (white_margins, normalize): (bool, bool),
) -> OutputImage {
    let (w, h) = (job.size.0.max(1), job.size.1.max(1));
    match src.color.as_ref().filter(|_| in_color) {
        Some(color) => {
            let mut rgb = page_rgb(accel, color, inv, (w, h), dewarping);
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
            let mut gray = page_gray(accel, src, inv, (w, h), dewarping);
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

/// A sensitivity of the boxes of pictures, the whole box when none.
fn full_or(sensitivity: Option<u8>) -> u8 {
    sensitivity.unwrap_or(pictures::FULL_BOX_SENSITIVITY)
}

/// The pictures of a mixed page (black), from its gray `gray` at `dpi` (white outside the
/// content), its picture zones, and nothing outside its content `content`.
fn picture_mask(
    pictures: &PictureJob,
    gray: &GrayImage,
    dpi: (u32, u32),
    content: Rect,
) -> BinaryImage {
    let (w, h) = gray.size();
    let found = || pictures::picture_mask(gray, dpi, pictures.higher_sensitivity);
    let mut mask = match pictures.shape {
        PictureShape::Free => found(),
        PictureShape::Rectangular => {
            pictures::rectangular(&found(), full_or(pictures.box_sensitivity))
        }
        PictureShape::Off => BinaryImage::new(w, h),
    };
    for kind in [PictureZoneKind::Picture, PictureZoneKind::Text] {
        let color = match kind {
            PictureZoneKind::Picture => BWColor::Black,
            PictureZoneKind::Text => BWColor::White,
        };
        for (poly, _) in pictures.zones.iter().filter(|(_, k)| *k == kind) {
            fill_polygon(&mut mask, color, poly);
        }
    }
    let mut inside = BinaryImage::new(w, h);
    inside.fill_rect(content, BWColor::Black);
    mask.and_assign(&inside);
    mask
}

/// The mixed page: `bw` (or the colored text `text`, of the kind of `tone`) where `mask` is
/// white, `tone` where it is black (a picture). In the pictures black and white are made 1 and
/// 254, as in the original (`reserveBlackAndWhite`): what is pure black or white on the page is
/// the text and the paper.
fn combine_mixed(
    tone: OutputImage,
    bw: &BinaryImage,
    text: Option<&OutputImage>,
    mask: &BinaryImage,
) -> OutputImage {
    let level = |x: u32, y: u32| match text {
        Some(OutputImage::Gray(t)) => t.get(x, y),
        _ if bw.get(x, y) => 0x00,
        _ => 0xff,
    };
    let color = |x: u32, y: u32| match text {
        Some(OutputImage::Rgb(t)) => t.get(x, y),
        _ => [level(x, y); 3],
    };
    let reserve = |v: u8| v.clamp(1, 254);
    match tone {
        OutputImage::Gray(mut g) => {
            let w = g.width() as usize;
            g.data_mut()
                .par_chunks_mut(w)
                .enumerate()
                .for_each(|(y, row)| {
                    let y = y as u32;
                    for (x, v) in row.iter_mut().enumerate() {
                        let x = x as u32;
                        *v = if mask.get(x, y) {
                            reserve(*v)
                        } else {
                            level(x, y)
                        };
                    }
                });
            OutputImage::Gray(g)
        }
        OutputImage::Rgb(mut c) => {
            let w = c.width() as usize;
            c.data_mut()
                .par_chunks_mut(w * 3)
                .enumerate()
                .for_each(|(y, row)| {
                    let y = y as u32;
                    for (x, px) in row.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                        let x = x as u32;
                        if !mask.get(x, y) {
                            *px = color(x, y);
                        } else if px.iter().all(|&v| v == px[0]) {
                            *px = [reserve(px[0]); 3];
                        }
                    }
                });
            OutputImage::Rgb(c)
        }
        other => other,
    }
}

fn luma(c: [u8; 3]) -> u8 {
    ((c[0] as u32 * 299 + c[1] as u32 * 587 + c[2] as u32 * 114 + 500) / 1000) as u8
}

/// The pixels of each zone's polygon: for each row, the spans `[x0, x1)`.
pub(crate) fn zone_spans(poly: &[PointF], w: u32, h: u32) -> Vec<(u32, Vec<(u32, u32)>)> {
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

pub(crate) fn fill_zones_gray(img: &mut GrayImage, zones: &[(Vec<PointF>, [u8; 3])]) {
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

pub(crate) fn fill_zones_rgb(img: &mut RgbImage, zones: &[(Vec<PointF>, [u8; 3])]) {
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
            morphology: None,
            white_margins: true,
            normalize_illumination: normalize,
            fill_zones: Vec::new(),
            filters: Vec::new(),
            dewarp: None,
            pictures: None,
            palette: None,
            bw_zones: Vec::new(),
        }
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

    /// [`color_page`] with its first lines of text in blue.
    fn blue_text_page() -> SourceImage {
        let mut src = color_page(false);
        let rgb = src.color.as_mut().unwrap();
        for y in 20..80 {
            for px in rgb.row_mut(y).as_chunks_mut::<3>().0 {
                if px[0] < 100 {
                    *px = [30, 40, 170];
                }
            }
        }
        src.gray = rgb.to_gray();
        src
    }

    fn colors_of(img: &RgbImage) -> Vec<[u8; 3]> {
        let mut colors = img.data().as_chunks::<3>().0.to_vec();
        colors.sort();
        colors.dedup();
        colors
    }

    #[test]
    fn text_keeps_its_colors_if_asked() {
        let accel = Accelerator::cpu();
        let src = blue_text_page();
        let palette = |text, posterize: Option<crate::params::Posterize>| {
            let options = OutputOptions {
                text_color: text,
                text_colors: 2,
                posterize,
                ..Default::default()
            };
            let mut j = job(&src, ColorMode::BlackAndWhite, false);
            j.palette = PaletteJob::of(&options, ColorMode::BlackAndWhite);
            j
        };
        let rgb = |j: &RenderJob| match render(&accel, &src, j) {
            OutputImage::Rgb(c) => c,
            other => panic!("expected a color image, got {}", other.kind()),
        };
        let black = render(&accel, &src, &palette(TextColor::Black, None));
        let OutputImage::Bilevel(bw) = &black else {
            panic!("black text is black and white")
        };
        // The text where it was, blue at the top, dark below.
        let original = rgb(&palette(TextColor::Original, None));
        for y in 0..300 {
            for x in 0..400 {
                assert_eq!(original.get(x, y) != [0xff; 3], bw.get(x, y), "{x} {y}");
            }
        }
        let [r, g, b] = original.get(35, 24);
        assert!(b > 140 && r < 80 && g < 80, "{r} {g} {b}");
        assert!(original.get(35, 124).iter().all(|&v| v < 60));
        // Reduced: white and two colors, black one of them.
        let reduced = rgb(&palette(TextColor::Reduced, None));
        let colors = colors_of(&reduced);
        assert!(colors.len() == 3 && colors.contains(&[0; 3]), "{colors:?}");
        assert_eq!(reduced.get(35, 124), [0; 3]);
        // Posterized: the dark text black.
        let posterized = rgb(&palette(TextColor::Original, Some(Default::default())));
        assert_eq!(posterized.get(35, 124), [0; 3]);
        assert!(colors_of(&posterized).len() <= colors_of(&original).len());
        // Posterizing alone leaves black-and-white pages, and a page the automatic mode makes
        // black and white keeps black text.
        let options = OutputOptions {
            posterize: Some(Default::default()),
            ..Default::default()
        };
        assert_eq!(PaletteJob::of(&options, ColorMode::BlackAndWhite), None);
        let mut auto = palette(TextColor::Original, None);
        auto.color_mode = ColorMode::Auto;
        let text = color_page(false);
        assert_eq!(render(&accel, &text, &auto).kind(), "bilevel");
        // A color page posterized has a few colors.
        let mut color = job(&src, ColorMode::ColorGrayscale, false);
        color.palette = PaletteJob::of(&options, ColorMode::ColorGrayscale);
        assert!(colors_of(&rgb(&color)).len() <= 64);
    }

    /// A gray page at 300 DPI whose paper darkens from left to right: lines of text at the top,
    /// a photograph (x 300..550, y 250..450) below.
    fn mixed_page() -> SourceImage {
        let (w, h) = (600u32, 500u32);
        let mut g = GrayImage::from_raw(
            w,
            h,
            (0..w * h).map(|i| 240 - (i % w * 60 / w) as u8).collect(),
        );
        for line in 0..4 {
            let y0 = 40 + line * 40;
            for x in (40..560).step_by(12) {
                for y in y0..y0 + 25 {
                    for dx in 0..3 {
                        g.set(x + dx, y, 20);
                    }
                }
            }
        }
        for y in 0..200u32 {
            for x in 0..250u32 {
                let v = 50.0
                    + 80.0 * (x as f64 / 250.0)
                    + 30.0 * ((x as f64 / 17.0).sin() * (y as f64 / 23.0).cos());
                g.set(300 + x, 250 + y, v as u8);
            }
        }
        SourceImage {
            path: "mixed.png".into(),
            page: None,
            gray: g,
            color: None,
            dpi_from_file: None,
            ignored_file_dpi: None,
        }
    }

    /// The photograph of [`mixed_page`], inside its edges and but for its lightest part on the
    /// right, which the detection leaves out in places.
    const PHOTO: Rect = Rect {
        x: 310,
        y: 260,
        w: 200,
        h: 180,
    };

    fn render_gray(accel: &Accelerator, src: &SourceImage, job: &RenderJob) -> GrayImage {
        match render(accel, src, job) {
            OutputImage::Gray(g) => g,
            other => panic!("expected a gray image, got {}", other.kind()),
        }
    }

    /// Whether `a` and `b` are the same in `r`, but for black and white made 1 and 254.
    fn same_in(a: &GrayImage, b: &GrayImage, r: Rect) -> bool {
        (r.y..r.bottom()).all(|y| {
            (r.x..r.right()).all(|x| {
                let (x, y) = (x as u32, y as u32);
                a.get(x, y) == b.get(x, y).clamp(1, 254)
            })
        })
    }

    #[test]
    fn a_mixed_page_has_its_text_in_black_and_white_and_its_pictures_in_gray() {
        let src = mixed_page();
        let accel = Accelerator::cpu();
        let tone = render_gray(&accel, &src, &job(&src, ColorMode::ColorGrayscale, false));
        let mixed = render_gray(&accel, &src, &job(&src, ColorMode::Mixed, false));
        // The text and the paper are black and white, as on a black-and-white page.
        let levels = (0..220).flat_map(|y| mixed.row(y).iter().copied());
        assert!(levels.clone().all(|v| v == 0 || v == 255));
        assert!(levels.filter(|&v| v == 0).count() > 10_000);
        assert!(same_in(&mixed, &tone, PHOTO));
        let OutputImage::Bilevel(bw) =
            render(&accel, &src, &job(&src, ColorMode::BlackAndWhite, true))
        else {
            panic!("expected a bilevel image")
        };
        let as_bw = |x, y| mixed.get(x, y) == 0;
        assert!((0..220).all(|y| (0..600).all(|x| as_bw(x, y) == bw.get(x, y))));
        // Without the option the picture keeps its illumination, like a color page; with it,
        // it is evened out like one.
        let tone = render_gray(&accel, &src, &job(&src, ColorMode::ColorGrayscale, true));
        let even = render_gray(&accel, &src, &job(&src, ColorMode::Mixed, true));
        assert!(same_in(&even, &tone, PHOTO));
        assert!(!same_in(&mixed, &tone, PHOTO));
    }

    #[test]
    fn picture_zones_and_shapes_decide_what_is_a_picture() {
        let src = mixed_page();
        let accel = Accelerator::cpu();
        let tone = render_gray(&accel, &src, &job(&src, ColorMode::ColorGrayscale, false));
        let rect = |r: Rect| {
            let (l, t, rr, b) = (r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64);
            vec![
                PointF::new(l, t),
                PointF::new(rr, t),
                PointF::new(rr, b),
                PointF::new(l, b),
            ]
        };
        let with = |shape, zones: Vec<(Rect, PictureZoneKind)>| {
            let mut j = job(&src, ColorMode::Mixed, false);
            j.pictures = Some(PictureJob {
                shape,
                higher_sensitivity: false,
                box_sensitivity: None,
                zones: zones.into_iter().map(|(r, k)| (rect(r), k)).collect(),
            });
            render(&accel, &src, &j)
        };
        // Without the pictures found, a page without zones is black and white.
        assert_eq!(with(PictureShape::Off, vec![]).kind(), "bilevel");
        // A picture zone on the text keeps it in gray; a text zone on the photograph binarizes
        // the photograph there.
        let lines = Rect::new(30, 30, 200, 100);
        let half = Rect::new(300, 250, 125, 200);
        let OutputImage::Gray(g) = with(
            PictureShape::Free,
            vec![
                (lines, PictureZoneKind::Picture),
                (half, PictureZoneKind::Text),
            ],
        ) else {
            panic!("expected a gray image")
        };
        assert!(same_in(&g, &tone, lines));
        assert!((260..440).all(|y| (310..420).all(|x| matches!(g.get(x, y), 0 | 255))));
        assert!(same_in(&g, &tone, Rect::new(430, 260, 80, 180)));
        // A text zone is taken away after the pictures are added, whatever their order.
        let OutputImage::Gray(g) = with(
            PictureShape::Off,
            vec![
                (half, PictureZoneKind::Text),
                (PHOTO, PictureZoneKind::Picture),
            ],
        ) else {
            panic!("expected a gray image")
        };
        assert!(same_in(&g, &tone, Rect::new(430, 260, 80, 180)));
        assert!(matches!(g.get(350, 300), 0 | 255));
    }

    #[test]
    fn the_morphology_smooths_the_letters_of_black_and_white_pages() {
        // Strokes with jagged edges, and specks of one pixel.
        let (w, h) = (300u32, 200u32);
        let mut g = GrayImage::filled(w, h, 235);
        for x0 in (40..260).step_by(20) {
            for y in 40..160u32 {
                let jag = (y / 2 % 2) * 2;
                for x in x0 + jag..x0 + 8 {
                    g.set(x, y, 20);
                }
            }
        }
        for (x, y) in [(20, 20), (280, 180)] {
            g.set(x, y, 20);
        }
        let src = SourceImage {
            gray: g,
            ..mixed_page()
        };
        let accel = Accelerator::cpu();
        let bw = |m: Option<f64>| {
            let mut j = job(&src, ColorMode::BlackAndWhite, false);
            j.morphology = m;
            match render(&accel, &src, &j) {
                OutputImage::Bilevel(b) => b,
                other => panic!("expected a bilevel image, got {}", other.kind()),
            }
        };
        let plain = bw(None);
        let smooth = bw(Some(1.0));
        assert!(plain.get(20, 20) && !smooth.get(20, 20), "the speck stays");
        // The edges of the strokes are straight: the same number of black pixels in each row.
        let rows = |b: &BinaryImage| -> Vec<u32> {
            (60..140)
                .map(|y| (0..w).filter(|&x| b.get(x, y)).count() as u32)
                .collect()
        };
        let spread = |r: Vec<u32>| r.iter().max().unwrap() - r.iter().min().unwrap();
        assert!(spread(rows(&plain)) > 10, "{:?}", rows(&plain));
        assert!(
            spread(rows(&smooth)) < spread(rows(&plain)) / 2,
            "{:?}",
            rows(&smooth)
        );
        // The page is otherwise the same.
        let (a, b) = (plain.count_black() as f64, smooth.count_black() as f64);
        assert!((a - b).abs() < a * 0.1, "{a} {b}");
    }

    #[test]
    fn the_pictures_found_can_be_made_zones() {
        let src = mixed_page();
        let accel = Accelerator::cpu();
        let j = job(&src, ColorMode::Mixed, false);
        for shape in [PictureShape::Free, PictureShape::Rectangular] {
            let found = found_pictures(&accel, &src, &j, shape, false, None);
            assert_eq!(found.len(), 1, "{shape:?} {found:?}");
            let b = scantailor_imageproc::RectF::bounding(&found[0]);
            let p = PHOTO.to_f();
            // Around the photograph, as the mask of the mixed mode has it.
            let covers = b.x <= p.x + 8.0
                && b.y <= p.y + 8.0
                && b.right() >= p.right() - 8.0
                && b.bottom() >= p.bottom() - 8.0;
            assert!(
                covers && b.w < p.w * 1.5 && b.h < p.h * 1.5,
                "{shape:?} {b:?} {p:?}"
            );
        }
        // Made zones with the detection off, the page comes out as with the detection.
        let found = found_pictures(&accel, &src, &j, PictureShape::Rectangular, false, None);
        // A lower sensitivity of the boxes cuts the box down, never out of it.
        let cut = found_pictures(&accel, &src, &j, PictureShape::Rectangular, false, Some(95));
        assert_eq!(cut.len(), found.len());
        let bounds = |p: &Vec<PointF>| {
            let xs = p.iter().map(|q| q.x);
            let ys = p.iter().map(|q| q.y);
            let (x0, x1) = (
                xs.clone().fold(f64::MAX, f64::min),
                xs.fold(f64::MIN, f64::max),
            );
            let (y0, y1) = (
                ys.clone().fold(f64::MAX, f64::min),
                ys.fold(f64::MIN, f64::max),
            );
            (x0, y0, x1, y1)
        };
        let (a, b) = (bounds(&found[0]), bounds(&cut[0]));
        assert!(
            b.0 >= a.0 && b.1 >= a.1 && b.2 <= a.2 && b.3 <= a.3,
            "{a:?} {b:?}"
        );
        let mut zoned = j.clone();
        zoned.pictures = Some(PictureJob {
            shape: PictureShape::Off,
            higher_sensitivity: false,
            box_sensitivity: None,
            zones: found
                .into_iter()
                .map(|p| (p, PictureZoneKind::Picture))
                .collect(),
        });
        assert_ne!(render(&accel, &src, &zoned).kind(), "bilevel");
    }

    #[test]
    fn rectangular_pictures_are_boxes() {
        // A round photograph: its box is a picture, corners included.
        let mut src = mixed_page();
        let (cx, cy, r) = (425.0, 350.0, 95.0);
        for y in 250..450u32 {
            for x in 300..550u32 {
                let d = ((x as f64 - cx).powi(2) + (y as f64 - cy).powi(2)).sqrt();
                if d > r {
                    src.gray.set(x, y, 235);
                }
            }
        }
        let accel = Accelerator::cpu();
        let mut j = job(&src, ColorMode::Mixed, false);
        let corner = (340, 265);
        let free = render_gray(&accel, &src, &j);
        assert!(matches!(free.get(corner.0, corner.1), 0 | 255));
        assert!(!matches!(free.get(425, 350), 0 | 255));
        j.pictures = Some(PictureJob {
            shape: PictureShape::Rectangular,
            ..Default::default()
        });
        let boxed = render_gray(&accel, &src, &j);
        assert!(!matches!(boxed.get(corner.0, corner.1), 0 | 255));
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

    /// An area with a threshold or a despeckling of its own is as on the page made with them; the
    /// rest of the page does not change.
    #[test]
    fn areas_are_made_with_settings_of_their_own() {
        // Two columns alike: letters, specks and a faint line.
        let (w, h) = (600u32, 400u32);
        let mut gray = GrayImage::filled(w, h, 235);
        let mut block = |x: u32, y: u32, bw: u32, bh: u32, v: u8| {
            for y in y..y + bh {
                for x in x..x + bw {
                    gray.set(x, y, v);
                }
            }
        };
        for column in [0, 300] {
            for (line, i) in (0..6).flat_map(|line| (0..9).map(move |i| (line, i))) {
                block(column + 30 + i * 26, 40 + line * 30, 16, 14, 20);
            }
            for i in 0..5 {
                block(column + 40 + i * 50, 264, 2, 2, 20);
            }
            block(column + 40, 320, 200, 5, 150);
        }
        let src = SourceImage {
            path: "page.png".into(),
            page: None,
            gray,
            color: None,
            dpi_from_file: None,
            ignored_file_dpi: None,
        };
        let made = |j: &RenderJob| match render(&Accelerator::cpu(), &src, j) {
            OutputImage::Bilevel(bw) => bw,
            _ => panic!("expected a bilevel image"),
        };
        // Whether the specks and the line of each column are there.
        let seen = |bw: &BinaryImage| {
            [0, 300].map(|x| {
                let ink = |y: i32, h: i32| bw.count_black_in(Rect::new(x, y, 300, h)) > 0;
                [ink(255, 20), ink(310, 30)]
            })
        };
        let normal = Some(DespeckleLevel::Normal);
        let mut j = job(&src, ColorMode::BlackAndWhite, true);
        j.despeckle = normal;
        let plain = made(&j);
        assert_eq!(seen(&plain), [[false; 2]; 2]);
        let area = |x: f64, y: f64, delta: Option<i32>, despeckle| BwArea {
            polygon: [(0.0, 0.0), (300.0, 0.0), (300.0, 50.0), (0.0, 50.0)]
                .map(|(dx, dy)| PointF::new(x + dx, y + dy))
                .to_vec(),
            delta,
            despeckle,
        };
        j.bw_zones = vec![
            area(0.0, 245.0, None, None),
            area(300.0, 300.0, Some(90), normal),
        ];
        let bw = made(&j);
        assert_eq!(seen(&bw), [[true, false], [false, true]]);
        for y in 0..h {
            for x in 0..w {
                let in_area = match x < 300 {
                    true => (245..295).contains(&y),
                    false => (300..350).contains(&y),
                };
                assert!(in_area || bw.get(x, y) == plain.get(x, y), "{x} {y}");
            }
        }
        // The last one counts where they overlap.
        j.bw_zones.push(area(0.0, 245.0, None, normal));
        assert_eq!(seen(&made(&j)), [[false, false], [false, true]]);
        // In the text of a mixed page too.
        j.color_mode = ColorMode::Mixed;
        j.bw_zones.pop();
        let corner = Rect::new(560, 370, 40, 30).to_f().corners().to_vec();
        j.pictures = Some(PictureJob {
            shape: PictureShape::Off,
            zones: vec![(corner, PictureZoneKind::Picture)],
            ..Default::default()
        });
        let OutputImage::Gray(mixed) = render(&Accelerator::cpu(), &src, &j) else {
            panic!("expected a gray image")
        };
        let text = BinaryImage::from_gray(&mixed, 128);
        assert_eq!(seen(&text), [[true, false], [false, true]]);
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

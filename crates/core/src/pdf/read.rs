//! PDF input: every page of a PDF file is an input image.
//!
//! A scanned page, whose only content is one image covering most of it (and maybe the text of
//! OCR, invisible or under the image), gives that image as it is stored in the file, turned
//! upright as the page shows it, at the resolution it has on the page: its size in pixels
//! against its size in points. What a clip hides does not count: Adobe Acrobat's Paper Capture
//! keeps the rules and pictures it found in a scan under an empty clip, over the scan. Nor does
//! what is outside the page, which may show only some of its image (the `CropBox`, with which
//! programs trim the edges of scans, or make two pages of one spread).
//! Any other page (text, drawings, several images) is rendered, at the resolution of its
//! images or else [`RENDER_DPI`]. This is what the ScanTailor Deviant fork does with MuPDF;
//! here the files are read, their images decoded and the pages rendered by `hayro`.
//! The annotations of the pages (comments, stamps, form fields) are left out: they were put
//! over the scan, and are not part of it.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use anyhow::{Context as _, Result, anyhow, bail};
use hayro::hayro_interpret::{BlendMode, font::GlyphRun};
use hayro::hayro_interpret::{
    ClipPath, Context, Device, DrawMode, DrawProps, FillRule, Image, ImageData, ImageDrawProps,
    InterpreterCache, InterpreterSettings, Paint, RenderContent, SoftMask, TransformExt,
    interpret_page,
};
use hayro::hayro_syntax::page::Page;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::kurbo::{Affine, BezPath, Point, Rect, Shape};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use scantailor_imageproc::{GrayImage, RgbImage};

use super::limits;
pub use crate::decode::Pixels;
use crate::io::Dpi;
use crate::memory;

/// Resolution at which a page without images is rendered.
pub const RENDER_DPI: u32 = 300;

/// The resolutions a rendered page may get: that of its images, rounded to one of these.
const RENDER_DPIS: [u32; 5] = [150, 200, 300, 400, 600];

/// Longest side of a rendered page, pixels; above it the resolution is lowered.
const MAX_RENDER_SIDE: f64 = 20_000.0;

/// An image is the scan of its page when it covers at least this part of it.
const SCAN_COVERAGE: f64 = 0.5;

/// How many PDF files are kept in memory: the pages of a file are loaded one at a time.
const CACHED_FILES: usize = 2;

/// A page of a PDF, as pixels.
pub struct PdfPage {
    /// RGB, or gray in all three channels for a gray page.
    pub pixels: Pixels,
    pub dpi: Dpi,
    /// The page was rendered, rather than its image taken as it is.
    pub rendered: bool,
}

/// The number of pages of a PDF file.
pub fn page_count(path: &Path) -> Result<u32> {
    let pdf = open(path)?;
    Ok(pdf.pages().len() as u32)
}

/// Page `page` (counted from 1) of a PDF file.
pub fn load_page(path: &Path, page: u32) -> Result<PdfPage> {
    let pdf = open(path)?;
    let pages = pdf.pages();
    let n = pages.len();
    let p = page
        .checked_sub(1)
        .and_then(|i| pages.get(i as usize))
        .ok_or_else(|| anyhow!("{} has no page {page} (it has {n})", path.display()))?;
    // A broken file must not take the program down with it.
    let read = catch_unwind(AssertUnwindSafe(|| read_page(p)))
        .map_err(|_| anyhow!("the PDF reader failed on this page"))
        .and_then(|r| r)
        .with_context(|| format!("page {page} of {}", path.display()))?;
    let (read, why) = read;
    if let Some(why) = why {
        log::info!(
            "page {page} of {}: rendered at {} DPI ({why})",
            path.display(),
            read.dpi.x
        );
    }
    Ok(read)
}

/// The scan of a page, or else the page rendered and why.
fn read_page(page: &Page<'_>) -> Result<(PdfPage, Option<String>)> {
    let mut survey = survey(page);
    let dpi = survey.render_dpi();
    let too_large = survey.too_large.take();
    match (survey.into_scan()?, too_large) {
        (Ok(scan), _) => Ok((scan, None)),
        // Rendering the page decodes all its images.
        (Err(_), Some(error)) => Err(error),
        (Err(why), None) => Ok((render(page, dpi)?, Some(why))),
    }
}

/// The bytes of PDF files, shared by the loads of their pages.
struct Cached {
    path: PathBuf,
    /// Size and time of the file when read.
    stamp: (u64, Option<SystemTime>),
    data: Arc<Vec<u8>>,
}

static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

fn data(path: &Path) -> Result<Arc<Vec<u8>>> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("cannot open {}", path.display()))?;
    let stamp = (meta.len(), meta.modified().ok());
    // Held while reading, so that the pages loaded at the same time read the file once.
    let mut cache = CACHE.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(i) = cache
        .iter()
        .position(|c| c.path == path && c.stamp == stamp)
    {
        let c = cache.remove(i);
        let data = c.data.clone();
        cache.insert(0, c);
        return Ok(data);
    }
    let data =
        Arc::new(std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?);
    cache.insert(
        0,
        Cached {
            path: path.to_path_buf(),
            stamp,
            data: data.clone(),
        },
    );
    cache.truncate(CACHED_FILES);
    Ok(data)
}

fn open(path: &Path) -> Result<Pdf> {
    let data = data(path)?;
    match catch_unwind(|| Pdf::new(data)) {
        Ok(Ok(pdf)) => Ok(pdf),
        Ok(Err(LoadPdfError::Decryption(_))) => bail!(
            "{} is protected by a password, which this program cannot open",
            path.display()
        ),
        Ok(Err(LoadPdfError::Invalid)) | Err(_) => {
            bail!("{} is not a PDF file, or is damaged", path.display())
        }
    }
}

// ---- what a page holds --------------------------------------------------------------------

/// An image drawn on a page.
struct Drawn {
    /// From image pixels (x right, y down) to points of the page as shown (y down).
    transform: Affine,
    /// Size given by the file, pixels.
    size: (u32, u32),
    /// The part of the page it covers.
    coverage: f64,
}

/// How pages are interpreted: their content, without their annotations.
fn settings() -> InterpreterSettings {
    InterpreterSettings {
        render_content: RenderContent::PAGE,
        ..Default::default()
    }
}

/// A clip path in force, on the page as shown.
struct Clip {
    path: BezPath,
    fill: FillRule,
    bounds: Rect,
}

impl Clip {
    fn contains(&self, p: Point) -> bool {
        let w = self.path.winding(p);
        match self.fill {
            FillRule::NonZero => w != 0,
            FillRule::EvenOdd => w % 2 != 0,
        }
    }
}

/// What a page draws, found by running its content through [`Survey`] as a device.
struct Survey {
    /// The page as shown, points.
    page: Rect,
    images: Vec<Drawn>,
    /// The pixels of the first image, when it covers the page.
    first: Option<Pixels>,
    /// The first image covers the page but could not be decoded.
    undecodable: bool,
    /// Why the first of the images that cannot be decoded for their size cannot be.
    too_large: Option<anyhow::Error>,
    /// Where text and drawings were drawn before the first image, points of the page as shown:
    /// the images may hide them (OCR programs put the text under the scan, too).
    under: Vec<Rect>,
    /// Visible text, or drawings other than a white background under the images.
    other: bool,
    /// The clip paths in force.
    clips: Vec<Clip>,
}

fn survey(page: &Page<'_>) -> Survey {
    let (w, h) = page.render_dimensions();
    let bbox = Rect::new(0.0, 0.0, w as f64, h as f64);
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        page.initial_transform(true).to_kurbo(),
        bbox,
        &cache,
        page.xref(),
        settings(),
    );
    let mut survey = Survey {
        page: bbox,
        images: Vec::new(),
        first: None,
        undecodable: false,
        too_large: None,
        under: Vec::new(),
        other: false,
        clips: Vec::new(),
    };
    interpret_page(page, &mut ctx, &mut survey);
    survey
}

impl Survey {
    /// The image of a scanned page, upright, with its resolution; or why the page is not one.
    fn into_scan(self) -> Result<Result<PdfPage, String>> {
        let img = match self.images.as_slice() {
            [img] => img,
            [] => return Ok(Err("no image".into())),
            many => return Ok(Err(format!("{} images", many.len()))),
        };
        if self.other {
            return Ok(Err("text or drawings after the image".into()));
        }
        if !self.under.is_empty() {
            return Ok(Err("text or drawings that the image does not hide".into()));
        }
        if img.coverage < SCAN_COVERAGE {
            let part = img.coverage * 100.0;
            return Ok(Err(format!("the image covers {part:.0}% of the page")));
        }
        if self.undecodable {
            bail!("cannot decode the image of the page");
        }
        let Some(pixels) = self.first else {
            return Ok(Err("the image was not decoded".into()));
        };
        let Some(axes) = Axes::of(&img.transform) else {
            return Ok(Err("the image is sheared".into()));
        };
        let [a, b, c, d, _, _] = img.transform.as_coeffs();
        // The decoded image may be another size than the file says (a damaged stream).
        let (w, h) = pixels.size();
        let (dw, dh) = (img.size.0.max(1) as f64, img.size.1.max(1) as f64);
        let x_dpi = w as f64 * 72.0 / (a.hypot(b) * dw);
        let y_dpi = h as f64 * 72.0 / (c.hypot(d) * dh);
        let (x_dpi, y_dpi) = if axes.turned() {
            (y_dpi, x_dpi)
        } else {
            (x_dpi, y_dpi)
        };
        let dpi = Dpi::new(snap(x_dpi), snap(y_dpi));
        let place = Rect::new(0.0, 0.0, dw, dh);
        let place = img.transform.transform_rect_bbox(place);
        Ok(Ok(PdfPage {
            pixels: pixels.oriented(axes).on_page(place, self.page),
            dpi,
            rendered: false,
        }))
    }

    /// The resolution to render the page at: that of its larger images, else [`RENDER_DPI`].
    fn render_dpi(&self) -> u32 {
        let best = self
            .images
            .iter()
            .filter(|i| i.coverage >= 0.1)
            .map(|i| {
                let [a, b, c, d, _, _] = i.transform.as_coeffs();
                (72.0 / a.hypot(b)).min(72.0 / c.hypot(d))
            })
            .filter(|d| d.is_finite())
            .fold(None, |m: Option<f64>, d| Some(m.map_or(d, |m| m.max(d))));
        match best {
            Some(dpi) => RENDER_DPIS
                .into_iter()
                .min_by(|&x, &y| {
                    let dx = (dpi / x as f64).ln().abs();
                    let dy = (dpi / y as f64).ln().abs();
                    dx.total_cmp(&dy)
                })
                .unwrap_or(RENDER_DPI),
            None => RENDER_DPI,
        }
    }

    fn coverage(&self, transform: &Affine, size: (u32, u32)) -> f64 {
        let r = transform.transform_rect_bbox(Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64));
        let area = self.page.area();
        if area <= 0.0 {
            return 0.0;
        }
        r.intersect(self.page).area().max(0.0) / area
    }

    /// Whether what is painted within `bounds` shows through the clips in force: in points of
    /// the page that are inside all of them, at a grid across the area.
    fn shows(&self, bounds: Rect) -> bool {
        let mut r = bounds.inflate(0.5, 0.5).intersect(self.page);
        for c in &self.clips {
            r = r.intersect(c.bounds);
        }
        if r.width() <= 0.0 || r.height() <= 0.0 {
            return false;
        }
        const N: usize = 8;
        let at = |i: usize, from: f64, extent: f64| from + (i as f64 + 0.5) * extent / N as f64;
        (0..N).any(|i| {
            (0..N).any(|j| {
                let p = Point::new(at(i, r.x0, r.width()), at(j, r.y0, r.height()));
                self.clips.iter().all(|c| c.contains(p))
            })
        })
    }

    /// Text or a drawing within `bounds`, if it shows.
    fn mark(&mut self, bounds: Rect) {
        if !self.shows(bounds) {
            return;
        }
        if self.images.is_empty() {
            self.under.push(bounds);
        } else {
            self.other = true;
        }
    }
}

/// A resolution measured on a page, whose size in points is often rounded: the usual
/// scanning resolution it is within 1% of, else itself.
fn snap(dpi: f64) -> u32 {
    const USUAL: [u32; 11] = [72, 75, 96, 100, 150, 200, 240, 300, 400, 600, 1200];
    USUAL
        .into_iter()
        .find(|&u| (dpi / u as f64 - 1.0).abs() < 0.01)
        .unwrap_or(dpi.round() as u32)
}

/// A solid color that does not show on white paper.
fn is_white(paint: &Paint<'_>) -> bool {
    match paint {
        Paint::Color(c) => {
            let [r, g, b, a] = c.to_rgba().to_rgba8();
            a == 0 || (r >= 250 && g >= 250 && b >= 250)
        }
        Paint::Pattern(_) => false,
    }
}

impl<'a> Device<'a> for Survey {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        let background = self.images.is_empty() && is_white(&props.paint);
        if !matches!(mode, DrawMode::Invisible) && !background {
            self.mark(props.transform.transform_rect_bbox(path.bounding_box()));
        }
    }

    fn push_clip_path(&mut self, clip: &ClipPath) {
        self.clips.push(Clip {
            path: clip.path.clone(),
            fill: clip.fill,
            bounds: clip.path.bounding_box(),
        });
    }

    fn push_transparency_group(
        &mut self,
        _: f32,
        _: Option<SoftMask<'a>>,
        _: BlendMode,
        _: bool,
        _: bool,
    ) {
    }

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        // The text of OCR is invisible over the scan, or visible under it.
        if matches!(mode, DrawMode::Invisible) {
            return;
        }
        // Where the glyphs start: enough to tell whether an image hides them.
        let mut origins = run
            .glyphs()
            .iter()
            .map(|g| (props.transform * g.transform()) * Point::ZERO);
        if let Some(first) = origins.next() {
            let bounds = origins.fold(Rect::from_points(first, first), |r, p| r.union_pt(p));
            self.mark(bounds);
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        let checked = match &image {
            Image::Raster(r) => limits::check_image(r.stream()),
            Image::Stencil(s) => limits::check_image(s.stream()),
        };
        let fits = checked.is_ok();
        if let Err(e) = checked {
            self.too_large.get_or_insert(e);
        }
        let size = (image.width(), image.height());
        let bounds =
            props
                .transform
                .transform_rect_bbox(Rect::new(0.0, 0.0, size.0 as f64, size.1 as f64));
        if !self.shows(bounds) {
            return;
        }
        let coverage = self.coverage(&props.transform, size);
        let mut opaque = false;
        if fits && self.images.is_empty() && !self.other && coverage >= SCAN_COVERAGE {
            let decoded = decode(&image);
            self.undecodable = decoded.is_none();
            if let Some((pixels, solid)) = decoded {
                self.first = Some(pixels);
                opaque = solid && props.soft_mask.is_none();
            }
        }
        // An opaque image at right angles hides what was drawn under it.
        if opaque && Axes::of(&props.transform).is_some() {
            let area = bounds.inflate(0.5, 0.5);
            self.under.retain(|r| !contains(area, *r));
        }
        self.images.push(Drawn {
            transform: props.transform,
            size,
            coverage,
        });
    }

    fn pop_clip(&mut self) {
        self.clips.pop();
    }

    fn pop_transparency_group(&mut self) {}
}

fn contains(outer: Rect, inner: Rect) -> bool {
    outer.x0 <= inner.x0 && outer.y0 <= inner.y0 && inner.x1 <= outer.x1 && inner.y1 <= outer.y1
}

/// The pixels of an image at the size it is stored, without a mask, and whether it is opaque.
fn decode(image: &Image<'_, '_>) -> Option<(Pixels, bool)> {
    let mut out = None;
    match image {
        Image::Raster(r) => r.with_rgba(
            |data, alpha| {
                let pixels = match data {
                    ImageData::Luma(l) => {
                        Pixels::Gray(GrayImage::from_raw(l.width, l.height, l.data))
                    }
                    ImageData::Rgb(c) => Pixels::Rgb(RgbImage::from_raw(c.width, c.height, c.data)),
                };
                out = Some((pixels, alpha.is_none()));
            },
            None,
        ),
        // A mask painted with a color (black, for a scan stored this way) on white paper.
        Image::Stencil(s) => s.with_stencil(
            |mask, paint| {
                let [r, g, b, _] = match paint {
                    Paint::Color(c) => c.to_rgba().to_rgba8(),
                    Paint::Pattern(_) => [0, 0, 0, 255],
                };
                let over = |ink: u8, m: u8| {
                    let (ink, m) = (ink as u32, m as u32);
                    ((ink * m + 255 * (255 - m) + 127) / 255) as u8
                };
                let pixels = if r == g && g == b {
                    let data = mask.data.iter().map(|&m| over(r, m)).collect();
                    Pixels::Gray(GrayImage::from_raw(mask.width, mask.height, data))
                } else {
                    let data = mask
                        .data
                        .iter()
                        .flat_map(|&m| [over(r, m), over(g, m), over(b, m)])
                        .collect();
                    Pixels::Rgb(RgbImage::from_raw(mask.width, mask.height, data))
                };
                // Only the ink is painted: what lies under shows between.
                out = Some((pixels, false));
            },
            None,
        ),
    }
    out
}

// ---- turning an image upright ---------------------------------------------------------------

/// Where the columns and rows of an image go on the page: unit steps of the output image per
/// step right (`x`) and down (`y`) in the image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Axes {
    x: (i32, i32),
    y: (i32, i32),
}

impl Axes {
    const UPRIGHT: Axes = Axes {
        x: (1, 0),
        y: (0, 1),
    };

    /// The axes of an image drawn with `t` (from its pixels to the page as shown), rounded to
    /// quarter turns; `None` when they are not at right angles.
    fn of(t: &Affine) -> Option<Self> {
        let [a, b, c, d, _, _] = t.as_coeffs();
        let axis = |u: f64, v: f64| {
            if u.abs() >= v.abs() {
                (u.signum() as i32, 0)
            } else {
                (0, v.signum() as i32)
            }
        };
        let (x, y) = (axis(a, b), axis(c, d));
        (x.0 * y.0 + x.1 * y.1 == 0).then_some(Self { x, y })
    }

    /// The columns of the image run down the page.
    fn turned(&self) -> bool {
        self.x.0 == 0
    }
}

impl Pixels {
    /// The part of the image that is on the page. `place` is where it is drawn, upright.
    fn on_page(self, place: Rect, page: Rect) -> Pixels {
        let (w, h) = self.size();
        let (x0, x1) = on_page(place.x0, place.x1, page.width(), w);
        let (y0, y1) = on_page(place.y0, place.y1, page.height(), h);
        if (x0, y0, x1, y1) == (0, 0, w, h) {
            return self;
        }
        let part = [x0, y0, x1 - x0, y1 - y0].map(|v| v as i32);
        let part = scantailor_imageproc::Rect::new(part[0], part[1], part[2], part[3]);
        match self {
            Pixels::Gray(g) => Pixels::Gray(g.crop(part, 255)),
            Pixels::Rgb(c) => Pixels::Rgb(c.crop(part)),
        }
    }

    /// The image turned by `turns` quarter turns clockwise.
    pub(crate) fn turned(self, turns: u32) -> Pixels {
        self.oriented(match turns % 4 {
            0 => Axes::UPRIGHT,
            1 => Axes {
                x: (0, 1),
                y: (-1, 0),
            },
            2 => Axes {
                x: (-1, 0),
                y: (0, -1),
            },
            _ => Axes {
                x: (0, -1),
                y: (1, 0),
            },
        })
    }

    /// The image as the page shows it.
    fn oriented(self, axes: Axes) -> Pixels {
        if axes == Axes::UPRIGHT {
            return self;
        }
        let (w, h) = self.size();
        match self {
            Pixels::Gray(g) => {
                let (data, ow, oh) = orient::<1>(g.data(), w, h, axes);
                Pixels::Gray(GrayImage::from_raw(ow, oh, data))
            }
            Pixels::Rgb(c) => {
                let (data, ow, oh) = orient::<3>(c.data(), w, h, axes);
                Pixels::Rgb(RgbImage::from_raw(ow, oh, data))
            }
        }
    }
}

/// The pixels of a row or column of `n`, drawn from `start` to `end`, that are on the page, from
/// 0 to `side`: the first of them, and the one after the last.
fn on_page(start: f64, end: f64, side: f64, n: u32) -> (u32, u32) {
    // The size of a page is often rounded: what it leaves out of its image for that is less than
    // this part of it.
    const ROUNDING: f64 = 0.005;
    let part = |p: f64| (p - start) / (end - start);
    let pixel = |part: f64| (part * n as f64).round() as u32;
    let (from, to) = (part(0.0), part(side));
    let first = if from > ROUNDING { pixel(from) } else { 0 };
    let last = if to < 1.0 - ROUNDING { pixel(to) } else { n };
    let first = first.min(n - 1);
    (first, last.clamp(first + 1, n))
}

/// Moves the pixels of a `w x h` image of `C` bytes per pixel along `axes`.
fn orient<const C: usize>(data: &[u8], w: u32, h: u32, axes: Axes) -> (Vec<u8>, u32, u32) {
    let (w, h) = (w as usize, h as usize);
    let (ow, oh) = if axes.turned() { (h, w) } else { (w, h) };
    // The output position of pixel (0, 0), then the steps per pixel right and per row down.
    let start = |step_x: i32, step_y: i32, extent_x: usize, extent_y: usize| -> i64 {
        let mut s = 0;
        if step_x < 0 {
            s += extent_x as i64 - 1;
        }
        if step_y < 0 {
            s += extent_y as i64 - 1;
        }
        s
    };
    let ox0 = start(axes.x.0, axes.y.0, w, h);
    let oy0 = start(axes.x.1, axes.y.1, w, h);
    let mut out = vec![0u8; ow * oh * C];
    for y in 0..h {
        let row = &data[y * w * C..(y + 1) * w * C];
        let oy_row = oy0 + axes.y.1 as i64 * y as i64;
        let ox_row = ox0 + axes.y.0 as i64 * y as i64;
        for (x, px) in row.as_chunks::<C>().0.iter().enumerate() {
            let ox = (ox_row + axes.x.0 as i64 * x as i64) as usize;
            let oy = (oy_row + axes.x.1 as i64 * x as i64) as usize;
            let i = (oy * ow + ox) * C;
            out[i..i + C].copy_from_slice(px);
        }
    }
    (out, ow as u32, oh as u32)
}

// ---- rendering ------------------------------------------------------------------------------

fn render(page: &Page<'_>, dpi: u32) -> Result<PdfPage> {
    let (w, h) = page.render_dimensions();
    let longest = w.max(h).max(1.0) as f64;
    let dpi = dpi.min((MAX_RENDER_SIDE * 72.0 / longest).floor().max(1.0) as u32);
    let pixels = |side: f32| (side as f64 * dpi as f64 / 72.0).round().max(1.0);
    // The pixels with their opacity, and the colors alone.
    memory::check_image(pixels(w) as u64, pixels(h) as u64, 4, 4 + 3)?;
    // The size in pixels rounded, not cut by the error of f32: 216 pt at 300 DPI is 900 pixels,
    // not 899.
    let scale = |side: f32| ((pixels(side) + 0.01) / side.max(1e-3) as f64) as f32;
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &settings(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale(w),
            y_scale: scale(h),
            bg_color: WHITE,
        },
    );
    let (pw, ph) = (pixmap.width() as u32, pixmap.height() as u32);
    // On an opaque white background, the premultiplied colors are the colors.
    let data = pixmap
        .data_as_u8_slice()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    Ok(PdfPage {
        pixels: Pixels::Rgb(RgbImage::from_raw(pw, ph, data)),
        dpi: Dpi::square(dpi),
        rendered: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::testing::*;

    fn write(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("st-pdf-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// A gray test pattern: every pixel a different value along both axes.
    fn pattern(w: u32, h: u32) -> Vec<u8> {
        (0..h)
            .flat_map(|y| (0..w).map(move |x| ((x * 7 + y * 31) % 251) as u8))
            .collect()
    }

    fn gray(p: &PdfPage) -> &GrayImage {
        match &p.pixels {
            Pixels::Gray(g) => g,
            Pixels::Rgb(_) => panic!("expected a gray page"),
        }
    }

    fn flate(data: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    /// An image at 8.5 x 11 inches: its resolution follows from its size in pixels.
    #[test]
    fn scanned_page_keeps_its_pixels_and_resolution() {
        let (w, h) = (85, 110);
        let size = (8.5 * 72.0, 11.0 * 72.0);
        let data = pattern(w, h);
        let bytes = pdf(&[TestPage {
            size,
            rotate: 0,
            images: vec![TestImage {
                width: w,
                height: h,
                color_space: "/DeviceGray",
                bits: 8,
                filter: Some("/FlateDecode"),
                decode_parms: None,
                extra: "",
                data: flate(&data),
            }],
            content: full_page(size),
        }]);
        let path = write("flate.pdf", &bytes);
        assert_eq!(page_count(&path).unwrap(), 1);
        let page = load_page(&path, 1).unwrap();
        assert!(!page.rendered);
        assert_eq!(page.dpi, Dpi::square(10));
        assert_eq!(gray(&page).data(), &data[..]);
        assert!(load_page(&path, 2).is_err());
    }

    /// A page that shows only some of its scan is that part of it, and one whose size is rounded
    /// is all of it.
    #[test]
    fn the_part_of_a_scan_that_the_page_shows() {
        let (w, h) = (200u32, 100u32);
        // 72 DPI: a point is a pixel.
        let size = (w as f64, h as f64);
        let data = pattern(w, h);
        let page = |rotate| TestPage {
            size,
            rotate,
            images: vec![TestImage {
                width: w,
                height: h,
                color_space: "/DeviceGray",
                bits: 8,
                filter: Some("/FlateDecode"),
                decode_parms: None,
                extra: "",
                data: flate(&data),
            }],
            content: full_page(size),
        };
        let part = |x: u32, y: u32, w1: u32, h1: u32| -> Vec<u8> {
            let row = |y: u32| (y * w + x) as usize..(y * w + x + w1) as usize;
            (y..y + h1).flat_map(|y| data[row(y)].to_vec()).collect()
        };
        let load = |name: &str, rotate, crop: [f64; 4]| {
            let path = write(name, &pdf_with_crop_box(&[page(rotate)], crop));
            let page = load_page(&path, 1).unwrap();
            assert!(!page.rendered);
            assert_eq!(page.dpi, Dpi::square(72));
            (gray(&page).size(), gray(&page).data().to_vec())
        };
        // The right half of a spread. The points of a PDF go up from the bottom of the page.
        let half = load("half.pdf", 0, [100.0, 0.0, 200.0, 100.0]);
        assert_eq!(half, ((100, 100), part(100, 0, 100, 100)));
        // The edges off: 10 points on the left, 20 above, 30 on the right and 5 below.
        let trimmed = load("trimmed.pdf", 0, [10.0, 5.0, 170.0, 80.0]);
        assert_eq!(trimmed, ((160, 75), part(10, 20, 160, 75)));
        // Turned a quarter clockwise: the left of the scan is the top of the page.
        let turned = load("turned.pdf", 90, [10.0, 0.0, 200.0, 100.0]);
        assert_eq!(turned.0, (100, 190));
        assert_eq!(
            turned.1[..3],
            [99, 98, 97].map(|y| data[(y * w + 10) as usize])
        );
        // A page rounded down to whole points hides nothing.
        let whole = load("rounded.pdf", 0, [0.0, 0.4, 199.6, 100.0]);
        assert_eq!(whole, ((w, h), data.clone()));
    }

    /// A damaged file may give an image any size: its page is an error that says so, and the
    /// other pages load.
    #[test]
    fn images_too_large_for_their_file() {
        let (w, h) = (40u32, 30u32);
        let size = (w as f64 * 72.0 / 100.0, h as f64 * 72.0 / 100.0);
        let page = |width: u32, filter, parms: &str, content: String| TestPage {
            size,
            rotate: 0,
            images: vec![TestImage {
                width,
                height: h,
                color_space: "/DeviceGray",
                bits: 1,
                filter: Some(filter),
                decode_parms: Some(parms.into()),
                extra: "",
                data: flate(&[0; 5 * 30]),
            }],
            content,
        };
        let fax = |columns: u32, content| {
            let parms = format!("<< /K -1 /Columns {columns} /Rows {h} >>");
            page(w, "/CCITTFaxDecode", &parms, content)
        };
        let small = String::from("q 9 0 0 9 0 0 cm /Im0 Do Q");
        let pages = [
            // The scan of a page, a small image of a page that is rendered, and an image wider
            // than any; then a page like the first one, not damaged.
            fax(999_990_720, full_page(size)),
            fax(999_990_720, small.clone()),
            page(4_000_000_000, "/FlateDecode", "<< >>", small),
            page(w, "/FlateDecode", "<< >>", full_page(size)),
        ];
        let path = write("huge.pdf", &pdf(&pages));
        let error = |page| format!("{:#}", load_page(&path, page).err().unwrap());
        for (page, what) in [
            (1, "999990720x30 pixels is too large (30.0 GB)"),
            (2, "999990720x30 pixels is too large (30.0 GB)"),
            (3, "4000000000x30 pixels is too large (120.0 GB)"),
        ] {
            let e = error(page);
            assert!(
                e.contains(what) && e.contains(&format!("page {page} of")),
                "{e}"
            );
        }
        assert_eq!(gray(&load_page(&path, 4).unwrap()).size(), (w, h));

        // A page of 20 km, drawn at one pixel per point at least.
        let mut page = page(w, "/FlateDecode", "<< >>", "0 0 9 9 re f".into());
        page.images.clear();
        page.size = (56_000_000.0, 56_000_000.0);
        let path = write("huge_page.pdf", &pdf(&[page]));
        let e = format!("{:#}", load_page(&path, 1).err().unwrap());
        assert!(e.contains("pixels is too large"), "{e}");
    }

    /// A JPEG is decoded as it is; a page turned by `/Rotate` turns its image.
    #[test]
    fn jpeg_and_rotation() {
        let (w, h) = (64, 48);
        let rgb: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 256) as u8, 40, 200])
            .collect();
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        let size = (w as f64 * 72.0 / 200.0, h as f64 * 72.0 / 200.0);
        let page = |rotate| TestPage {
            size,
            rotate,
            images: vec![TestImage {
                width: w,
                height: h,
                color_space: "/DeviceRGB",
                bits: 8,
                filter: Some("/DCTDecode"),
                decode_parms: None,
                extra: "",
                data: jpeg.clone(),
            }],
            content: full_page(size),
        };
        let path = write("jpeg.pdf", &pdf(&[page(0), page(90)]));
        assert_eq!(page_count(&path).unwrap(), 2);
        let upright = load_page(&path, 1).unwrap();
        let Pixels::Rgb(a) = &upright.pixels else {
            panic!("expected color")
        };
        assert_eq!((a.width(), a.height()), (w, h));
        assert_eq!(upright.dpi, Dpi::square(200));
        let turned = load_page(&path, 2).unwrap();
        let Pixels::Rgb(b) = &turned.pixels else {
            panic!("expected color")
        };
        assert_eq!((b.width(), b.height()), (h, w));
        // Turned a quarter clockwise: the first row of the image is the last column.
        let px = |img: &RgbImage, x: u32, y: u32| {
            let i = ((y * img.width() + x) * 3) as usize;
            img.data()[i..i + 3].to_vec()
        };
        assert_eq!(px(a, 5, 0), px(b, h - 1, 5));
        assert_eq!(px(a, 0, 7), px(b, h - 1 - 7, 0));
    }

    /// A CCITT G4 bilevel image (the usual black-and-white scan), and one drawn flipped.
    #[test]
    fn ccitt_g4_and_flipped_drawing() {
        use fax::{Color, VecWriter, encoder::Encoder};
        let (w, h) = (40u32, 30u32);
        let black = |x: u32, y: u32| (x / 4 + y / 3).is_multiple_of(2) || x == 1;
        let mut enc = Encoder::new(VecWriter::new());
        for y in 0..h {
            let line = (0..w).map(|x| {
                if black(x, y) {
                    Color::Black
                } else {
                    Color::White
                }
            });
            enc.encode_line(line, w as u16).unwrap();
        }
        let g4 = enc.finish().unwrap().finish();
        let size = (w as f64 * 72.0 / 300.0, h as f64 * 72.0 / 300.0);
        let img = || TestImage {
            width: w,
            height: h,
            color_space: "/DeviceGray",
            bits: 1,
            filter: Some("/CCITTFaxDecode"),
            decode_parms: Some(format!("<< /K -1 /Columns {w} /Rows {h} >>")),
            extra: "",
            data: g4.clone(),
        };
        let flipped = format!("q -{} 0 0 {} {} 0 cm /Im0 Do Q", size.0, size.1, size.0);
        let path = write(
            "g4.pdf",
            &pdf(&[
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: full_page(size),
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: flipped,
                },
            ]),
        );
        let page = load_page(&path, 1).unwrap();
        assert!(!page.rendered);
        assert_eq!(page.dpi, Dpi::square(300));
        let g = gray(&page);
        for y in 0..h {
            for x in 0..w {
                let v = g.data()[(y * w + x) as usize];
                assert_eq!(v, if black(x, y) { 0 } else { 255 }, "({x}, {y})");
            }
        }
        let mirrored = load_page(&path, 2).unwrap();
        let m = gray(&mirrored);
        for y in 0..h {
            for x in 0..w {
                assert_eq!(
                    m.data()[(y * w + x) as usize],
                    g.data()[(y * w + w - 1 - x) as usize]
                );
            }
        }
    }

    /// The invisible text of OCR over a scan leaves it a scan; visible text, or a second image,
    /// make the page rendered, at the resolution of its images.
    #[test]
    fn text_and_several_images_are_rendered() {
        let (w, h) = (50, 50);
        let size = (w as f64 * 72.0 / 150.0, h as f64 * 72.0 / 150.0);
        let img = || TestImage {
            width: w,
            height: h,
            color_space: "/DeviceGray",
            bits: 8,
            filter: None,
            decode_parms: None,
            extra: "",
            data: vec![128; (w * h) as usize],
        };
        let full = full_page(size);
        let text = |mode: u32| format!("{full} BT {mode} Tr /F1 12 Tf 2 2 Td (Hello) Tj ET");
        let background = format!("1 1 1 rg 0 0 {} {} re f {full}", size.0, size.1);
        // FineReader's "text under the page image".
        let under = format!("BT /F1 12 Tf 2 2 Td (Hello) Tj ET {full}");
        // Text beside an image that does not cover the whole page.
        let (pw, ph) = (size.0 * 0.9, size.1 * 0.9);
        let beside = format!(
            "BT /F1 2 Tf {} {} Td (x) Tj ET q {pw} 0 0 {ph} 0 0 cm /Im0 Do Q",
            size.0 * 0.95,
            size.1 * 0.95
        );
        let path = write(
            "mixed.pdf",
            &pdf(&[
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: text(3),
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: text(0),
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img(), img()],
                    content: format!("{full} q 10 0 0 10 0 0 cm /Im1 Do Q"),
                },
                TestPage {
                    size: (200.0, 100.0),
                    rotate: 0,
                    images: vec![],
                    content: "BT /F1 24 Tf 10 40 Td (Text) Tj ET".into(),
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: background,
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: under,
                },
                TestPage {
                    size,
                    rotate: 0,
                    images: vec![img()],
                    content: beside,
                },
            ]),
        );
        let ocr = load_page(&path, 1).unwrap();
        assert!(!ocr.rendered);
        assert_eq!(ocr.dpi, Dpi::square(150));
        let visible = load_page(&path, 2).unwrap();
        assert!(visible.rendered);
        assert_eq!(visible.dpi, Dpi::square(150));
        let (vw, vh) = visible.pixels.size();
        assert!(vw.abs_diff(w) <= 1 && vh.abs_diff(h) <= 1, "{vw}x{vh}");
        assert!(load_page(&path, 3).unwrap().rendered);
        let text = load_page(&path, 4).unwrap();
        assert!(text.rendered);
        assert_eq!(text.dpi, Dpi::square(RENDER_DPI));
        let (tw, th) = text.pixels.size();
        assert!(tw.abs_diff(200 * RENDER_DPI / 72) <= 1, "{tw}");
        assert!(th.abs_diff(100 * RENDER_DPI / 72) <= 1, "{th}");
        let Pixels::Rgb(t) = &text.pixels else {
            panic!("a rendered page is RGB")
        };
        assert!(t.data().iter().any(|&v| v < 100), "the text shows");
        assert!(!load_page(&path, 5).unwrap().rendered, "a white background");
        let under = load_page(&path, 6).unwrap();
        assert!(!under.rendered, "text under the scan");
        assert_eq!(under.dpi, Dpi::square(150));
        assert!(
            load_page(&path, 7).unwrap().rendered,
            "text beside the image"
        );

        // Why the pages are rendered, as the log says.
        let pdf = open(&path).unwrap();
        let why = |n: usize| survey(&pdf.pages()[n - 1]).into_scan().unwrap().err();
        assert_eq!(why(1), None);
        assert_eq!(why(2).as_deref(), Some("text or drawings after the image"));
        assert_eq!(why(3).as_deref(), Some("2 images"));
        assert_eq!(why(4).as_deref(), Some("no image"));
        assert_eq!(
            why(7).as_deref(),
            Some("text or drawings that the image does not hide")
        );
    }

    /// What Adobe Acrobat's Paper Capture writes over a scan: the rules and pictures it found,
    /// under an empty clip (two equal rectangles, even-odd), and the text, invisible. None of
    /// it shows, and the page is its scan; and so is a page with a stamp put on it in a viewer.
    #[test]
    fn what_does_not_show_leaves_a_page_its_scan() {
        let (w, h) = (30, 20);
        let size = (w as f64 * 72.0 / 300.0, h as f64 * 72.0 / 300.0);
        let data = pattern(w, h);
        let img = |w: u32, h: u32, data: Vec<u8>| TestImage {
            width: w,
            height: h,
            color_space: "/DeviceGray",
            bits: 8,
            filter: None,
            decode_parms: None,
            extra: "",
            data,
        };
        let (pw, ph) = size;
        let empty_clip = format!("0 0 {pw} {ph} re 0 0 {pw} {ph} re W* n");
        let hidden = format!(
            "{} 1 1 cm q {empty_clip} 0.5 w 1 1 m {} 1 l S q 2 0 0 2 1 1 cm /Im1 Do Q Q \
             BT 3 Tr /F1 4 Tf 1 3 Td (Searchable) Tj ET",
            full_page(size),
            pw - 2.0
        );
        let page = |content: String, images| TestPage {
            size,
            rotate: 0,
            images,
            content,
        };
        let path = write(
            "hidden.pdf",
            &pdf(&[
                page(hidden, vec![img(w, h, data.clone()), img(1, 1, vec![0])]),
                // The same drawings, in a clip that shows them.
                page(
                    format!(
                        "{} q 0 0 {pw} {ph} re W n 0.5 w 1 1 m {} 1 l S Q",
                        full_page(size),
                        pw - 2.0
                    ),
                    vec![img(w, h, data.clone())],
                ),
            ]),
        );
        let scan = load_page(&path, 1).unwrap();
        assert!(!scan.rendered);
        assert_eq!(scan.dpi, Dpi::square(300));
        assert_eq!(gray(&scan).data(), &data[..]);
        assert!(load_page(&path, 2).unwrap().rendered, "a rule that shows");

        let stamped = write(
            "stamped.pdf",
            &pdf_with_stamp(
                &[page(full_page(size), vec![img(w, h, data.clone())])],
                "0 g 1 1 4 4 re f",
            ),
        );
        let scan = load_page(&stamped, 1).unwrap();
        assert!(!scan.rendered, "a stamp");
        assert_eq!(gray(&scan).data(), &data[..]);
    }

    /// A page rendered leaves its annotations out too.
    #[test]
    fn rendered_pages_leave_out_their_stamps() {
        let path = write(
            "stamped_text.pdf",
            &pdf_with_stamp(
                &[TestPage {
                    size: (72.0, 72.0),
                    rotate: 0,
                    images: vec![],
                    content: "BT /F1 10 Tf 2 60 Td (Text) Tj ET".into(),
                }],
                "0 g 0 0 72 30 re f",
            ),
        );
        let page = load_page(&path, 1).unwrap();
        assert!(page.rendered);
        let Pixels::Rgb(img) = &page.pixels else {
            panic!("a rendered page is RGB")
        };
        let (w, h) = (img.width() as usize, img.height() as usize);
        // The stamp would cover the lower part of the page: it is white.
        let low = &img.data()[(h - h / 4) * w * 3..];
        assert!(low.iter().all(|&v| v == 255));
        assert!(img.data().iter().any(|&v| v < 100), "the text shows");
    }

    #[test]
    fn measured_resolutions_snap_to_usual_ones() {
        assert_eq!(snap(600.9), 600);
        assert_eq!(snap(597.0), 600);
        assert_eq!(snap(299.5), 300);
        assert_eq!(snap(72.4), 72);
        assert_eq!(snap(250.0), 250);
        assert_eq!(snap(612.0), 612);
    }

    #[test]
    fn not_a_pdf() {
        let path = write("not.pdf", b"%PDF-1.4 nothing here");
        assert!(page_count(&path).is_err());
    }

    #[test]
    fn axes() {
        let id = Axes::of(&Affine::new([1.0, 0.0, 0.0, 1.0, 0.0, 0.0])).unwrap();
        assert!(!id.turned());
        let quarter = Axes::of(&Affine::new([0.0, 1.0, -1.0, 0.0, 0.0, 0.0])).unwrap();
        assert!(quarter.turned());
        assert_eq!(Axes::of(&Affine::new([1.0, 0.0, 1.0, 0.1, 0.0, 0.0])), None);
        // 2 x 3 image: 1 2 / 3 4 / 5 6, turned a quarter clockwise: 5 3 1 / 6 4 2.
        let data = [1, 2, 3, 4, 5, 6];
        let (out, w, h) = orient::<1>(&data, 2, 3, quarter);
        assert_eq!((w, h), (3, 2));
        assert_eq!(out, vec![5, 3, 1, 6, 4, 2]);
    }
}

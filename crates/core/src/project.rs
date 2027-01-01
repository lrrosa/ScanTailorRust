//! A batch: input images, global options, per-image and per-page overrides, and the cached
//! results of the analysis stages (orientation, split, deskew, content). Serializable as JSON:
//! it is the project file of the CLI and the state of the MCP server.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use rayon::prelude::*;
use scantailor_imageproc::binarize::otsu_threshold_of;
use scantailor_imageproc::filters;
use scantailor_imageproc::scale::scale_to_gray;
use scantailor_imageproc::transform::rotate_orthogonal_gray;
use scantailor_imageproc::{Affine2, GrayImage, PointF, RectF};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::accel::Accelerator;
use crate::finereader;
use crate::geometry::{ImageGeometry, PageFrame, map_points, px_to_mm};
use crate::guard::guard;
use crate::io::{self, Dpi, InputImage, OutputImage, SourceImage};
use crate::memory;
use crate::ocr::tesseract::split_languages;
use crate::ocr::{OcrArea, OcrSettings, Recognizer, TesseractOcr};
use crate::params::{
    ColorMode, DEFAULT_DEPTH_PERCEPTION, DEFAULT_TEXT_COLORS, Despeckling, DewarpCurves,
    DewarpMode, FULL_BOX_SENSITIVITY, HAlign, LayoutType, Margins, Mode, Orientation,
    OutputOptions, PictureShape, PictureZoneKind, ProcessingOptions, TextColor, ThresholdSettings,
    VAlign,
};
use crate::pdf::write::{
    LIKELY_NOISE, PdfReport, PdfSkipped, PdfSource, PdfStep, SkipCause, write_pdf,
};
use crate::stages::color::PageColors;
use crate::stages::dewarp::DewarpJob;
use crate::stages::output::{BwArea, PaletteJob, PictureJob, RenderJob};
use crate::stages::split::{CutLine, SplitLayout, SubPage};
use crate::stages::{content, deskew, layout, orientation, output, split};

/// The version of the project files this program writes; it reads the ones up to it. 2: settings
/// that version 1 does not know (the original alignment, fill zones, pages marked blank, content
/// padding, the record of the files written), which a program of version 1 would drop on saving.
/// 3: images that are pages of a multi-page TIFF or of a PDF ([`ProjectImage::page`]), which a
/// program of version 2 would all take for the first page, and the pages of FineReader projects,
/// named by their number in the document ([`ProjectImage::label`]). 4: settings of a page that
/// version 3 does not know ([`PageOverrides::full_page`], [`PageOverrides::match_layout`],
/// [`PageOverrides::normalize_illumination`]). 5: output filters that are on
/// ([`crate::params::OutputOptions::filters`]). 6: dewarping
/// ([`crate::params::OutputOptions::dewarping`], [`PageOverrides::dewarping`]). 7: picture zones
/// ([`PageOverrides::picture_zones`]) and the options of the pictures of mixed pages. 8: colored
/// text and posterizing ([`crate::params::OutputOptions::text_color`],
/// [`crate::params::OutputOptions::posterize`]). 9: the automatic alignments and margins
/// ([`crate::params::LayoutOptions::auto_margins`]). 10: the marginal and the manual dewarping,
/// with the curves of a page ([`PageOverrides::dewarp_curves`]), and evening out the widths of
/// the letters ([`crate::params::OutputOptions::even_letter_widths`]). 11: the morphology of
/// the text ([`crate::params::OutputOptions::morphology`]). 12: the sensitivity of the boxes of
/// pictures ([`crate::params::OutputOptions::picture_box_sensitivity`]). 13: the split at
/// vertical lines ([`crate::params::ProcessingOptions::split_detection`]). 14: the languages of a
/// page and the areas OCR does not read ([`PageOverrides::ocr_languages`],
/// [`PageOverrides::ocr_ignore_zones`]). 15: the automatic adjustment of the threshold
/// ([`crate::params::ThresholdSettings::auto`]), the despeckling of a page and the areas with
/// a threshold or a despeckling of their own ([`PageOverrides::despeckle`],
/// [`PageOverrides::bw_zones`]), text that OCR reads turned ([`PageOverrides::ocr_rotation`],
/// [`PageOverrides::ocr_zones`]) or leaves out (drawings, unsure words), and the title, the
/// author and the language of the PDF ([`crate::pdf::write::PdfOptions`]). A project is
/// written as the lowest version that holds what it has ([`Project::file_version`]), which older
/// programs still read.
pub const PROJECT_VERSION: u32 = 15;

/// The error of [`Project::load`] for a file saved by a newer version of the program, in a format
/// this one cannot read: its own type, so that the GUI can say it in the user's language.
#[derive(Debug)]
pub struct NewerProjectVersion {
    pub path: PathBuf,
    /// The version of the file; this program reads up to [`PROJECT_VERSION`].
    pub version: u32,
}

impl fmt::Display for NewerProjectVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} was saved by a newer version of the program (project version {}; this one reads \
             up to {PROJECT_VERSION})",
            self.path.display(),
            self.version
        )
    }
}

impl std::error::Error for NewerProjectVersion {}

/// Resolution of the image the split and deskew stages analyze (`to300DpiBinary`).
pub const ANALYSIS_DPI: u32 = 300;

/// A logical page: an image and a side. Written `3` (single page), `3L` or `3R`, with 0-based
/// image indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PageId {
    pub image: usize,
    pub sub: SubPage,
}

impl fmt::Display for PageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.image, self.sub.letter())
    }
}

impl FromStr for PageId {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let s = s.trim();
        let digits = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
        let image = s[..digits]
            .parse()
            .map_err(|_| anyhow!("invalid page id {s:?} (expected e.g. 3, 3L or 3R)"))?;
        let sub = SubPage::parse(&s[digits..])
            .ok_or_else(|| anyhow!("invalid page id {s:?} (expected e.g. 3, 3L or 3R)"))?;
        Ok(PageId { image, sub })
    }
}

impl Serialize for PageId {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for PageId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// Settings of one image that replace the global ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpi: Option<Dpi>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<Orientation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<LayoutType>,
    /// Manual page split; replaces the detection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<SplitLayout>,
}

/// Settings of one page that replace the global ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageOverrides {
    /// Deskew rotation, degrees clockwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rotation: Option<f64>,
    /// Content box `[x, y, width, height]` in deskewed page pixels at the work resolution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_box: Option<[f64; 4]>,
    /// The page is blank: it has no content, whatever the detection would find, and it is not
    /// deskewed by a detected angle. Takes precedence over `content_box`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blank: bool,
    /// The whole page is the content, whatever the detection would find. Takes precedence over
    /// `content_box`; `blank` takes precedence over it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub full_page: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub margins: Option<Margins>,
    /// Whether the page gets the size of the largest one among the pages that do
    /// ([`crate::params::LayoutOptions::match_layout`]); `Some(false)` leaves out a sheet of another size,
    /// whose own size then counts for no other page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_layout: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_mode: Option<ColorMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold_adjustment: Option<i32>,
    /// The despeckling of this page ([`crate::params::OutputOptions::despeckle`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub despeckle: Option<Despeckling>,
    /// Areas whose black-and-white text has a threshold or a despeckling of its own, in their
    /// order: the last one counts where they overlap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bw_zones: Vec<BwZone>,
    /// Even out the illumination of this color or grayscale page, or not
    /// ([`crate::params::OutputOptions::normalize_illumination`]); turned on here, it whitens the margins of
    /// the page too.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalize_illumination: Option<bool>,
    /// Areas filled with a color in the output, such as stains, punch holes or a library stamp
    /// (the fill zones of the output stage).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fill_zones: Vec<FillZone>,
    /// The dewarping of this page ([`crate::params::OutputOptions::dewarping`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dewarping: Option<DewarpMode>,
    /// The pictures found on this page in the mixed mode
    /// ([`crate::params::OutputOptions::picture_shape`]): `off` once they are made zones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture_shape: Option<PictureShape>,
    /// The curves of this page in the manual dewarping mode, set by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dewarp_curves: Option<DewarpCurves>,
    /// Areas made pictures, or black and white, in the mixed color mode, in their order: the
    /// pictures are added first, then the black and white areas taken away.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub picture_zones: Vec<PictureZone>,
    /// The languages of the text of this page for OCR ([`crate::pdf::write::PdfOptions::ocr_languages`]),
    /// Tesseract's names joined with `+`: a cover in another language than the book.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_languages: Option<String>,
    /// Areas whose text OCR does not read, such as logos and handwriting. The output shows them
    /// as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocr_ignore_zones: Vec<OcrIgnoreZone>,
    /// The turn clockwise that makes the text of this page upright, for OCR: a page whose text
    /// lies on its side, as a wide table does. The output is not turned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_rotation: Option<Orientation>,
    /// Areas whose text OCR reads apart from that of the page, each turned in its own way, such
    /// as a drawing whose labels lie on their side. An area can be there twice, for labels that
    /// go two ways.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ocr_zones: Vec<OcrZone>,
    /// Whether OCR leaves out the drawings found on this page
    /// ([`crate::pdf::write::PdfOptions::ocr_skip_drawings`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr_skip_drawings: Option<bool>,
}

impl PageOverrides {
    /// Checks the numbers that their types let through but a page cannot have: a content box of
    /// no size, and margins that are negative or too wide. Zones and curves that make no area
    /// are left out when the page is made.
    pub fn check(&self) -> Result<()> {
        if let Some(r) = self.rotation {
            ensure!(r.is_finite(), "rotation {r} is not a number of degrees");
        }
        if let Some(b) = self.content_box {
            ensure!(
                b.iter().all(|v| v.is_finite()) && b[2] > 0.0 && b[3] > 0.0,
                "content_box is [x, y, width, height] with a positive width and height"
            );
        }
        if let Some(m) = &self.margins {
            m.check("margins")?;
        }
        if let Some(l) = &self.ocr_languages {
            ensure!(
                !split_languages(l).is_empty(),
                "ocr_languages names no language"
            );
        }
        Ok(())
    }

    /// Whether the page has settings of its own for OCR that version 14 knows.
    fn has_ocr_settings(&self) -> bool {
        self.ocr_languages.is_some() || !self.ocr_ignore_zones.is_empty()
    }

    /// Whether it has settings that only version 15 knows.
    fn has_settings_of_15(&self) -> bool {
        self.despeckle.is_some()
            || !self.bw_zones.is_empty()
            || self.ocr_rotation.is_some()
            || !self.ocr_zones.is_empty()
            || self.ocr_skip_drawings.is_some()
    }
}

/// An area of a page whose black-and-white text is made with a threshold or a despeckling of its
/// own: a pencil note the despeckling would eat, a stamp too light for the threshold of the page.
/// What it does not say is as on the rest of the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BwZone {
    /// The corners `[x, y]` of the area in deskewed page pixels at the work resolution (like
    /// `content_box`); at least three.
    pub polygon: Vec<[f64; 2]>,
    /// As [`PageOverrides::threshold_adjustment`]: on the threshold of the whole page, not on one
    /// found in the area. It may take it nearer to the white of the paper than on a whole page,
    /// for what is almost as light.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold_adjustment: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub despeckle: Option<Despeckling>,
}

impl BwZone {
    pub fn points(&self) -> Vec<PointF> {
        self.polygon
            .iter()
            .map(|&[x, y]| PointF::new(x, y))
            .collect()
    }

    /// Whether the polygon has at least three corners, all finite.
    pub fn is_valid(&self) -> bool {
        self.polygon.len() >= 3 && self.polygon.iter().flatten().all(|v| v.is_finite())
    }
}

/// An area of a page whose text OCR does not read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrIgnoreZone {
    /// The corners `[x, y]` of the area in deskewed page pixels at the work resolution (like
    /// `content_box`); at least three.
    pub polygon: Vec<[f64; 2]>,
}

impl OcrIgnoreZone {
    pub fn points(&self) -> Vec<PointF> {
        self.polygon
            .iter()
            .map(|&[x, y]| PointF::new(x, y))
            .collect()
    }

    /// Whether the polygon has at least three corners, all finite.
    pub fn is_valid(&self) -> bool {
        self.polygon.len() >= 3 && self.polygon.iter().flatten().all(|v| v.is_finite())
    }
}

/// An area of a page whose text OCR reads apart from that of the page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OcrZone {
    /// The corners `[x, y]` of the area in deskewed page pixels at the work resolution (like
    /// `content_box`); at least three.
    pub polygon: Vec<[f64; 2]>,
    /// The turn clockwise that makes its text upright.
    #[serde(default, skip_serializing_if = "Orientation::is_none")]
    pub rotation: Orientation,
}

impl OcrZone {
    pub fn points(&self) -> Vec<PointF> {
        self.polygon
            .iter()
            .map(|&[x, y]| PointF::new(x, y))
            .collect()
    }

    /// Whether the polygon has at least three corners, all finite.
    pub fn is_valid(&self) -> bool {
        self.polygon.len() >= 3 && self.polygon.iter().flatten().all(|v| v.is_finite())
    }
}

/// An area of a page filled with a color in the output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FillZone {
    /// The corners `[x, y]` of the area in deskewed page pixels at the work resolution (like
    /// `content_box`); at least three.
    pub polygon: Vec<[f64; 2]>,
    /// The color it is filled with (RGB), white by default.
    #[serde(
        default = "FillZone::white",
        skip_serializing_if = "FillZone::is_white"
    )]
    pub color: [u8; 3],
}

impl FillZone {
    pub const WHITE: [u8; 3] = [255; 3];

    fn white() -> [u8; 3] {
        Self::WHITE
    }

    fn is_white(c: &[u8; 3]) -> bool {
        *c == Self::WHITE
    }

    /// A rectangle `[x, y, width, height]`.
    pub fn rect(r: [f64; 4], color: [u8; 3]) -> Self {
        let [x, y, w, h] = r;
        Self {
            polygon: vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            color,
        }
    }

    /// The corners as points.
    pub fn points(&self) -> Vec<PointF> {
        self.polygon
            .iter()
            .map(|&[x, y]| PointF::new(x, y))
            .collect()
    }

    /// Whether the polygon has at least three corners, all finite.
    pub fn is_valid(&self) -> bool {
        self.polygon.len() >= 3 && self.polygon.iter().flatten().all(|v| v.is_finite())
    }
}

/// An area of a page that the mixed color mode makes a picture, or black and white, whatever it
/// finds there (the picture zones of the output stage).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PictureZone {
    /// The corners `[x, y]` of the area in deskewed page pixels at the work resolution (like
    /// `content_box`); at least three.
    pub polygon: Vec<[f64; 2]>,
    /// A picture by default.
    #[serde(default, skip_serializing_if = "PictureZoneKind::is_picture")]
    pub kind: PictureZoneKind,
}

impl PictureZone {
    /// A rectangle `[x, y, width, height]`.
    pub fn rect(r: [f64; 4], kind: PictureZoneKind) -> Self {
        let [x, y, w, h] = r;
        Self {
            polygon: vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            kind,
        }
    }

    pub fn points(&self) -> Vec<PointF> {
        self.polygon
            .iter()
            .map(|&[x, y]| PointF::new(x, y))
            .collect()
    }

    pub fn is_valid(&self) -> bool {
        self.polygon.len() >= 3 && self.polygon.iter().flatten().all(|v| v.is_finite())
    }
}

/// A manual content box `[x, y, w, h]` clipped to a page of `page_size`; `None` if nothing is
/// left.
fn manual_content_box(b: [f64; 4], page_size: [f64; 2]) -> Option<RectF> {
    let page = RectF::new(0.0, 0.0, page_size[0], page_size[1]);
    Some(RectF::new(b[0], b[1], b[2], b[3]).intersect(&page)).filter(|r| !r.is_empty())
}

/// Applies the manual content of `o` (blank, the whole page, or a content box) to an analyzed
/// page; false if that needs a new analysis: `o` leaves the content to the detection, or the
/// deskew rotation changes with it.
fn apply_manual_content(p: &mut PageAnalysis, o: &PageOverrides) -> bool {
    let content = if o.blank {
        None
    } else if o.full_page {
        Some(RectF::new(0.0, 0.0, p.page_size[0], p.page_size[1]))
    } else if let Some(b) = o.content_box {
        manual_content_box(b, p.page_size)
    } else {
        return false;
    };
    if p.skew
        .is_some_and(|s| s.rotation(content.is_some()) != p.rotation)
    {
        return false;
    }
    p.content_box = content;
    p.content_detected = false;
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkewInfo {
    /// Degrees; positive = the content is rotated clockwise.
    pub angle: f64,
    pub confidence: f64,
    /// The confidence is high enough to apply the angle ([`deskew::is_reliable`]).
    pub reliable: bool,
}

impl SkewInfo {
    /// The deskew rotation for this skew: none when it is not reliable, or when the page has no
    /// content (on a blank page the detection measures the paper's texture and edges).
    pub fn rotation(&self, has_content: bool) -> f64 {
        if self.reliable && has_content {
            -self.angle
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DpiSource {
    File,
    Default,
    /// The file has none, and at the default one the image would be smaller than a page: the
    /// resolution at which it would be a page ([`estimate_dpi`]).
    Estimated,
    Forced,
    Override,
}

/// Where the orientation of an image comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationSource {
    /// The orientation of the settings ([`ProcessingOptions::orientation`]).
    #[default]
    Settings,
    /// Found in the text of the image ([`ProcessingOptions::detect_orientation`]).
    Detected,
    /// Set for the image by hand ([`ImageOverrides::orientation`]).
    Override,
}

/// Below this length (millimeters) the longer side of an image is too short for a page.
const MIN_PAGE_MM: f64 = 90.0;

/// What the error of a page is when the program fails on it.
const INTERNAL_ERROR: &str = "internal error";

/// The resolution at which an image of `size` pixels is a page about 280 mm tall (or a spread
/// of two such pages, when it is wider than tall), rounded to a usual scanning resolution.
pub fn estimate_dpi(size: (u32, u32)) -> Dpi {
    let (w, h) = (size.0 as f64, size.1 as f64);
    let page_height = if w > 1.2 * h { h } else { w.max(h) };
    let dpi = page_height / (280.0 / crate::geometry::MM_PER_INCH);
    let usual = [75u32, 100, 150, 200, 300, 400, 600, 1200];
    let best = usual
        .into_iter()
        .min_by(|&a, &b| {
            let da = (dpi / a as f64).ln().abs();
            let db = (dpi / b as f64).ln().abs();
            da.total_cmp(&db)
        })
        .unwrap_or(300);
    Dpi::square(best)
}

/// Results of the analysis stages for one page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageAnalysis {
    pub sub: SubPage,
    /// Page outline in pixels of the oriented image at the work resolution.
    pub outline: Vec<PointF>,
    /// Detected skew; `None` when the rotation is manual.
    pub skew: Option<SkewInfo>,
    /// Deskew rotation applied, degrees clockwise.
    pub rotation: f64,
    /// Size of the deskewed page, pixels at the work resolution.
    pub page_size: [f64; 2],
    /// Content box in deskewed page pixels; `None` = blank page.
    pub content_box: Option<RectF>,
    /// Whether the content box was detected (rather than set manually or disabled).
    pub content_detected: bool,
    /// The paper in deskewed page pixels, when dark borders (the scanner background) were
    /// found around it (`PageFinder`); otherwise the paper is the whole page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper_box: Option<RectF>,
    /// The frame printed around the page, in deskewed page pixels, when the content box was
    /// detected by one ([`crate::stages::frame`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_box: Option<RectF>,
    /// The adjustment of Otsu's threshold that the letters of the page need not to break, when it
    /// is a light print; 0 for a clear one ([`output::light_print_adjustment`]). The pages take it
    /// with [`crate::params::ThresholdSettings::auto`]. `None` for a blank page, and in the
    /// analyses of older versions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub light_print: Option<i32>,
}

impl PageAnalysis {
    /// Whether the page is rotated by the detected skew: it is reliable and the page has
    /// content.
    pub fn skew_applied(&self) -> bool {
        self.skew.is_some_and(|s| s.reliable) && self.content_box.is_some()
    }

    fn frame(&self) -> PageFrame {
        PageFrame {
            outline: self.outline.clone(),
            rotation: self.rotation,
        }
    }

    /// Checks that the page lies in an image of `work` pixels at the work resolution, and its
    /// boxes in the page.
    fn check(&self, work: (u32, u32)) -> Result<()> {
        /// What the rounding of the numbers may add, pixels.
        const SLACK: f64 = 1.0;
        let lies_in = |r: &RectF, (w, h): (f64, f64)| {
            r.w >= 0.0
                && r.h >= 0.0
                && r.x >= -SLACK
                && r.y >= -SLACK
                && r.right() <= w + SLACK
                && r.bottom() <= h + SLACK
        };
        let outline = RectF::bounding(&self.outline);
        ensure!(
            self.outline.len() >= 3 && lies_in(&outline, (work.0.into(), work.1.into())),
            "a page is not in the image"
        );
        let size = self.frame().page_size();
        ensure!(
            (size.0 - self.page_size[0]).abs() <= SLACK
                && (size.1 - self.page_size[1]).abs() <= SLACK,
            "a page has a size that its outline does not give"
        );
        for (what, b) in [
            ("content", &self.content_box),
            ("paper", &self.paper_box),
            ("frame", &self.frame_box),
        ] {
            if let Some(b) = b {
                ensure!(lies_in(b, size), "the {what} box is not in its page");
            }
        }
        Ok(())
    }
}

/// Results of the analysis stages for one image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImageAnalysis {
    pub width: u32,
    pub height: u32,
    pub dpi: Dpi,
    pub dpi_source: DpiSource,
    pub color: bool,
    pub orientation: Orientation,
    #[serde(default)]
    pub orientation_source: OrientationSource,
    /// What the orientation detection found, if it ran and the text told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_orientation: Option<Orientation>,
    /// The text looks upside down, but there is too little of it to turn the page for it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maybe_upside_down: bool,
    /// Resolution of the work space (`min(dpi.x, dpi.y)`).
    pub work_dpi: u32,
    /// Size of the oriented image at the work resolution.
    pub work_size: [u32; 2],
    pub split: SplitLayout,
    pub split_detected: bool,
    /// On a page that is not cut, the lines its text was looked for between: see
    /// [`split::Detected`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look_between: Option<[CutLine; 2]>,
    pub pages: Vec<PageAnalysis>,
}

impl ImageAnalysis {
    pub fn geometry(&self) -> ImageGeometry {
        ImageGeometry {
            orig_width: self.width,
            orig_height: self.height,
            dpi: self.dpi,
            quarter_turns: self.orientation.quarter_turns(),
        }
    }

    pub fn page(&self, sub: SubPage) -> Option<&PageAnalysis> {
        self.pages.iter().find(|p| p.sub == sub)
    }

    /// Checks that the numbers fit together, as those of an analysis do: those of a damaged
    /// project file, or of one changed by hand, may give a page any size.
    fn check(&self) -> Result<()> {
        ensure!(self.width > 0 && self.height > 0, "the image has no size");
        ensure!(
            self.dpi.is_plausible(),
            "the resolution is {} DPI",
            self.dpi
        );
        let geometry = self.geometry();
        let work = geometry.work().size;
        ensure!(
            self.work_dpi == geometry.work_dpi() && self.work_size == [work.0, work.1],
            "the work resolution and size are not those of the image"
        );
        // A detected line may leave the image a little, at the top or at the bottom.
        let near = |x: f64| (-1.0..=2.0).contains(&x);
        ensure!(
            self.split
                .lines()
                .iter()
                .all(|l| near(l.top) && near(l.bottom)),
            "the image is split outside itself"
        );
        let mut subs: Vec<SubPage> = self.pages.iter().map(|p| p.sub).collect();
        subs.sort();
        ensure!(
            matches!(
                subs[..],
                [SubPage::Single] | [SubPage::Left, SubPage::Right]
            ),
            "it has neither one page nor two"
        );
        self.pages.iter().try_for_each(|p| p.check(work))
    }

    /// Checks that `src` is of the size of the image analyzed: what was found on an image is of
    /// no use on another one put in its place.
    pub fn check_source(&self, src: &SourceImage) -> Result<()> {
        let (w, h) = (src.width(), src.height());
        ensure!(
            (w, h) == (self.width, self.height),
            "the image has {w}x{h} pixels and had {}x{} when it was analyzed: it needs a new \
             analysis",
            self.width,
            self.height
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectImage {
    /// The image file, or the folder of a page of a FineReader project.
    pub path: PathBuf,
    /// The page of a multi-page TIFF or of a PDF, counted from 1; `None` for a file of one
    /// image (or the first page of a file of several).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// What the image is called in the page list and in the names of its output files, when it
    /// is not its file: the number of a page of a FineReader project in the document, whose
    /// folder is numbered in the order the pages were added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "is_default")]
    pub overrides: ImageOverrides,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub pages: BTreeMap<SubPage, PageOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis: Option<ImageAnalysis>,
    /// Fingerprints of what the output files of the pages were last written from
    /// ([`Project::output_stamp`]).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub written: BTreeMap<SubPage, String>,
    /// The orientation detected by the last analysis, kept when the analysis is dropped (it
    /// depends on the image alone), so that the image keeps it until the next one.
    #[serde(skip)]
    pub detected_orientation: Option<Orientation>,
    /// The last analysis, kept when it is dropped for new options or settings, until the next
    /// one: [`Project::analyze_from`] takes the stages before its start from it.
    #[serde(skip)]
    pub previous_analysis: Option<ImageAnalysis>,
}

impl ProjectImage {
    pub fn new(input: impl Into<InputImage>) -> Self {
        let input = input.into();
        Self {
            path: input.path,
            page: input.page,
            ..Default::default()
        }
    }

    /// The images of `inputs`, image files ([`PathBuf`]) or pages of files ([`InputImage`]),
    /// with absolute paths; the pages of FineReader projects labeled with their numbers.
    pub fn from_inputs<I: Clone + Into<InputImage>>(inputs: &[I]) -> Vec<Self> {
        let inputs: Vec<InputImage> = inputs
            .iter()
            .map(|i| {
                let input: InputImage = i.clone().into();
                InputImage::new(absolute(&input.path), input.page)
            })
            .collect();
        let paths: Vec<PathBuf> = inputs.iter().map(|i| i.path.clone()).collect();
        let numbers = finereader::page_numbers(&paths);
        inputs
            .into_iter()
            .zip(numbers)
            .map(|(input, number)| ProjectImage {
                label: number.map(|n| format!("{n:04}")),
                ..ProjectImage::new(input)
            })
            .collect()
    }

    /// The file, and the page in it.
    pub fn input(&self) -> InputImage {
        InputImage::new(&self.path, self.page)
    }

    /// Loads the image (the page of its file).
    pub fn load(&self) -> Result<SourceImage> {
        io::load_page(&self.path, self.page)
    }

    /// The path, and the page in a file of several: `/scans/book.pdf #3`.
    pub fn name(&self) -> String {
        io::input_name(&self.path, self.page)
    }

    /// The name of the image in the page list: its label, or the file name and the page in a
    /// file of several (`book.pdf #3`).
    pub fn file_name(&self) -> String {
        match &self.label {
            Some(label) => label.clone(),
            None => io::input_file_name(&self.path, self.page),
        }
    }

    /// What the names of its output files start with: its label, or the stem of its file.
    pub fn stem(&self) -> Option<String> {
        self.label.clone().or_else(|| {
            self.path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
    }

    /// Drops the analysis results, keeping the detected orientation.
    pub fn drop_analysis(&mut self) {
        if let Some(a) = self.analysis.take() {
            self.detected_orientation = a.detected_orientation;
            self.previous_analysis = Some(a);
        }
    }
}

/// Whether the output file of a page is the one its current settings give.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStatus {
    /// Never written from this project.
    NotWritten,
    /// Written, but its settings, its analysis, the layout of the book or its input file
    /// changed since.
    Outdated,
    /// Written from the current settings, but the file is gone.
    Missing,
    /// Written from the current settings.
    UpToDate,
}

impl OutputStatus {
    /// Whether the page needs writing.
    pub fn changed(self) -> bool {
        self != OutputStatus::UpToDate
    }
}

/// The stages of the processing, numbered as ScanTailor's `--start-filter` and `--end-filter`
/// number them, from 1. The analysis ([`Project::analyze`]) runs the first four.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PipelineStage {
    FixOrientation = 1,
    SplitPages = 2,
    Deskew = 3,
    SelectContent = 4,
    Margins = 5,
    Output = 6,
}

impl PipelineStage {
    pub const ALL: [PipelineStage; 6] = [
        PipelineStage::FixOrientation,
        PipelineStage::SplitPages,
        PipelineStage::Deskew,
        PipelineStage::SelectContent,
        PipelineStage::Margins,
        PipelineStage::Output,
    ];

    /// The stage of number `n`, from 1 to 6.
    pub fn from_number(n: u8) -> Option<Self> {
        Self::ALL.get((n as usize).checked_sub(1)?).copied()
    }

    pub fn number(self) -> u8 {
        self as u8
    }
}

/// The sensitivity of the boxes of pictures of `shape` with the options `oo`: none (the whole
/// box) unless the pictures are boxes and it is below 100, so that it changes no other stamp.
fn box_sensitivity(shape: PictureShape, oo: &OutputOptions) -> Option<u8> {
    (shape == PictureShape::Rectangular && oo.picture_box_sensitivity < FULL_BOX_SENSITIVITY)
        .then_some(oo.picture_box_sensitivity)
}

/// FNV-1a: a hash that stays the same across builds and platforms.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
    })
}

/// What tells apart the output files of two inputs: their stems, ignoring case.
fn stem_key(img: &ProjectImage) -> Option<String> {
    img.stem().map(|s| s.to_lowercase())
}

/// The name of the output file of page `sub` of image `idx`, without its extension, with the
/// image index after the stem when `indexed` ([`OutputFiles::path`]).
fn output_name(img: &ProjectImage, idx: usize, indexed: bool, sub: SubPage) -> String {
    let mut stem = img.stem().unwrap_or_else(|| format!("page{idx}"));
    if indexed {
        stem = format!("{stem}_{idx}");
    }
    if let Some(n) = img.page {
        stem = format!("{stem}_page{n:04}");
    }
    format!("{stem}{}", sub.file_suffix())
}

/// The output files of the pages of a project ([`Project::output_files`]).
pub struct OutputFiles<'a> {
    project: &'a Project,
    /// The [`stem_key`]s of more than one input file, or of one file named twice.
    shared: HashSet<Option<String>>,
}

impl OutputFiles<'_> {
    /// `<output_dir>/<input stem><_page0003><_1L|_2R>.<ext>`: the page of a file of several as
    /// in ScanTailor, and the image index appended to the stem when two input files share it
    /// (or would give the same name).
    pub fn path(&self, id: PageId) -> PathBuf {
        let p = self.project;
        let img = &p.images[id.image];
        let indexed = self.shared.contains(&stem_key(img));
        p.output_dir.join(format!(
            "{}.{}",
            output_name(img, id.image, indexed, id.sub),
            p.options.output.format.extension()
        ))
    }

    /// A name for a file about image `idx`, without extension, that no other image has: its stem,
    /// with the page in a file of several and the image index as in [`OutputFiles::path`].
    pub fn image_name(&self, idx: usize) -> String {
        let img = &self.project.images[idx];
        let indexed = self.shared.contains(&stem_key(img));
        output_name(img, idx, indexed, SubPage::Single)
    }

    /// A fingerprint of what the output file of `plan` is made of: everything its rendering
    /// depends on (the analysis, the settings of the page, the layout of the book, the output
    /// options), the output file as seen from the folder of the input file, and the size and time
    /// of the input file.
    pub fn stamp(&self, plan: &PagePlan) -> Result<String> {
        let [stamp, _] = self.stamps(plan)?;
        Ok(stamp)
    }

    /// The stamp of the output file of `plan`, and the one versions up to 0.3.0 gave it: with the
    /// whole path of the output file, so that no page was up to date after the folder of the
    /// project moved.
    fn stamps(&self, plan: &PagePlan) -> Result<[String; 2]> {
        let img = self.project.image(plan.id.image)?;
        let input = io::input_signature(&img.path).map(|(len, time)| {
            let time = time
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos());
            (len, time)
        });
        let made_with = self.made_with(plan)?;
        let path = self.path(plan.id);
        let folder = img.path.parent().unwrap_or(Path::new(""));
        Ok(
            [path_from(folder, &path), path.display().to_string()].map(|path| {
                let text = format!("{made_with}|{path}|{input:?}");
                format!("{:016x}", fnv1a(text.as_bytes()))
            }),
        )
    }

    /// The settings that the output file of `plan` is made with, as its stamp has them: those
    /// that older versions did not have are in it only where they change the file.
    fn made_with(&self, plan: &PagePlan) -> Result<String> {
        let p = self.project;
        let job = p.render_job(plan, None)?;
        // The filters that are on, the dewarping and the pictures of a mixed page are in the
        // job; a filter turned off, the depth of a dewarping that is off, or the pictures of a
        // page that is not mixed, change no file. Files written before the filters, the
        // dewarping and the pictures were ported keep their stamps.
        let output = OutputOptions {
            filters: Vec::new(),
            dewarping: DewarpMode::Off,
            depth_perception: DEFAULT_DEPTH_PERCEPTION,
            picture_shape: PictureShape::Free,
            higher_picture_sensitivity: false,
            text_color: TextColor::Black,
            text_colors: DEFAULT_TEXT_COLORS,
            posterize: None,
            even_letter_widths: false,
            morphology: None,
            picture_box_sensitivity: FULL_BOX_SENSITIVITY,
            // What the pages take from it is in the job.
            threshold: ThresholdSettings {
                auto: false,
                ..p.options.output.threshold
            },
            ..p.options.output.clone()
        };
        Ok(format!("{job:?}|{output:?}")
            .replace(", pictures: None", "")
            .replace(", palette: None", "")
            .replace(", bw_zones: []", "")
            .replace(", auto: false", "")
            .replace(", text_color: Black, text_colors: 6, posterize: None", "")
            .replace(
                ", picture_shape: Free, higher_picture_sensitivity: false",
                "",
            )
            .replace(", dewarp: None", "")
            .replace(", spine_left: false, curves: None, even_widths: false", "")
            .replace(", even_letter_widths: false", "")
            .replace(", morphology: None", "")
            .replace(", picture_box_sensitivity: 100", "")
            .replace(", box_sensitivity: None", "")
            .replace(", dewarping: Off, depth_perception: 2.0", "")
            .replace(", filters: []", ""))
    }

    /// Whether the output file of `plan` is the one its current settings give.
    pub fn status(&self, plan: &PagePlan) -> OutputStatus {
        let Some(old) = self
            .project
            .images
            .get(plan.id.image)
            .and_then(|i| i.written.get(&plan.id.sub))
        else {
            return OutputStatus::NotWritten;
        };
        match self.stamps(plan) {
            Ok(s) if s.contains(old) => match self.path(plan.id).exists() {
                true => OutputStatus::UpToDate,
                false => OutputStatus::Missing,
            },
            _ => OutputStatus::Outdated,
        }
    }
}

/// The input files of a project ([`Project::input_files`]), which nothing is written over.
pub struct InputFiles(HashSet<String>);

impl InputFiles {
    /// Whether `path` is an input file, by its name or by the file it leads to, or is inside one
    /// (the pages of a FineReader project are folders).
    pub fn contains(&self, path: &Path) -> bool {
        let found = |p: &Path| p.ancestors().any(|p| self.0.contains(&path_key(p)));
        found(&absolute(path)) || std::fs::canonicalize(path).is_ok_and(|p| found(&p))
    }

    /// An error when `path`, where `what` (`the PDF`) would be written, is an input file.
    pub fn check(&self, what: &str, path: &Path) -> Result<()> {
        ensure!(
            !self.contains(path),
            "{what} {} would overwrite an input file; choose another name or folder",
            path.display()
        );
        Ok(())
    }
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// Result of the margins stage for one page.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PagePlan {
    pub id: PageId,
    /// Content box (deskewed page pixels at the work resolution); a tiny box at the page center
    /// for blank pages.
    pub content: RectF,
    pub has_content: bool,
    /// Page rect = content + hard and soft margins, same space.
    pub page_rect: RectF,
    pub work_dpi: u32,
    /// Output size at the output resolution, pixels.
    pub output_size: [u32; 2],
    pub size_mm: [f64; 2],
}

#[derive(Clone, Debug, Serialize)]
pub struct OutputRecord {
    pub page: PageId,
    pub input: PathBuf,
    /// The page of `input`, a file of several ([`ProjectImage::page`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_page: Option<u32>,
    pub output: PathBuf,
    pub kind: &'static str,
    /// In the automatic color mode, the colors found on the page, which chose its mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colors: Option<PageColors>,
    pub width: u32,
    pub height: u32,
    pub millis: u64,
    /// What may need a look, such as ink just outside the content box.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The ink found just outside the content box (in `warnings` too).
    #[serde(skip)]
    pub ink_outside: InkOutside,
    /// What the file was written from ([`Project::output_stamp`]).
    #[serde(skip)]
    pub stamp: String,
}

/// How far outside the content box ink is looked for, millimeters.
pub const INK_NEAR_MM: f64 = 1.5;
/// Ink outside a side of the content box over less than this length (millimeters) is ignored.
pub const INK_MIN_MM: f64 = 1.0;

/// Ink just outside the content box of a page: for each side, the length (millimeters) along
/// it over which there is ink within [`INK_NEAR_MM`] outside it. The box may cut or leave out
/// text there, like accents and descenders.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct InkOutside {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl InkOutside {
    /// The sides with ink outside them over [`INK_MIN_MM`] or more.
    pub fn sides(&self) -> Vec<(&'static str, f64)> {
        [
            ("left", self.left),
            ("top", self.top),
            ("right", self.right),
            ("bottom", self.bottom),
        ]
        .into_iter()
        .filter(|(_, mm)| *mm >= INK_MIN_MM)
        .collect()
    }

    pub fn warnings(&self) -> Vec<String> {
        self.sides()
            .into_iter()
            .map(|(side, mm)| {
                format!(
                    "ink just outside the {side} edge of the content box, over {mm:.1} mm: \
                     the box may cut or leave out text there"
                )
            })
            .collect()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BatchError {
    pub image: usize,
    pub path: PathBuf,
    /// The page of `path`, a file of several ([`ProjectImage::page`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    /// The label of the image ([`ProjectImage::label`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub stage: &'static str,
    pub error: String,
}

impl BatchError {
    pub fn new(image: usize, img: &ProjectImage, stage: &'static str, error: String) -> Self {
        Self {
            image,
            path: img.path.clone(),
            page: img.page,
            label: img.label.clone(),
            stage,
            error,
        }
    }

    /// The name of the image in the page list ([`ProjectImage::file_name`]): its label, or the
    /// file name and the page in a file of several (`book.pdf #3`).
    pub fn file_name(&self) -> String {
        match &self.label {
            Some(label) => label.clone(),
            None => io::input_file_name(&self.path, self.page),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct BatchReport {
    pub outputs: Vec<OutputRecord>,
    pub errors: Vec<BatchError>,
    /// Pages left alone because their output files were up to date.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub up_to_date: Vec<PageId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub version: u32,
    pub output_dir: PathBuf,
    pub options: ProcessingOptions,
    pub images: Vec<ProjectImage>,
}

impl Default for Project {
    fn default() -> Self {
        Self {
            version: PROJECT_VERSION,
            output_dir: PathBuf::from("out"),
            options: ProcessingOptions::default(),
            images: Vec::new(),
        }
    }
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// What two paths to the same file have in common: their text, ignoring case on Windows.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.into_owned()
    }
}

/// `path` as seen from the folder `base`, both absolute, with `/` separators (`../out/p1.tif`):
/// it stays the same when they move together. `path` itself when they are on different drives.
fn path_from(base: &Path, path: &Path) -> String {
    let parts = |p: &Path| -> Vec<PathBuf> {
        let part = |c: std::path::Component| PathBuf::from(c.as_os_str());
        p.components().map(part).collect()
    };
    let (base, parts) = (parts(base), parts(path));
    let common = base
        .iter()
        .zip(&parts)
        .take_while(|(a, b)| path_key(a) == path_key(b))
        .count();
    if common == 0 {
        return path.display().to_string();
    }
    let up = base[common..].iter().map(|_| "..".into());
    let down = parts[common..].iter().map(|p| p.to_string_lossy());
    let all: Vec<std::borrow::Cow<str>> = up.chain(down).collect();
    all.join("/")
}

/// The folder of a project file, absolute; that of `book.json` is the current folder.
fn project_dir(file: &Path) -> PathBuf {
    let parent = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    absolute(parent)
}

/// `path` relative to `base` with `/` separators when it lies inside `base` (`.` for `base`
/// itself), else `path` unchanged: a project folder can then move with its scans and be opened
/// on another system.
fn relative_to(path: &Path, base: &Path) -> PathBuf {
    let Ok(rel) = absolute(path).strip_prefix(base).map(Path::to_path_buf) else {
        return path.to_path_buf();
    };
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    match parts {
        Some(p) if p.is_empty() => PathBuf::from("."),
        Some(p) => PathBuf::from(p.join("/")),
        None => path.to_path_buf(),
    }
}

impl Project {
    /// A project of `inputs`: image files ([`PathBuf`]) or pages of files ([`InputImage`]).
    pub fn new<I: Clone + Into<InputImage>>(
        inputs: &[I],
        output_dir: &Path,
        options: ProcessingOptions,
    ) -> Self {
        Self {
            version: PROJECT_VERSION,
            output_dir: absolute(output_dir),
            options,
            images: ProjectImage::from_inputs(inputs),
        }
    }

    /// Adds the images of `inputs` (as [`Project::new`] takes them) after the others, leaving out
    /// those it has already; returns how many it added. They are analyzed as the others are.
    pub fn add_images<I: Clone + Into<InputImage>>(&mut self, inputs: &[I]) -> usize {
        let mut have: HashSet<(PathBuf, Option<u32>)> = self
            .images
            .iter()
            .map(|i| (i.path.clone(), i.page))
            .collect();
        let before = self.images.len();
        for img in ProjectImage::from_inputs(inputs) {
            if have.insert((img.path.clone(), img.page)) {
                self.images.push(img);
            }
        }
        self.images.len() - before
    }

    /// The version a project file of this project is written with: the lowest that holds what
    /// it has, so that older programs read it when they lose nothing ([`PROJECT_VERSION`]).
    pub fn file_version(&self) -> u32 {
        let page_settings_of_4 = |o: &PageOverrides| {
            o.full_page || o.match_layout.is_some() || o.normalize_illumination.is_some()
        };
        let output = &self.options.output;
        let pictures = !output.picture_shape.is_free()
            || output.higher_picture_sensitivity
            || self.images.iter().any(|i| {
                i.pages
                    .values()
                    .any(|o| !o.picture_zones.is_empty() || o.picture_shape.is_some())
            });
        let dewarps = !output.dewarping.is_off()
            || output.depth_perception != DEFAULT_DEPTH_PERCEPTION
            || self
                .images
                .iter()
                .any(|i| i.pages.values().any(|o| o.dewarping.is_some()));
        let lo = &self.options.page_layout;
        let auto_layout =
            lo.auto_margins || lo.vertical == VAlign::Auto || lo.horizontal == HAlign::Auto;
        let colors = !output.text_color.is_black() || output.posterize.is_some();
        let new_mode = |m: DewarpMode| matches!(m, DewarpMode::Marginal | DewarpMode::Manual);
        let dewarps_more = new_mode(output.dewarping)
            || output.even_letter_widths
            || self.images.iter().any(|i| {
                i.pages
                    .values()
                    .any(|o| o.dewarping.is_some_and(new_mode) || o.dewarp_curves.is_some())
            });
        let ocr_settings = self
            .images
            .iter()
            .any(|i| i.pages.values().any(PageOverrides::has_ocr_settings));
        let pdf = &self.options.pdf;
        let of_15 = output.threshold.auto
            || pdf.ocr_min_confidence > 0
            || pdf.ocr_skip_drawings
            || pdf.title.is_some()
            || pdf.author.is_some()
            || pdf.language.is_some()
            || self
                .images
                .iter()
                .any(|i| i.pages.values().any(PageOverrides::has_settings_of_15));
        if of_15 {
            15
        } else if ocr_settings {
            14
        } else if !self.options.split_detection.is_whitespace() {
            13
        } else if output.picture_box_sensitivity < FULL_BOX_SENSITIVITY {
            12
        } else if output.morphology.is_some() {
            11
        } else if dewarps_more {
            10
        } else if auto_layout {
            9
        } else if colors {
            8
        } else if pictures {
            7
        } else if dewarps {
            6
        } else if !filters::active(&output.filters).is_empty() {
            5
        } else if self
            .images
            .iter()
            .any(|i| i.pages.values().any(page_settings_of_4))
        {
            4
        } else if self
            .images
            .iter()
            .any(|i| i.page.is_some() || i.label.is_some())
        {
            3
        } else {
            2
        }
    }

    /// Loads a project file; relative paths are relative to its directory.
    pub fn load(path: &Path) -> Result<Self> {
        if finereader::project_dir(path).is_some() {
            bail!(
                "{} is an ABBYY FineReader project, not a ScanTailor one: its pages make a new \
                 project when given as an input",
                path.display()
            );
        }
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        // The version first: a newer file may hold what this program cannot read.
        #[derive(Deserialize)]
        struct Header {
            #[serde(default)]
            version: u32,
        }
        let header: Header = serde_json::from_str(&text)
            .with_context(|| format!("invalid project file {}", path.display()))?;
        if header.version > PROJECT_VERSION {
            return Err(NewerProjectVersion {
                path: path.to_path_buf(),
                version: header.version,
            }
            .into());
        }
        let mut p: Project = serde_json::from_str(&text)
            .with_context(|| format!("invalid project file {}", path.display()))?;
        p.check()
            .with_context(|| format!("invalid project file {}", path.display()))?;
        // Saved again, the file is in the format of this version.
        p.version = PROJECT_VERSION;
        let base = project_dir(path);
        for img in &mut p.images {
            if img.path.is_relative() {
                img.path = absolute(&base.join(&img.path));
            }
            // What was found can be found again; what the user set is checked above.
            if let Some(Err(e)) = img.analysis.as_ref().map(ImageAnalysis::check) {
                log::warn!(
                    "{}: its analysis in the project file is not valid ({e:#}): it will be \
                     analyzed again",
                    img.name()
                );
                img.analysis = None;
            }
        }
        if p.output_dir.is_relative() {
            p.output_dir = absolute(&base.join(&p.output_dir));
        }
        Ok(p)
    }

    /// Checks what a project file can hold that the processing cannot take: its options
    /// ([`ProcessingOptions::check`]), the resolutions given to its images and the settings of
    /// its pages ([`PageOverrides::check`]).
    pub fn check(&self) -> Result<()> {
        self.options.check()?;
        for (i, img) in self.images.iter().enumerate() {
            if let Some(d) = img.overrides.dpi {
                ensure!(
                    d.is_plausible(),
                    "the dpi {d} of image {i} ({}) is not between {} and {} DPI",
                    img.name(),
                    Dpi::RANGE.start(),
                    Dpi::RANGE.end()
                );
            }
            for (&sub, o) in &img.pages {
                let id = PageId { image: i, sub };
                o.check()
                    .with_context(|| format!("page {id} ({})", img.name()))?;
            }
        }
        Ok(())
    }

    /// Writes the project file, over none of its input files. Paths inside its folder are written
    /// relative to it, the others as they are.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.input_files().check("the project file", path)?;
        let base = project_dir(path);
        let mut saved = self.clone();
        saved.version = self.file_version();
        for img in &mut saved.images {
            img.path = relative_to(&img.path, &base);
        }
        saved.output_dir = relative_to(&saved.output_dir, &base);
        let text = serde_json::to_string_pretty(&saved)?;
        io::write_whole(path, "tmp~", |w| {
            w.write_all(text.as_bytes())
                .with_context(|| format!("cannot write {}", path.display()))
        })
    }

    /// The input files, which nothing is written over.
    pub fn input_files(&self) -> InputFiles {
        let mut keys = HashSet::new();
        for img in &self.images {
            // The pages of a file share its path.
            if keys.insert(path_key(&absolute(&img.path)))
                && let Ok(p) = std::fs::canonicalize(&img.path)
            {
                keys.insert(path_key(&p));
            }
        }
        InputFiles(keys)
    }

    pub fn image(&self, idx: usize) -> Result<&ProjectImage> {
        self.images
            .get(idx)
            .ok_or_else(|| anyhow!("no image {idx} (the project has {})", self.images.len()))
    }

    pub fn analysis(&self, idx: usize) -> Result<&ImageAnalysis> {
        let img = self.image(idx)?;
        img.analysis
            .as_ref()
            .ok_or_else(|| anyhow!("image {idx} ({}) is not analyzed yet", img.name()))
    }

    pub fn page_analysis(&self, id: PageId) -> Result<&PageAnalysis> {
        self.analysis(id.image)?
            .page(id.sub)
            .ok_or_else(|| anyhow!("image {} has no page {id}", id.image))
    }

    /// Pages of the analyzed images, in order.
    pub fn page_ids(&self) -> Vec<PageId> {
        self.images
            .iter()
            .enumerate()
            .filter_map(|(i, img)| img.analysis.as_ref().map(|a| (i, a)))
            .flat_map(|(i, a)| {
                a.pages.iter().map(move |p| PageId {
                    image: i,
                    sub: p.sub,
                })
            })
            .collect()
    }

    pub fn unanalyzed(&self) -> Vec<usize> {
        (0..self.images.len())
            .filter(|&i| self.images[i].analysis.is_none())
            .collect()
    }

    pub fn invalidate(&mut self, idx: usize) {
        if let Some(img) = self.images.get_mut(idx) {
            img.drop_analysis();
        }
    }

    /// Replaces the options, dropping the analysis results if they depend on what changed.
    pub fn set_options(&mut self, options: ProcessingOptions) {
        if self.options.analysis_differs(&options) {
            for img in &mut self.images {
                img.drop_analysis();
            }
        }
        self.options = options;
    }

    pub fn set_image_overrides(&mut self, idx: usize, overrides: ImageOverrides) -> Result<()> {
        self.image(idx)?;
        let img = &mut self.images[idx];
        if img.overrides != overrides {
            img.overrides = overrides;
            img.drop_analysis();
        }
        Ok(())
    }

    /// The orientation image `idx` gets without one of its own: the detected one (by its last
    /// analysis, with [`ProcessingOptions::detect_orientation`]), or else that of the settings.
    pub fn automatic_orientation(&self, idx: usize) -> (Orientation, OrientationSource) {
        let detected = self.images.get(idx).and_then(|img| match &img.analysis {
            Some(a) => a.detected_orientation,
            None => img.detected_orientation,
        });
        match detected.filter(|_| self.options.detect_orientation) {
            Some(o) => (o, OrientationSource::Detected),
            None => (self.options.orientation, OrientationSource::Settings),
        }
    }

    /// The orientation of image `idx`: its own, or else the automatic one.
    pub fn orientation_of(&self, idx: usize) -> (Orientation, OrientationSource) {
        match self
            .images
            .get(idx)
            .and_then(|img| img.overrides.orientation)
        {
            Some(o) => (o, OrientationSource::Override),
            None => self.automatic_orientation(idx),
        }
    }

    pub fn page_overrides(&self, id: PageId) -> PageOverrides {
        self.images
            .get(id.image)
            .and_then(|img| img.pages.get(&id.sub))
            .cloned()
            .unwrap_or_default()
    }

    /// Checks that the content box of `o`, new settings of the page `id`, has something of the
    /// page as they deskew it. With one that is wholly outside, the page is taken as blank.
    pub fn check_content_box(&self, id: PageId, o: &PageOverrides) -> Result<()> {
        let Some(b) = o.content_box else {
            return Ok(());
        };
        let p = self.page_analysis(id)?;
        let mut frame = p.frame();
        if let Some(rotation) = o.rotation.or(p.skew.map(|s| s.rotation(true))) {
            frame.rotation = rotation;
        }
        let (w, h) = frame.page_size();
        ensure!(
            manual_content_box(b, [w, h]).is_some(),
            "the content_box is outside the page, which has {w:.0}x{h:.0} pixels at {} DPI",
            self.analysis(id.image)?.work_dpi
        );
        Ok(())
    }

    /// Replaces the overrides of a page. A new rotation drops the analysis of the image; a new
    /// manual content box, or marking the page blank or wholly content, is applied to it in
    /// place, as it needs no detection, unless it changes the deskew rotation (a detected skew
    /// is not applied to a page without content).
    pub fn set_page_overrides(&mut self, id: PageId, overrides: PageOverrides) -> Result<()> {
        self.image(id.image)?;
        let img = &mut self.images[id.image];
        let old = img.pages.get(&id.sub).cloned().unwrap_or_default();
        if old.rotation != overrides.rotation {
            img.drop_analysis();
        } else if old.content_box != overrides.content_box
            || old.blank != overrides.blank
            || old.full_page != overrides.full_page
        {
            let page = img
                .analysis
                .as_mut()
                .and_then(|a| a.pages.iter_mut().find(|p| p.sub == id.sub));
            if !page.is_some_and(|p| apply_manual_content(p, &overrides)) {
                img.drop_analysis();
            }
        }
        if overrides == PageOverrides::default() {
            img.pages.remove(&id.sub);
        } else {
            img.pages.insert(id.sub, overrides);
        }
        Ok(())
    }

    /// Geometry of image `idx` with the current resolution and orientation settings, given its
    /// size and the resolution recorded in its file. Available before the analysis.
    pub fn image_geometry(
        &self,
        idx: usize,
        size: (u32, u32),
        dpi_from_file: Option<Dpi>,
    ) -> Result<ImageGeometry> {
        let img = self.image(idx)?;
        let (dpi, _) = self.effective_dpi(img, dpi_from_file, size);
        Ok(ImageGeometry {
            orig_width: size.0,
            orig_height: size.1,
            dpi,
            quarter_turns: self.orientation_of(idx).0.quarter_turns(),
        })
    }

    fn effective_dpi(
        &self,
        img: &ProjectImage,
        from_file: Option<Dpi>,
        size: (u32, u32),
    ) -> (Dpi, DpiSource) {
        if let Some(d) = img.overrides.dpi {
            (d, DpiSource::Override)
        } else if let Some(d) = self.options.force_input_dpi {
            (d, DpiSource::Forced)
        } else if let Some(d) = from_file {
            (d, DpiSource::File)
        } else {
            let d = self.options.default_input_dpi;
            let (w_mm, h_mm) = d.size_mm(size.0, size.1);
            if w_mm.max(h_mm) < MIN_PAGE_MM {
                (estimate_dpi(size), DpiSource::Estimated)
            } else {
                (d, DpiSource::Default)
            }
        }
    }

    // ---- stages 1-4 ---------------------------------------------------------------------

    /// Runs the analysis stages on the images that need it (all of `which` when `force`),
    /// `jobs` images at a time. Returns the failures.
    pub fn analyze(
        &mut self,
        accel: &Accelerator,
        which: Option<&[usize]>,
        force: bool,
        jobs: usize,
    ) -> Vec<BatchError> {
        let targets: Vec<usize> = match which {
            Some(w) => w.to_vec(),
            None => (0..self.images.len()).collect(),
        }
        .into_iter()
        .filter(|&i| i < self.images.len() && (force || self.images[i].analysis.is_none()))
        .collect();
        self.analyze_images(accel, &targets, PipelineStage::FixOrientation, jobs)
    }

    /// Runs the analysis stages again from `from` on the images of `which` (all when `None`),
    /// as ScanTailor's `--start-filter` does: the stages before it keep what the last analysis
    /// of an image found (also one dropped since for new options or settings), the others are
    /// run again. From the margins on, the last analysis is kept whole. An image not analyzed
    /// yet, or whose size, resolution or orientation changed since, is analyzed whole. Returns
    /// the failures.
    pub fn analyze_from(
        &mut self,
        accel: &Accelerator,
        which: Option<&[usize]>,
        from: PipelineStage,
        jobs: usize,
    ) -> Vec<BatchError> {
        let which: Vec<usize> = match which {
            Some(w) => w
                .iter()
                .copied()
                .filter(|&i| i < self.images.len())
                .collect(),
            None => (0..self.images.len()).collect(),
        };
        if from > PipelineStage::SelectContent {
            for &i in &which {
                let img = &mut self.images[i];
                if img.analysis.is_none() {
                    img.analysis = img.previous_analysis.take();
                }
            }
        }
        let targets: Vec<usize> = which
            .into_iter()
            .filter(|&i| from <= PipelineStage::SelectContent || self.images[i].analysis.is_none())
            .collect();
        self.analyze_images(accel, &targets, from, jobs)
    }

    fn analyze_images(
        &mut self,
        accel: &Accelerator,
        targets: &[usize],
        from: PipelineStage,
        jobs: usize,
    ) -> Vec<BatchError> {
        let mut errors = Vec::new();
        for chunk in targets.chunks(jobs.max(1)) {
            let results: Vec<(usize, Result<ImageAnalysis>)> = chunk
                .par_iter()
                .map(|&i| {
                    let img = &self.images[i];
                    let prior = img.analysis.as_ref().or(img.previous_analysis.as_ref());
                    let r = guard(INTERNAL_ERROR, || {
                        let src = img.load()?;
                        self.analyze_source_from(i, &src, accel, prior.map(|a| (a, from)))
                    });
                    (i, r)
                })
                .collect();
            for (i, r) in results {
                match r {
                    Ok(a) => {
                        log::info!(
                            "analyzed {} ({} page(s))",
                            self.images[i].name(),
                            a.pages.len()
                        );
                        self.images[i].analysis = Some(a);
                        self.images[i].previous_analysis = None;
                    }
                    Err(e) => {
                        log::error!("{}: {e:#}", self.images[i].name());
                        errors.push(BatchError::new(
                            i,
                            &self.images[i],
                            "analyze",
                            format!("{e:#}"),
                        ));
                    }
                }
            }
        }
        errors
    }

    /// Orientation, split, deskew and content detection of image `idx`, already loaded.
    pub fn analyze_source(
        &self,
        idx: usize,
        src: &SourceImage,
        accel: &Accelerator,
    ) -> Result<ImageAnalysis> {
        guard(INTERNAL_ERROR, || {
            self.analyze_source_from(idx, src, accel, None)
        })
    }

    /// [`Project::analyze_source`], with the results of the stages before `from` taken from
    /// the analysis `prior` of the image when it has its size and resolution.
    fn analyze_source_from(
        &self,
        idx: usize,
        src: &SourceImage,
        accel: &Accelerator,
        keep: Option<(&ImageAnalysis, PipelineStage)>,
    ) -> Result<ImageAnalysis> {
        let pimg = self.image(idx)?;
        let opts = &self.options;
        let (dpi, dpi_source) =
            self.effective_dpi(pimg, src.dpi_from_file, (src.width(), src.height()));
        if dpi_source == DpiSource::Estimated {
            let d = self.options.default_input_dpi;
            log::warn!(
                "{}: the file gives no usable resolution, and at the default {}x{} DPI the image \
                 would be smaller than a page; assuming {}x{} DPI instead (set the image's \
                 resolution if it is another one)",
                pimg.name(),
                d.x,
                d.y,
                dpi.x,
                dpi.y
            );
        } else if dpi_source == DpiSource::Default
            && let Some(d) = src.ignored_file_dpi
        {
            log::warn!(
                "{}: the file gives {}x{} DPI, too low for a scan (cameras and screen programs \
                 write 72 or 96); assuming {}x{} DPI instead (set the image's resolution if it \
                 is another one)",
                pimg.name(),
                d.x,
                d.y,
                dpi.x,
                dpi.y
            );
        }
        if dpi_source == DpiSource::File {
            // `DPI_TOO_SMALL_FOR_THIS_PIXEL_SIZE` of the original: most likely a wrong resolution.
            let (w_mm, h_mm) = dpi.size_mm(src.width(), src.height());
            if w_mm.max(h_mm) > 500.0 {
                log::warn!(
                    "{}: at the {}x{} DPI of the file the image is {w_mm:.0}x{h_mm:.0} mm; if \
                     that resolution is wrong, set the image's resolution",
                    pimg.name(),
                    dpi.x,
                    dpi.y
                );
            }
        }
        // What the stages before `from` found, from an analysis of the same image.
        let prior = keep
            .filter(|(a, _)| a.dpi == dpi && a.width == src.width() && a.height == src.height());
        let kept = |stage: PipelineStage| prior.filter(|&(_, from)| from > stage).map(|(a, _)| a);
        let mut maybe_upside_down = false;
        let detected_orientation = if let Some(a) = kept(PipelineStage::FixOrientation) {
            maybe_upside_down = a.maybe_upside_down;
            a.detected_orientation
        } else if opts.detect_orientation && pimg.overrides.orientation.is_none() {
            let (d, threshold) = (dpi.x.min(dpi.y), otsu_threshold_of(&src.gray));
            let evidence = orientation::evidence(&src.gray, d, threshold);
            maybe_upside_down = opts.orientation == Orientation::None
                && orientation::maybe_upside_down(&src.gray, d, threshold, &evidence);
            let found = evidence.orientation();
            if let Some(o) = found.filter(|&o| o != opts.orientation) {
                log::info!(
                    "{}: the text shows the image needs the orientation {o:?}",
                    pimg.name()
                );
            }
            found
        } else {
            None
        };
        let (orientation, orientation_source) = match (
            pimg.overrides.orientation,
            kept(PipelineStage::FixOrientation),
            detected_orientation,
        ) {
            (Some(o), _, _) => (o, OrientationSource::Override),
            (None, Some(a), _) => (a.orientation, a.orientation_source),
            (None, None, Some(o)) => (o, OrientationSource::Detected),
            (None, None, None) => (opts.orientation, OrientationSource::Settings),
        };
        // The split and the deskew of another orientation are of no use.
        let prior = prior.filter(|(a, _)| a.orientation == orientation);
        let kept = |stage: PipelineStage| prior.filter(|&(_, from)| from > stage).map(|(a, _)| a);
        let geom = ImageGeometry {
            orig_width: src.width(),
            orig_height: src.height(),
            dpi,
            quarter_turns: orientation.quarter_turns(),
        };
        if src.width() == 0 || src.height() == 0 {
            bail!("empty image");
        }
        let work_dpi = geom.work_dpi();
        let work = geom.work();
        let (ww, wh) = (work.size.0 as f64, work.size.1 as f64);

        // ScanTailor skips the scaling to 300 DPI when the resolution is within 10% of it.
        let analysis_dpi = if (ANALYSIS_DPI as f64 / work_dpi as f64 - 1.0).abs() < 0.1 {
            work_dpi
        } else {
            ANALYSIS_DPI
        };
        let (aw, ah) = geom.oriented(analysis_dpi as f64).size;
        memory::check(
            &format!("a copy at {analysis_dpi} DPI"),
            (aw.into(), ah.into()),
            1,
            2,
            "the resolution of the image may be wrong",
        )
        .with_context(|| {
            let (w_mm, h_mm) = dpi.size_mm(src.width(), src.height());
            format!("at {dpi} DPI the image has {w_mm:.0}x{h_mm:.0} mm")
        })?;
        let gray = oriented_gray(src, &geom, analysis_dpi as f64);
        let (aw, ah) = (gray.width() as f64, gray.height() as f64);
        let w_to_a = Affine2::scale(aw / ww, ah / wh);
        let a_to_w = Affine2::scale(ww / aw, wh / ah);
        let threshold = otsu_threshold_of(&gray);

        let layout_type = pimg.overrides.layout.unwrap_or(opts.layout);
        let (split, split_detected, look_between) = match pimg.overrides.split {
            // A hand-written project or an older version can hold any cut.
            Some(s) => {
                s.check()
                    .map_err(|e| anyhow!("invalid manual split: {e}"))?;
                (s, false, None)
            }
            None => match kept(PipelineStage::SplitPages) {
                Some(a) => (a.split, a.split_detected, a.look_between),
                None => {
                    let detection = opts.split_detection;
                    let found = split::detect_split_by(&gray, threshold, layout_type, detection);
                    let detected = layout_type != LayoutType::SinglePageUncut;
                    (found.layout, detected, found.look_between)
                }
            },
        };
        // The part of a page that is not cut which is looked at for its text.
        let text_area = look_between.map(|[left, right]| {
            let cut = SplitLayout::SinglePageCut { left, right };
            cut.pages(ww, wh, opts.layout_direction).remove(0).1
        });

        let darkest = gray.darkest();
        let mut pages = Vec::new();
        for (sub, outline) in split.pages(ww, wh, opts.layout_direction) {
            let po = pimg.pages.get(&sub).cloned().unwrap_or_default();
            let kept_page = kept(PipelineStage::Deskew).and_then(|a| {
                a.pages
                    .iter()
                    .find(|p| p.sub == sub && p.outline == outline)
            });
            let (skew, rotation) = if let Some(r) = po.rotation {
                (None, r)
            } else if let Some(p) = kept_page {
                (p.skew, p.skew.map_or(p.rotation, |s| s.rotation(!po.blank)))
            } else if opts.deskew.mode == Mode::Manual {
                (None, opts.deskew.angle)
            } else {
                let s = deskew::find_page_skew(
                    &gray,
                    analysis_dpi,
                    &map_points(&w_to_a, text_area.as_ref().unwrap_or(&outline)),
                    threshold,
                    opts.deskew.max_angle,
                );
                let info = SkewInfo {
                    angle: s.angle,
                    confidence: s.confidence,
                    reliable: deskew::is_reliable(&s),
                };
                (Some(info), info.rotation(!po.blank))
            };
            let mut frame = PageFrame { outline, rotation };
            let (pw, ph) = frame.page_size();
            let whole_page = RectF::new(0.0, 0.0, pw, ph);

            let mut frame_box = None;
            let (content_box, content_detected, paper_box) = if po.blank {
                (None, false, None)
            } else {
                let c = content::CONTENT_DPI as f64 / work_dpi as f64;
                let to150 = a_to_w
                    .then(&frame.work_to_page())
                    .then(&Affine2::scale(c, c));
                let inv = to150.inverse().context("degenerate page transform")?;
                let (w150, h150) = (
                    (pw * c).ceil().max(1.0) as u32,
                    (ph * c).ceil().max(1.0) as u32,
                );
                let gray150 = accel.warp_gray(&gray, &inv, w150, h150, darkest);
                let from150 = |r: scantailor_imageproc::Rect| {
                    let r = r.to_f();
                    RectF::new(r.x / c, r.y / c, r.w / c, r.h / c).intersect(&whole_page)
                };
                let paper = content::find_paper_box(&gray150, threshold).map(from150);
                let (content_box, detected) = if po.full_page {
                    (Some(whole_page), false)
                } else if let Some(b) = po.content_box.or(opts.content.manual_box) {
                    let b = manual_content_box(b, [pw, ph]);
                    if b.is_none() {
                        log::warn!(
                            "{}: the content box is outside {}, which is taken as blank",
                            pimg.name(),
                            match sub {
                                SubPage::Single => "the page",
                                SubPage::Left => "the left page",
                                SubPage::Right => "the right page",
                            }
                        );
                    }
                    (b, false)
                } else if !opts.content.enabled {
                    (Some(paper.unwrap_or(whole_page)), false)
                } else {
                    let outline150 = map_points(&Affine2::scale(c, c), &frame.outline_in_page());
                    let text150 = text_area.as_ref().map(|area| {
                        let in_page = map_points(&frame.work_to_page(), area);
                        map_points(&Affine2::scale(c, c), &in_page)
                    });
                    let found = content::find_content_box(
                        &gray150,
                        &outline150,
                        text150.as_ref().unwrap_or(&outline150),
                        opts.content.detection,
                    );
                    frame_box = found.frame.map(from150);
                    (found.content.map(from150), true)
                };
                let paper = paper.and_then(|r| content::paper_around(r, content_box, whole_page));
                (content_box, detected, paper)
            };
            // No deskew for a page found blank: the detection measured the paper, not text.
            let mut paper_box = paper_box;
            if let Some(s) = skew {
                let rotation = s.rotation(content_box.is_some());
                if rotation != frame.rotation {
                    paper_box = None;
                }
                frame.rotation = rotation;
            }
            let (pw, ph) = frame.page_size();
            let light_print = content_box
                .map(|content| {
                    let c = analysis_dpi as f64 / work_dpi as f64;
                    let scale = Affine2::scale(c, c);
                    let to_page = a_to_w.then(&frame.work_to_page()).then(&scale);
                    let inv = to_page.inverse().context("degenerate page transform")?;
                    let (w, h) = (
                        (pw * c).ceil().max(1.0) as u32,
                        (ph * c).ceil().max(1.0) as u32,
                    );
                    let page = accel.warp_gray(&gray, &inv, w, h, 255);
                    let outline = map_points(&scale, &frame.outline_in_page());
                    let content = scale.map_rect_bounds(&content).to_rect_outer();
                    anyhow::Ok(output::light_print_adjustment(
                        accel,
                        &page,
                        &outline,
                        content,
                        analysis_dpi,
                    ))
                })
                .transpose()?;
            pages.push(PageAnalysis {
                sub,
                skew,
                rotation: frame.rotation,
                page_size: [pw, ph],
                outline: frame.outline,
                content_box,
                content_detected,
                paper_box,
                frame_box,
                light_print,
            });
        }

        Ok(ImageAnalysis {
            width: src.width(),
            height: src.height(),
            dpi,
            dpi_source,
            color: src.color.is_some(),
            orientation,
            orientation_source,
            detected_orientation,
            maybe_upside_down,
            work_dpi,
            work_size: [work.size.0, work.size.1],
            split,
            split_detected,
            look_between,
            pages,
        })
    }

    /// Analyzed images whose proportions differ from those of most images: see
    /// [`aspect_outliers`].
    pub fn aspect_outliers(&self) -> Vec<AspectOutlier> {
        aspect_outliers(self.images.iter().enumerate().filter_map(|(i, img)| {
            let a = img.analysis.as_ref()?;
            Some((
                i,
                a.geometry().aspect(),
                a.orientation_source != OrientationSource::Settings,
            ))
        }))
    }

    // ---- stage 5 ------------------------------------------------------------------------

    /// Page rects of all analyzed pages (with matched sizes, the largest of the pages that are
    /// matched determines the size of all of them).
    pub fn plan(&self) -> Vec<PagePlan> {
        struct Item {
            id: PageId,
            content: RectF,
            paper: RectF,
            has_content: bool,
            margins: Margins,
            matched: bool,
            dpi: f64,
            hard: (f64, f64),
        }
        let lo = &self.options.page_layout;
        let mut items = Vec::new();
        for (i, img) in self.images.iter().enumerate() {
            let Some(a) = &img.analysis else { continue };
            for p in &a.pages {
                let po = img.pages.get(&p.sub);
                let own = po.and_then(|o| o.margins);
                let matched = po.and_then(|o| o.match_layout).unwrap_or(lo.match_layout);
                let size = (p.page_size[0], p.page_size[1]);
                let has_content = p.content_box.is_some_and(|r| !r.is_empty());
                let dpi = a.work_dpi as f64;
                let mut content = layout::adapt_content_rect(p.content_box, size);
                if has_content {
                    content =
                        layout::pad_content(&content, self.options.content.padding, size, dpi);
                }
                let paper = p.paper_box.unwrap_or(RectF::new(0.0, 0.0, size.0, size.1));
                let margins = match own {
                    Some(m) => m,
                    None if lo.auto_margins && has_content => {
                        layout::paper_margins(&content, &paper, dpi)
                    }
                    None => lo.margins,
                };
                items.push(Item {
                    id: PageId {
                        image: i,
                        sub: p.sub,
                    },
                    content,
                    paper,
                    has_content,
                    margins,
                    matched,
                    dpi,
                    hard: layout::hard_size_mm(&content, &margins, dpi),
                });
            }
        }
        let aggregate = items
            .iter()
            .filter(|it| it.matched)
            .fold((0.0f64, 0.0f64), |acc, it| {
                (acc.0.max(it.hard.0), acc.1.max(it.hard.1))
            });
        let out = self.options.output.dpi;
        items
            .into_iter()
            .map(|it| {
                let soft = if it.matched {
                    layout::soft_margins_mm(
                        it.hard,
                        aggregate,
                        lo.horizontal,
                        lo.vertical,
                        &it.content,
                        &it.paper,
                    )
                } else {
                    Margins::default()
                };
                let page_rect = layout::page_rect(&it.content, &it.margins, &soft, it.dpi);
                PagePlan {
                    id: it.id,
                    content: it.content,
                    has_content: it.has_content,
                    page_rect,
                    work_dpi: it.dpi as u32,
                    output_size: [
                        (page_rect.w * out.x as f64 / it.dpi).round().max(1.0) as u32,
                        (page_rect.h * out.y as f64 / it.dpi).round().max(1.0) as u32,
                    ],
                    size_mm: [px_to_mm(page_rect.w, it.dpi), px_to_mm(page_rect.h, it.dpi)],
                }
            })
            .collect()
    }

    pub fn plan_for(&self, id: PageId) -> Result<PagePlan> {
        self.page_analysis(id)?;
        self.plan()
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| anyhow!("no plan for page {id}"))
    }

    // ---- stage 6 ------------------------------------------------------------------------

    /// The pictures the mixed mode finds on the page of `plan` by itself (with the shape and the
    /// sensitivity of the options, and found even where they are off), as picture zones in
    /// deskewed page pixels, which can be edited; `src` is its image. Looked for at 300 DPI.
    pub fn found_picture_zones(
        &self,
        accel: &Accelerator,
        plan: &PagePlan,
        src: &SourceImage,
    ) -> Result<Vec<PictureZone>> {
        let oo = &self.options.output;
        let f = 300.0 / oo.dpi.max().max(1) as f64;
        let dpi = Dpi::new(
            ((oo.dpi.x as f64 * f).round() as u32).max(10),
            ((oo.dpi.y as f64 * f).round() as u32).max(10),
        );
        let job = self.render_job(plan, Some(dpi))?;
        self.check_render(plan.id, src, &job)?;
        let a = self.analysis(plan.id.image)?;
        let out_to_page = Affine2::scale(
            a.work_dpi as f64 / dpi.x as f64,
            a.work_dpi as f64 / dpi.y as f64,
        )
        .then(&Affine2::translate(plan.page_rect.x, plan.page_rect.y));
        let shape = match oo.picture_shape {
            PictureShape::Rectangular => PictureShape::Rectangular,
            _ => PictureShape::Free,
        };
        let found = output::found_pictures(
            accel,
            src,
            &job,
            shape,
            oo.higher_picture_sensitivity,
            box_sensitivity(shape, oo),
        );
        Ok(found
            .into_iter()
            .map(|poly| PictureZone {
                polygon: poly
                    .iter()
                    .map(|&p| {
                        let q = out_to_page.map(p);
                        [q.x, q.y]
                    })
                    .collect(),
                kind: PictureZoneKind::Picture,
            })
            .filter(PictureZone::is_valid)
            .collect())
    }

    /// Everything needed to render `plan`, at the output resolution or at `dpi`.
    pub fn render_job(&self, plan: &PagePlan, dpi: Option<Dpi>) -> Result<RenderJob> {
        let a = self.analysis(plan.id.image)?;
        let p = self.page_analysis(plan.id)?;
        let po = self.page_overrides(plan.id);
        let oo = &self.options.output;
        let out = dpi.unwrap_or(oo.dpi);

        let frame = p.frame();
        let (sx, sy) = (
            out.x as f64 / a.work_dpi as f64,
            out.y as f64 / a.work_dpi as f64,
        );
        let page_to_out =
            Affine2::translate(-plan.page_rect.x, -plan.page_rect.y).then(&Affine2::scale(sx, sy));
        let orig_to_out = a
            .geometry()
            .work()
            .xform
            .then(&frame.work_to_page())
            .then(&page_to_out);
        let size = (
            (plan.page_rect.w * sx).round().max(1.0) as u32,
            (plan.page_rect.h * sy).round().max(1.0) as u32,
        );
        let content = plan
            .has_content
            .then(|| page_to_out.map_rect_bounds(&plan.content).to_rect_outer());

        let threshold = self.page_threshold(plan.id);
        let despeckle = po.despeckle.map_or(oo.despeckle, Despeckling::level);
        let bw_zones = po
            .bw_zones
            .iter()
            .filter(|z| z.is_valid())
            .map(|z| BwArea {
                polygon: map_points(&page_to_out, &z.points()),
                delta: z.threshold_adjustment,
                despeckle: z.despeckle.map_or(despeckle, Despeckling::level),
            })
            .collect();
        let fill_zones = po
            .fill_zones
            .iter()
            .filter(|z| z.is_valid())
            .map(|z| (map_points(&page_to_out, &z.points()), z.color))
            .collect();
        let color_mode = po.color_mode.unwrap_or(oo.color_mode);
        // Only a page that is or may be mixed has pictures: the others keep their stamps.
        let shape = po.picture_shape.unwrap_or(oo.picture_shape);
        let pictures =
            matches!(color_mode, ColorMode::Mixed | ColorMode::Auto).then(|| PictureJob {
                shape,
                higher_sensitivity: oo.higher_picture_sensitivity,
                box_sensitivity: box_sensitivity(shape, oo),
                zones: po
                    .picture_zones
                    .iter()
                    .filter(|z| z.is_valid())
                    .map(|z| (map_points(&page_to_out, &z.points()), z.kind))
                    .collect(),
            });
        Ok(RenderJob {
            orig_to_out,
            size,
            content,
            outline: map_points(&page_to_out, &frame.outline_in_page()),
            dpi: (out.x, out.y),
            color_mode,
            binarize: threshold.to_params(),
            despeckle,
            morphology: oo.morphology.map(|c| c.clamp(0.0, 1.0)),
            // Turned on for one page, the illumination needs white margins there.
            white_margins: oo.white_margins || po.normalize_illumination == Some(true),
            normalize_illumination: po
                .normalize_illumination
                .unwrap_or(oo.normalize_illumination),
            fill_zones,
            // A preview at another resolution scales the radii, to look like the output.
            filters: filters::active(&oo.filters)
                .into_iter()
                .map(|s| s.scaled(out.x as f64 / oo.dpi.x.max(1) as f64))
                .collect(),
            dewarp: Some(po.dewarping.unwrap_or(oo.dewarping))
                .filter(|m| !m.is_off())
                .map(|mode| DewarpJob {
                    mode,
                    depth_perception: oo.depth_perception,
                    spine_left: mode == DewarpMode::Marginal && plan.id.sub == SubPage::Right,
                    curves: po
                        .dewarp_curves
                        .clone()
                        .filter(|_| mode == DewarpMode::Manual),
                    even_widths: oo.even_letter_widths,
                }),
            pictures,
            palette: PaletteJob::of(oo, color_mode),
            bw_zones,
        })
    }

    /// The threshold of the page `id`, with its own adjustment if it has one, else the one it
    /// gets without ([`Project::automatic_adjustment`]).
    pub fn page_threshold(&self, id: PageId) -> ThresholdSettings {
        let own = self.page_overrides(id).threshold_adjustment;
        ThresholdSettings {
            adjustment: own.unwrap_or_else(|| self.automatic_adjustment(id)),
            ..self.options.output.threshold
        }
    }

    /// The adjustment of the threshold that the page `id` gets without one of its own: the one
    /// found for it ([`PageAnalysis::light_print`]) when they are automatic, or that of the book.
    pub fn automatic_adjustment(&self, id: PageId) -> i32 {
        let threshold = &self.options.output.threshold;
        let found = self.page_analysis(id).ok().and_then(|p| p.light_print);
        found
            .filter(|_| threshold.is_auto())
            .unwrap_or(threshold.adjustment)
    }

    /// How many pages with content have an analysis of an older version, which did not look at
    /// how light their print is: they get no automatic adjustment until they are analyzed again.
    pub fn pages_of_unknown_print(&self) -> usize {
        let analyses = self.images.iter().filter_map(|i| i.analysis.as_ref());
        analyses
            .flat_map(|a| &a.pages)
            .filter(|p| p.content_box.is_some() && p.light_print.is_none())
            .count()
    }

    /// Original image pixels -> deskewed page pixels at the work resolution, and the frame of
    /// the page.
    pub fn page_transform(&self, id: PageId) -> Result<(Affine2, PageFrame)> {
        let a = self.analysis(id.image)?;
        let frame = self.page_analysis(id)?.frame();
        Ok((a.geometry().work().xform.then(&frame.work_to_page()), frame))
    }

    /// The deskewed page `id` at `dpi`, from its loaded source, gray and white outside the
    /// image; its outline in the same pixels; and the scale from page pixels at the work
    /// resolution to these.
    pub fn page_gray(
        &self,
        accel: &Accelerator,
        src: &SourceImage,
        id: PageId,
        dpi: f64,
    ) -> Result<(GrayImage, Vec<PointF>, f64)> {
        let a = self.analysis(id.image)?;
        a.check_source(src)?;
        let p = self.page_analysis(id)?;
        let (orig_to_page, frame) = self.page_transform(id)?;
        let c = dpi / a.work_dpi as f64;
        let scale = Affine2::scale(c, c);
        let inv = orig_to_page
            .then(&scale)
            .inverse()
            .context("degenerate page transform")?;
        let (w, h) = (
            (p.page_size[0] * c).ceil().max(1.0) as u32,
            (p.page_size[1] * c).ceil().max(1.0) as u32,
        );
        let gray = accel.warp_gray(&src.gray, &inv, w, h, 255);
        Ok((gray, map_points(&scale, &frame.outline_in_page()), c))
    }

    /// Ink just outside the content box of `plan` (with its padding), from the loaded source.
    pub fn ink_outside(
        &self,
        accel: &Accelerator,
        src: &SourceImage,
        plan: &PagePlan,
    ) -> Result<InkOutside> {
        if !plan.has_content {
            return Ok(InkOutside::default());
        }
        let dpi = content::CONTENT_DPI as f64;
        let (gray, outline, c) = self.page_gray(accel, src, plan.id, dpi)?;
        // What touches the page edges is the shadow or the texture of the paper edge, or the
        // background of the scanner: not ink the box would cut. Nor are punched holes, which a
        // box should leave out.
        let mut bw = content::page_without_holes(&gray, &outline);
        content::remove_what_touches_the_edges(&mut bw);
        // Specks far from the text are not either.
        scantailor_imageproc::despeckle::despeckle_in_place(
            &mut bw,
            (content::CONTENT_DPI, content::CONTENT_DPI),
            self.options.content.detection,
        );
        let r = &plan.content;
        let boxed = RectF::new(r.x * c, r.y * c, r.w * c, r.h * c).to_rect_outer();
        let px_per_mm = dpi / crate::geometry::MM_PER_INCH;
        // The first pixels out are left out: two resamplings of a tight box differ by one.
        let depth = (INK_NEAR_MM * px_per_mm).round() as u32;
        // A box set by hand leaves out what is outside it on purpose, and a printed frame is the
        // edge of the content: only text that they cut counts.
        let page = self.page_analysis(plan.id)?;
        let meant = !page.content_detected || page.frame_box.is_some();
        let found = if meant {
            content::text_outside(&bw, boxed, 2, depth)
        } else {
            content::ink_outside(&bw, boxed, 2, depth)
        };
        let [left, top, right, bottom] = found.map(|n| n as f64 / px_per_mm);
        Ok(InkOutside {
            left,
            top,
            right,
            bottom,
        })
    }

    pub fn render_page(
        &self,
        accel: &Accelerator,
        src: &SourceImage,
        plan: &PagePlan,
        dpi: Option<Dpi>,
    ) -> Result<OutputImage> {
        let job = self.render_job(plan, dpi)?;
        self.check_render(plan.id, src, &job)?;
        Ok(output::render(accel, src, &job))
    }

    /// Checks that the page `id` can be made by `job` from `src`: that this is the image
    /// analyzed, and that there is memory for the page.
    fn check_render(&self, id: PageId, src: &SourceImage, job: &RenderJob) -> Result<()> {
        self.analysis(id.image)?.check_source(src)?;
        output::check_memory(src, job)
    }

    /// `<output_dir>/<input stem><_page0003><_1L|_2R>.<ext>` ([`OutputFiles::path`]). It looks
    /// at every image: for many pages, [`Project::output_files`].
    pub fn output_path(&self, id: PageId) -> PathBuf {
        self.output_files().path(id)
    }

    /// The output files of the pages, for many of them at a time: what they are named from
    /// (the stems shared by inputs) is found once.
    pub fn output_files(&self) -> OutputFiles<'_> {
        // The pages of a file of several have names of their own.
        let mut seen = HashSet::new();
        let mut shared = HashSet::new();
        for img in &self.images {
            let key = (stem_key(img), img.page);
            if !seen.insert(key.clone()) {
                shared.insert(key.0);
            }
        }
        // Inputs of different stems whose pages would get the same name, as `scan_page0001.png`
        // and page 1 of `scan.pdf`, or `scan_1L.png` and the left page of `scan.png`, are told
        // apart the same way. Every page an image may have counts, split or not, so that the
        // names do not change with the analysis.
        const SUB_PAGES: [SubPage; 3] = [SubPage::Single, SubPage::Left, SubPage::Right];
        let mut names: HashMap<String, Option<String>> = HashMap::new();
        for (i, img) in self.images.iter().enumerate() {
            let key = stem_key(img);
            if shared.contains(&key) {
                // Its names have the index already.
                continue;
            }
            for sub in SUB_PAGES {
                let name = output_name(img, i, false, sub).to_lowercase();
                let first = names.entry(name).or_insert_with(|| key.clone());
                if *first != key {
                    shared.insert(first.clone());
                    shared.insert(key.clone());
                }
            }
        }
        // A name with an index may be that of another input: `scan_1.png` beside the second of two
        // `scan.png`. No two names are the same once none is found to be; when all have the index,
        // none is.
        loop {
            let found = shared.len();
            let mut names: HashMap<String, usize> = HashMap::new();
            for (i, img) in self.images.iter().enumerate() {
                let key = stem_key(img);
                for sub in SUB_PAGES {
                    let name = output_name(img, i, shared.contains(&key), sub).to_lowercase();
                    let first = *names.entry(name).or_insert(i);
                    if first != i {
                        shared.insert(stem_key(&self.images[first]));
                        shared.insert(key.clone());
                    }
                }
            }
            if shared.len() == found {
                break;
            }
        }
        OutputFiles {
            project: self,
            shared,
        }
    }

    /// A fingerprint of what the output file of `plan` is made of ([`OutputFiles::stamp`]).
    pub fn output_stamp(&self, plan: &PagePlan) -> Result<String> {
        self.output_files().stamp(plan)
    }

    /// Whether the output file of `plan` is the one its current settings give
    /// ([`OutputFiles::status`]).
    pub fn output_status(&self, plan: &PagePlan) -> OutputStatus {
        self.output_files().status(plan)
    }

    /// Remembers what the files of `outputs` were written from, for [`Project::output_status`].
    pub fn record_outputs(&mut self, outputs: &[OutputRecord]) {
        for o in outputs {
            if let Some(img) = self.images.get_mut(o.page.image) {
                img.written.insert(o.page.sub, o.stamp.clone());
            }
        }
    }

    /// The whole batch: analysis where missing, layout, then rendering and saving of `pages`
    /// (all when `None`), `jobs` images at a time; with `only_changed`, only of those whose
    /// output files are not up to date ([`Project::output_status`]).
    pub fn process(
        &mut self,
        accel: &Accelerator,
        pages: Option<&[PageId]>,
        only_changed: bool,
        jobs: usize,
    ) -> BatchReport {
        let errors = self.analyze(accel, None, false, jobs);
        let files = self.output_files();
        let (plans, up_to_date): (Vec<PagePlan>, Vec<PagePlan>) = self
            .plan()
            .into_iter()
            .filter(|plan| pages.is_none_or(|ps| ps.contains(&plan.id)))
            .partition(|plan| !only_changed || files.status(plan).changed());
        let mut report = self.render_pages(accel, &plans, jobs);
        self.record_outputs(&report.outputs);
        report.errors = errors.into_iter().chain(report.errors).collect();
        report.up_to_date = up_to_date.iter().map(|p| p.id).collect();
        report
    }

    /// Renders and saves the pages of `plans` (from [`Project::plan`]), `jobs` images at a
    /// time. The images must be analyzed.
    pub fn render_pages(
        &self,
        accel: &Accelerator,
        plans: &[PagePlan],
        jobs: usize,
    ) -> BatchReport {
        let mut report = BatchReport::default();
        if plans.is_empty() {
            return report;
        }
        if let Err(e) = std::fs::create_dir_all(&self.output_dir) {
            log::error!(
                "cannot create the output directory {}: {e}",
                self.output_dir.display()
            );
            report.errors.push(BatchError {
                image: usize::MAX,
                path: self.output_dir.clone(),
                page: None,
                label: None,
                stage: "output",
                error: format!("cannot create the output directory: {e}"),
            });
            return report;
        }
        let mut by_image: BTreeMap<usize, Vec<PagePlan>> = BTreeMap::new();
        for plan in plans {
            by_image
                .entry(plan.id.image)
                .or_default()
                .push(plan.clone());
        }
        let groups: Vec<(usize, Vec<PagePlan>)> = by_image.into_iter().collect();
        let (files, inputs) = (self.output_files(), self.input_files());
        let mut rest = &groups[..];
        while !rest.is_empty() {
            let (chunk, others) = rest.split_at(self.fit_in_memory(rest, jobs.max(1)));
            rest = others;
            let results: Vec<(usize, Vec<OutputRecord>, Result<()>)> = chunk
                .par_iter()
                .map(|(i, plans)| {
                    let mut records = Vec::new();
                    let r = guard(INTERNAL_ERROR, || {
                        self.render_and_save(accel, &files, &inputs, *i, plans, &mut records)
                    });
                    (*i, records, r)
                })
                .collect();
            for (i, records, r) in results {
                // The pages written before an error keep their record.
                report.outputs.extend(records);
                if let Err(e) = r {
                    log::error!("{}: {e:#}", self.images[i].name());
                    report.errors.push(BatchError::new(
                        i,
                        &self.images[i],
                        "output",
                        format!("{e:#}"),
                    ));
                }
            }
        }
        report
    }

    /// How many of the first images of `groups` to work on at the same time: `jobs`, or fewer
    /// (one at least) when there is no memory for the pages of so many.
    fn fit_in_memory(&self, groups: &[(usize, Vec<PagePlan>)], jobs: usize) -> usize {
        let most = jobs.min(groups.len());
        let mut needed = 0u64;
        for (n, (image, plans)) in groups[..most].iter().enumerate() {
            let Some(a) = &self.images[*image].analysis else {
                continue;
            };
            // The image, in gray and perhaps in color, and its largest page.
            let bytes = if a.color { 4 } else { 1 };
            let source = u64::from(a.width) * u64::from(a.height) * bytes;
            let page = plans.iter().map(|plan| {
                let own = self.page_overrides(plan.id).color_mode;
                let mode = own.unwrap_or(self.options.output.color_mode);
                output::working_memory(plan.output_size, mode, a.color)
            });
            needed = needed
                .saturating_add(source)
                .saturating_add(page.max().unwrap_or(0));
            if n > 0 && !memory::is_available(needed) {
                log::debug!("memory for the pages of {n} image(s) at a time");
                return n;
            }
        }
        most
    }

    /// Renders and saves the pages `plans` of image `idx`, adding the record of each page
    /// written to `records`, up to the first error.
    fn render_and_save(
        &self,
        accel: &Accelerator,
        files: &OutputFiles,
        inputs: &InputFiles,
        idx: usize,
        plans: &[PagePlan],
        records: &mut Vec<OutputRecord>,
    ) -> Result<()> {
        let img = self.image(idx)?;
        let src = img.load()?;
        let oo = &self.options.output;
        for plan in plans {
            let t = Instant::now();
            let path = files.path(plan.id);
            inputs.check("the output", &path)?;
            let stamp = files.stamp(plan)?;
            let job = self.render_job(plan, None)?;
            self.check_render(plan.id, &src, &job)?;
            let (rendered, detection) = output::render_with_colors(accel, &src, &job);
            if let Some(d) = &detection {
                log::debug!("{}: {:?} {:?}", plan.id, d.colors, d.evidence);
            }
            io::save_image(
                &rendered,
                &path,
                oo.format,
                Dpi::new(job.dpi.0, job.dpi.1),
                oo.tiff_compression,
            )?;
            let (width, height) = rendered.size();
            let ink_outside = self.ink_outside(accel, &src, plan)?;
            let warnings = ink_outside.warnings();
            for w in &warnings {
                log::warn!("{}: {w}", plan.id);
            }
            let millis = t.elapsed().as_millis() as u64;
            log::info!(
                "{} -> {} ({width}x{height}, {} ms)",
                plan.id,
                path.display(),
                millis
            );
            records.push(OutputRecord {
                page: plan.id,
                input: img.path.clone(),
                input_page: img.page,
                output: path,
                kind: rendered.kind(),
                colors: detection.map(|d| d.colors),
                width,
                height,
                millis,
                warnings,
                ink_outside,
                stamp,
            });
        }
        Ok(())
    }

    // ---- PDF ------------------------------------------------------------------------------

    /// The pages (of `pages` only, when given) whose output files exist, in the order of the
    /// book, for [`write_pdf`]; and those left out: pages not written yet, and images not
    /// analyzed yet (their pages are not known). A file that may not be the one the current
    /// settings give is taken, with a warning.
    pub fn pdf_sources(&self, pages: Option<&[PageId]>) -> (Vec<PdfSource>, Vec<PdfSkipped>) {
        let wanted = |id: PageId| pages.is_none_or(|ps| ps.contains(&id));
        let files = self.output_files();
        let mut sources = Vec::new();
        let mut skipped = Vec::new();
        for (i, img) in self.images.iter().enumerate() {
            let id = PageId {
                image: i,
                sub: SubPage::Single,
            };
            if img.analysis.is_none() && pages.is_none_or(|ps| ps.iter().any(|p| p.image == i)) {
                skipped.push(PdfSkipped {
                    page: id,
                    file: img.path.clone(),
                    cause: SkipCause::NotAnalyzed,
                    reason: "not analyzed yet".into(),
                });
            }
        }
        for plan in self.plan().into_iter().filter(|p| wanted(p.id)) {
            let file = files.path(plan.id);
            let status = files.status(&plan);
            if !file.is_file() {
                let (cause, reason) = match status {
                    OutputStatus::NotWritten => (SkipCause::NotWritten, "not written yet"),
                    _ => (SkipCause::FileGone, "its output file is gone"),
                };
                skipped.push(PdfSkipped {
                    page: plan.id,
                    file,
                    cause,
                    reason: reason.into(),
                });
                continue;
            }
            let warning = match status {
                OutputStatus::Outdated => {
                    Some("written with other settings: the file is out of date")
                }
                OutputStatus::NotWritten => {
                    Some("not written from this project: the file may come from other settings")
                }
                OutputStatus::Missing | OutputStatus::UpToDate => None,
            };
            sources.push(PdfSource {
                page: plan.id,
                file,
                warning: warning.map(String::from),
                ocr: self.ocr_settings(&plan),
            });
        }
        skipped.sort_by_key(|s| s.page);
        (sources, skipped)
    }

    /// The settings of OCR of the page of `plan`, with its areas in the pixels of its output
    /// file, before any dewarping.
    fn ocr_settings(&self, plan: &PagePlan) -> OcrSettings {
        let po = self.page_overrides(plan.id);
        let out = self.options.output.dpi;
        let page_to_out = self.analysis(plan.id.image).ok().map(|a| {
            Affine2::translate(-plan.page_rect.x, -plan.page_rect.y).then(&Affine2::scale(
                out.x as f64 / a.work_dpi as f64,
                out.y as f64 / a.work_dpi as f64,
            ))
        });
        let placed = |points: Vec<PointF>| page_to_out.as_ref().map(|to| map_points(to, &points));
        OcrSettings {
            languages: po.ocr_languages.clone(),
            ignore: po
                .ocr_ignore_zones
                .iter()
                .filter(|z| z.is_valid())
                .filter_map(|z| placed(z.points()))
                .collect(),
            rotation: po.ocr_rotation.unwrap_or_default(),
            areas: po
                .ocr_zones
                .iter()
                .filter(|z| z.is_valid())
                .filter_map(|z| {
                    Some(OcrArea {
                        polygon: placed(z.points())?,
                        rotation: z.rotation,
                    })
                })
                .collect(),
            skip_drawings: po
                .ocr_skip_drawings
                .unwrap_or(self.options.pdf.ocr_skip_drawings),
        }
    }

    /// Takes the areas OCR ignores or reads apart where the dewarping took them in the output
    /// files; the curves are found again, from the images of the pages.
    fn dewarp_ocr_areas(&self, sources: &mut [PdfSource]) -> Result<()> {
        let has_areas = |s: &PdfSource| !s.ocr.ignore.is_empty() || !s.ocr.areas.is_empty();
        if !sources.iter().any(has_areas) {
            return Ok(());
        }
        let accel = Accelerator::cpu();
        let plans = self.plan();
        for s in sources.iter_mut().filter(|s| has_areas(s)) {
            let Some(plan) = plans.iter().find(|p| p.id == s.page) else {
                continue;
            };
            let job = self.render_job(plan, None)?;
            if job.dewarp.is_none() {
                continue;
            }
            let src = self.images[s.page.image].load()?;
            self.check_render(plan.id, &src, &job)?;
            let mut areas = s.ocr.ignore.clone();
            areas.extend(s.ocr.areas.iter().map(|a| a.polygon.clone()));
            let mut areas = output::dewarped_polygons(&accel, &src, &job, &areas);
            let apart = areas.split_off(s.ocr.ignore.len());
            s.ocr.ignore = areas;
            for (area, polygon) in s.ocr.areas.iter_mut().zip(apart) {
                area.polygon = polygon;
            }
        }
        Ok(())
    }

    /// Writes the output files of the pages (of `pages` only, when given) to the PDF file
    /// `path`, in the order of the book, with [`ProcessingOptions::pdf`]; the pages without an
    /// output file are left out, with a warning ([`Project::pdf_sources`]). With OCR on, the
    /// text of the pages is read by Tesseract ([`TesseractOcr`]), which must be installed with
    /// the languages wanted, those of single pages too ([`PageOverrides::ocr_languages`]). `progress` is that of [`write_pdf`].
    pub fn export_pdf(
        &self,
        path: &Path,
        pages: Option<&[PageId]>,
        jobs: usize,
        progress: &mut dyn FnMut(PdfStep, usize, usize) -> bool,
    ) -> Result<PdfReport> {
        self.input_files().check("the PDF", path)?;
        let (mut sources, mut skipped) = self.pdf_sources(pages);
        for s in &skipped {
            log::warn!("{}: {}; left out of the PDF", s.page, s.reason);
        }
        for s in &sources {
            if let Some(w) = &s.warning {
                log::warn!("{}: {w}", s.page);
            }
        }
        if sources.is_empty() {
            bail!("no page has an output file yet: write the pages before making a PDF");
        }
        let ocr = if self.options.pdf.ocr {
            let ocr = TesseractOcr::new(&self.options.pdf.ocr_languages)
                .context("cannot read the text of the pages")?;
            check_page_languages(&ocr, &mut sources)?;
            self.dewarp_ocr_areas(&mut sources)
                .context("cannot place the areas of OCR")?;
            Some(ocr)
        } else {
            None
        };
        let mut report = write_pdf(
            &sources,
            path,
            &self.options.pdf,
            self.options.output.dpi,
            jobs,
            ocr.as_ref().map(|o| o as &dyn Recognizer),
            progress,
        )?;
        skipped.append(&mut report.skipped);
        skipped.sort_by_key(|s| s.page);
        report.skipped = skipped;
        log::info!(
            "{} page(s) written to {} ({} KiB)",
            report.pages.len(),
            path.display(),
            report.bytes.div_ceil(1024)
        );
        if let Some(o) = &report.ocr {
            log::info!(
                "text: {} word(s); {} page(s) read by {} ({}), {} kept from before, {} unread",
                o.words,
                o.recognized,
                o.engine,
                o.languages,
                o.cached,
                o.failed
            );
            if o.dropped_words > 0 || o.drawings > 0 {
                log::info!(
                    "left out of the text: {} unsure word(s), {} drawing(s)",
                    o.dropped_words,
                    o.drawings
                );
            }
            if o.unsure_words > 0 {
                log::info!(
                    "{} of the words are in lines read with a confidence under {LIKELY_NOISE} %: \
                     most are bits of pictures and stains",
                    o.unsure_words
                );
            }
        }
        Ok(report)
    }
}

/// Checks that Tesseract has the languages of the pages of `sources` with their own, before
/// any page is read; a page whose languages are those of `ocr` needs none of its own.
fn check_page_languages(ocr: &TesseractOcr, sources: &mut [PdfSource]) -> Result<()> {
    let mut checked: BTreeMap<String, String> = BTreeMap::new();
    for s in sources {
        let Some(l) = s.ocr.languages.take() else {
            continue;
        };
        let known = match checked.get(&l) {
            Some(k) => k.clone(),
            None => {
                let k = ocr
                    .tesseract
                    .check_languages(&l)
                    .with_context(|| format!("cannot read the text of page {}", s.page))?;
                checked.insert(l, k.clone());
                k
            }
        };
        s.ocr.languages = Some(known).filter(|k| *k != ocr.languages);
    }
    Ok(())
}

/// An image whose width / height differs from that of most images, by more than
/// [`ASPECT_TOLERANCE`]: often a scan in the wrong orientation.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct AspectOutlier {
    pub image: usize,
    /// Width / height of the oriented image, in physical units.
    pub aspect: f64,
    /// The median of the images.
    pub median: f64,
}

impl AspectOutlier {
    pub fn message(&self) -> String {
        format!(
            "width/height is {:.2} where most images have {:.2}: check its orientation",
            self.aspect, self.median
        )
    }
}

/// How much the width / height of an image may differ from the median (as a factor) before
/// it is reported.
pub const ASPECT_TOLERANCE: f64 = 1.2;

/// The images whose width / height differs from the median of all by more than
/// [`ASPECT_TOLERANCE`]. `aspects`: image index, width / height of the oriented image, and
/// whether the orientation of the image is known (set by hand, or detected in its text): those
/// are not reported. With fewer than three images there is no majority, and nothing is
/// reported.
pub fn aspect_outliers(
    aspects: impl IntoIterator<Item = (usize, f64, bool)>,
) -> Vec<AspectOutlier> {
    let all: Vec<(usize, f64, bool)> = aspects
        .into_iter()
        .filter(|a| a.1.is_finite() && a.1 > 0.0)
        .collect();
    if all.len() < 3 {
        return Vec::new();
    }
    let mut sorted: Vec<f64> = all.iter().map(|a| a.1).collect();
    sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] * sorted[n / 2]).sqrt()
    };
    all.into_iter()
        .filter(|&(_, aspect, own)| {
            let ratio = aspect / median;
            !own && !(1.0 / ASPECT_TOLERANCE..=ASPECT_TOLERANCE).contains(&ratio)
        })
        .map(|(image, aspect, _)| AspectOutlier {
            image,
            aspect,
            median,
        })
        .collect()
}

/// The oriented image (W space scaled to `dpi`), grayscale.
pub fn oriented_gray(src: &SourceImage, geom: &ImageGeometry, dpi: f64) -> GrayImage {
    let o = geom.oriented(dpi);
    if o.scaled_size == src.gray.size() {
        rotate_orthogonal_gray(&src.gray, geom.quarter_turns)
    } else {
        rotate_orthogonal_gray(
            &scale_to_gray(&src.gray, o.scaled_size.0, o.scaled_size.1),
            geom.quarter_turns,
        )
    }
}

#[cfg(test)]
mod tests {
    use scantailor_imageproc::binarize::ThresholdMethod;
    use scantailor_imageproc::despeckle::DespeckleLevel;

    use super::*;

    #[test]
    fn dpi_is_estimated_for_images_smaller_than_a_page() {
        // A magazine page of 840 x 1200 pixels: about 100 DPI.
        assert_eq!(estimate_dpi((840, 1200)), Dpi::square(100));
        // A spread of two such pages.
        assert_eq!(estimate_dpi((1680, 1200)), Dpi::square(100));
        // An A4 page at 300 DPI.
        assert_eq!(estimate_dpi((2480, 3508)), Dpi::square(300));
    }

    #[test]
    fn page_ids_round_trip() {
        for s in ["0", "12L", "3R"] {
            assert_eq!(s.parse::<PageId>().unwrap().to_string(), s);
        }
        assert_eq!(
            "7l".parse::<PageId>().unwrap(),
            PageId {
                image: 7,
                sub: SubPage::Left
            }
        );
        assert!("L".parse::<PageId>().is_err() && "3X".parse::<PageId>().is_err());
    }

    #[test]
    fn output_names() {
        let p = Project::new(
            &[
                PathBuf::from("a/001.png"),
                PathBuf::from("b/001.tif"),
                PathBuf::from("c/002.jpg"),
                PathBuf::from("d/Abc.png"),
                PathBuf::from("e/aBC.png"),
            ],
            Path::new("out"),
            ProcessingOptions::default(),
        );
        let files = p.output_files();
        let name = |i, sub| {
            let id = PageId { image: i, sub };
            let path = p.output_path(id);
            assert_eq!(files.path(id), path);
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name(0, SubPage::Single), "001_0.tif");
        assert_eq!(name(1, SubPage::Left), "001_1_1L.tif");
        assert_eq!(name(2, SubPage::Right), "002_2R.tif");
        // Stems that differ in case only are shared too.
        assert_eq!(name(3, SubPage::Single), "Abc_3.tif");
        assert_eq!(name(4, SubPage::Single), "aBC_4.tif");
    }

    /// The names of the output files of every page the images may have, by image.
    fn names_of(inputs: &[InputImage]) -> Vec<[String; 3]> {
        let p = Project::new(inputs, Path::new("out"), ProcessingOptions::default());
        let files = p.output_files();
        let name = |image, sub| {
            let path = files.path(PageId { image, sub });
            path.file_name().unwrap().to_string_lossy().to_lowercase()
        };
        (0..inputs.len())
            .map(|i| [SubPage::Single, SubPage::Left, SubPage::Right].map(|sub| name(i, sub)))
            .collect()
    }

    #[test]
    fn no_two_pages_have_the_same_output_file() {
        // The index told the two `scan.png` apart, and gave the second the name of `scan_1.png`:
        // one of the two pages was lost.
        let inputs = ["a/scan.png", "b/scan.png", "b/scan_1.png"];
        let names = names_of(&inputs.map(|p| InputImage::from(PathBuf::from(p))));
        let whole: Vec<&str> = names.iter().map(|n| n[0].as_str()).collect();
        assert_eq!(whole, ["scan_0.tif", "scan_1.tif", "scan_1_2.tif"]);
        // Whatever the names of the inputs, that hold what is added to them.
        let stems = [
            "s",
            "s_0",
            "s_1",
            "s_2",
            "s_1_2",
            "S_1",
            "s_1L",
            "s_2R",
            "s_1_1L",
            "s_page0001",
            "s_page0002_1L",
            "s_1_page0001",
            "s_1_page0002",
        ];
        let mut seed = 7u64;
        let mut random = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for _ in 0..3000 {
            let inputs: Vec<InputImage> = (0..2 + random(6))
                .map(|i| {
                    let path = format!("{i}/{}.tif", stems[random(stems.len())]);
                    let page = [None, None, Some(1), Some(2)][random(4)];
                    InputImage::new(path, page)
                })
                .collect();
            let mut all: Vec<String> = names_of(&inputs).into_iter().flatten().collect();
            let n = all.len();
            all.sort();
            all.dedup();
            assert_eq!(all.len(), n, "{inputs:?}");
        }
    }

    #[test]
    fn paths_seen_from_a_folder() {
        let from = |base: &str, path: &str| {
            path_from(&absolute(Path::new(base)), &absolute(Path::new(path)))
        };
        assert_eq!(from("book/scans", "book/out/p1.tif"), "../out/p1.tif");
        assert_eq!(from("book", "book/p1.tif"), "p1.tif");
        assert_eq!(from("book/a/b", "book/p1.tif"), "../../p1.tif");
        if cfg!(windows) {
            assert_eq!(from("Book/scans", "book/Out/p1.tif"), "../Out/p1.tif");
            assert_eq!(from("C:/book", "D:/out/p1.tif"), "D:\\out\\p1.tif");
        }
    }

    /// A project with one image, a spread of two pages, analyzed, in a folder of its own.
    fn analyzed_spread(name: &str) -> (PathBuf, Project) {
        let dir = std::env::temp_dir().join(format!("st-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let page = OutputImage::Gray(crate::sample::spread(72, 0.0, false).to_gray());
        let scan = dir.join("scan.png");
        let none = crate::io::TiffCompression::None;
        io::save_image(&page, &scan, io::OutputFormat::Png, Dpi::square(72), none).unwrap();
        let mut p = Project::new(&[scan], &dir.join("out"), ProcessingOptions::default());
        p.options.output.dpi = Dpi::square(72);
        let errors = p.analyze(&Accelerator::cpu(), None, false, 1);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(p.analysis(0).unwrap().pages.len(), 2);
        (dir, p)
    }

    const LEFT: PageId = PageId {
        image: 0,
        sub: SubPage::Left,
    };

    /// The automatic adjustment is the one found for each page, of the global threshold only; a
    /// page's own comes first. What an area does not say is as on its page.
    #[test]
    fn black_and_white_settings_of_a_page() {
        let (dir, mut p) = analyzed_spread("bw");
        let version = p.file_version();
        assert!(version < 15);
        let right = PageId {
            sub: SubPage::Right,
            ..LEFT
        };
        let pages = &mut p.images[0].analysis.as_mut().unwrap().pages;
        // What the analysis of an older version does not know.
        (pages[0].light_print, pages[1].light_print) = (Some(40), None);
        assert_eq!(p.pages_of_unknown_print(), 1);
        p.options.output.threshold.adjustment = 5;
        let adjustments = |p: &Project| [LEFT, right].map(|id| p.page_threshold(id).adjustment);
        assert_eq!(adjustments(&p), [5, 5]);
        p.options.output.threshold.auto = true;
        assert_eq!(adjustments(&p), [40, 5]);
        assert_eq!(p.file_version(), 15);
        p.options.output.threshold.method = ThresholdMethod::Sauvola;
        assert_eq!(adjustments(&p), [5, 5]);
        p.options.output.threshold = ThresholdSettings {
            auto: true,
            ..Default::default()
        };
        let own = PageOverrides {
            threshold_adjustment: Some(-10),
            ..Default::default()
        };
        p.set_page_overrides(LEFT, own).unwrap();
        assert_eq!(adjustments(&p), [-10, 0]);

        p.options.output.threshold.auto = false;
        assert_eq!(p.file_version(), version);
        let zone = |threshold_adjustment, despeckle| BwZone {
            polygon: vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]],
            threshold_adjustment,
            despeckle,
        };
        let settings = PageOverrides {
            threshold_adjustment: Some(7),
            despeckle: Some(Despeckling::Off),
            bw_zones: vec![
                zone(Some(30), None),
                zone(None, Some(Despeckling::Aggressive)),
                BwZone {
                    polygon: vec![[1.0, 1.0]],
                    ..zone(Some(1), None)
                },
            ],
            ..Default::default()
        };
        p.set_page_overrides(LEFT, settings.clone()).unwrap();
        assert_eq!(p.file_version(), 15);
        let job = |p: &Project, id| p.render_job(&p.plan_for(id).unwrap(), None).unwrap();
        let left = job(&p, LEFT);
        assert_eq!((left.binarize.delta, left.despeckle), (7, None));
        let areas: Vec<_> = left
            .bw_zones
            .iter()
            .map(|z| (z.delta, z.despeckle))
            .collect();
        assert_eq!(
            areas,
            [(Some(30), None), (None, Some(DespeckleLevel::Aggressive))]
        );
        assert_eq!(job(&p, right).despeckle, p.options.output.despeckle);
        // In the file of the project.
        let file = dir.join("book.json");
        p.save(&file).unwrap();
        let read = Project::load(&file).unwrap();
        assert_eq!(read.page_overrides(LEFT), settings);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The areas OCR ignores are in the pixels of the output file, from its corner.
    #[test]
    fn ocr_settings_of_a_page() {
        let (dir, mut p) = analyzed_spread("ocr");
        let plan = p.plan_for(LEFT).unwrap();
        assert_eq!(p.ocr_settings(&plan), OcrSettings::default());
        let r = plan.page_rect;
        let zone = |polygon: Vec<[f64; 2]>| OcrIgnoreZone { polygon };
        let settings = PageOverrides {
            ocr_languages: Some("por".into()),
            ocr_ignore_zones: vec![
                zone(vec![[r.x, r.y], [r.x + 10.0, r.y], [r.x, r.y + 20.0]]),
                zone(vec![[0.0, 0.0]]),
            ],
            ..Default::default()
        };
        p.set_page_overrides(LEFT, settings).unwrap();
        p.options.output.dpi = Dpi::square(144);
        let plan = p.plan_for(LEFT).unwrap();
        let ocr = p.ocr_settings(&plan);
        assert_eq!(ocr.languages.as_deref(), Some("por"));
        assert_eq!(ocr.ignore.len(), 1, "one is no area");
        let scale = 144.0 / p.analysis(0).unwrap().work_dpi as f64;
        let (dx, dy) = (r.x - plan.page_rect.x, r.y - plan.page_rect.y);
        let corner = ocr.ignore[0][1];
        assert!((corner.x - (dx + 10.0) * scale).abs() < 1e-6, "{corner:?}");
        assert!((corner.y - dy * scale).abs() < 1e-6, "{corner:?}");
        assert!(ocr.rotation.is_none() && ocr.areas.is_empty() && !ocr.skip_drawings);
        // Text on its side, areas read apart, and the drawings left out in all pages but one.
        p.options.pdf.ocr_skip_drawings = true;
        let area = |polygon: Vec<[f64; 2]>, rotation: Orientation| OcrZone { polygon, rotation };
        let settings = PageOverrides {
            ocr_rotation: Some(Orientation::Right),
            ocr_zones: vec![
                area(vec![[0.0, 0.0]], Orientation::None),
                area(
                    vec![[r.x, r.y], [r.x + 10.0, r.y], [r.x, r.y + 20.0]],
                    Orientation::Left,
                ),
            ],
            ..Default::default()
        };
        p.set_page_overrides(LEFT, settings.clone()).unwrap();
        let turned = p.ocr_settings(&p.plan_for(LEFT).unwrap());
        assert_eq!(turned.rotation, Orientation::Right);
        assert_eq!(turned.areas.len(), 1);
        assert_eq!(turned.areas[0].rotation, Orientation::Left);
        assert_eq!(turned.areas[0].polygon[1], corner);
        assert!(turned.skip_drawings);
        let keeps = PageOverrides {
            ocr_skip_drawings: Some(false),
            ..settings
        };
        p.set_page_overrides(LEFT, keeps).unwrap();
        assert!(!p.ocr_settings(&p.plan_for(LEFT).unwrap()).skip_drawings);
        let right = PageId {
            sub: SubPage::Right,
            ..LEFT
        };
        assert!(p.ocr_settings(&p.plan_for(right).unwrap()).skip_drawings);
        let empty = PageOverrides {
            ocr_languages: Some(" + ".into()),
            ..Default::default()
        };
        assert!(empty.check().is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_analyses_are_made_again() {
        use serde_json::json;
        let (dir, mut p) = analyzed_spread("damaged");
        let settings = PageOverrides {
            color_mode: Some(ColorMode::Mixed),
            ..Default::default()
        };
        p.set_page_overrides(LEFT, settings).unwrap();
        let file = dir.join("book.json");
        p.save(&file).unwrap();
        assert_eq!(Project::load(&file).unwrap(), p);
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let load = |at: &str, to: serde_json::Value| {
            let mut json = saved.clone();
            let v = json.pointer_mut(&format!("/images/0/analysis/{at}"));
            *v.unwrap_or_else(|| panic!("no {at}")) = to;
            std::fs::write(&file, json.to_string()).unwrap();
            Project::load(&file).unwrap()
        };
        let (width, work) = (
            p.analysis(0).unwrap().width,
            p.analysis(0).unwrap().work_size,
        );
        let far = json!({"type": "two_pages", "split": {"top": 1e300, "bottom": 0.5}});
        for (at, to) in [
            ("width", json!(0)),
            ("height", json!(u32::MAX)),
            ("dpi", json!({"x": 0, "y": 0})),
            ("work_dpi", json!(0)),
            ("work_dpi", json!(4_000_000_000u32)),
            ("work_size", json!([0, 0])),
            ("split", far),
            ("pages", json!([])),
            ("pages/1/sub", json!("left")),
            ("pages/1/sub", json!("single")),
            ("pages/0/outline", json!([])),
            ("pages/0/outline/2/x", json!(work[0] + 2)),
            ("pages/0/rotation", json!(1e9)),
            ("pages/0/page_size/0", json!(0.0)),
            ("pages/0/page_size/1", json!(1e9)),
            ("pages/0/content_box/w", json!(-5.0)),
            ("pages/0/content_box/x", json!(-1e7)),
            ("pages/1/content_box/h", json!(1e12)),
        ] {
            let mut q = load(at, to);
            assert!(q.images[0].analysis.is_none(), "{at}");
            // What the user set is still there, and the image is analyzed as it was.
            assert_eq!(q.images[0].pages, p.images[0].pages);
            if at == "width" {
                assert!(q.analyze(&Accelerator::cpu(), None, false, 1).is_empty());
                assert_eq!(q.analysis(0).unwrap(), p.analysis(0).unwrap());
            }
        }
        // Numbers a little off, or that say nothing of the size of the page, are no damage.
        for (at, to) in [
            ("pages/0/outline/2/x", json!(work[0] as f64 / 2.0 + 0.5)),
            ("pages/0/skew/confidence", json!(0.0)),
            ("color", json!(true)),
        ] {
            assert!(load(at, to).images[0].analysis.is_some(), "{at} {width}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn page_settings_that_no_page_can_have_are_refused() {
        use serde_json::json;
        let (dir, mut p) = analyzed_spread("settings");
        let good = PageOverrides {
            content_box: Some([10.0, 10.0, 50.0, 50.0]),
            margins: Some(Margins::uniform(Margins::MAX_MM)),
            rotation: Some(90.0),
            ..Default::default()
        };
        p.set_page_overrides(LEFT, good).unwrap();
        let file = dir.join("book.json");
        p.save(&file).unwrap();
        assert!(Project::load(&file).is_ok());
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        for (at, to, why) in [
            ("content_box", json!([10, 10, -50, 50]), "positive width"),
            ("content_box", json!([10, 10, 50, 0]), "positive width"),
            (
                "margins/left",
                json!(-1),
                "margins cannot be negative (left: -1)",
            ),
            (
                "margins/bottom",
                json!(1e7),
                "margins cannot be wider than 1000 mm",
            ),
        ] {
            let mut json = saved.clone();
            *json
                .pointer_mut(&format!("/images/0/pages/left/{at}"))
                .unwrap() = to;
            std::fs::write(&file, json.to_string()).unwrap();
            let e = format!("{:#}", Project::load(&file).unwrap_err());
            assert!(e.contains("page 0L (") && e.contains("scan.png"), "{e}");
            assert!(e.contains(why), "{e}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_boxes_outside_the_page() {
        let (dir, mut p) = analyzed_spread("outside");
        let [w, h] = p.page_analysis(LEFT).unwrap().page_size;
        let check = |p: &Project, b: [f64; 4], rotation: Option<f64>| {
            let o = PageOverrides {
                content_box: Some(b),
                rotation,
                ..Default::default()
            };
            p.check_content_box(LEFT, &o).map_err(|e| e.to_string())
        };
        assert_eq!(check(&p, [10.0, 10.0, 50.0, 50.0], None), Ok(()));
        // A part of it is on the page.
        assert_eq!(check(&p, [-10.0, h - 1.0, 50.0, 50.0], None), Ok(()));
        for b in [
            [w + 5.0, 10.0, 50.0, 50.0],
            [10.0, h + 5.0, 50.0, 50.0],
            [-60.0, 10.0, 50.0, 50.0],
        ] {
            let e = check(&p, b, None).unwrap_err();
            assert!(e.contains("outside the page"), "{e}");
        }
        // Lying on its side, the page is as wide as it was high.
        assert!(h > w + 10.0);
        let right = [w + 5.0, 10.0, 50.0, 50.0];
        assert_eq!(check(&p, right, Some(90.0)), Ok(()));
        // The option of all pages: the page is blank.
        p.options.content.manual_box = Some([w * 3.0, 10.0, 50.0, 50.0]);
        assert!(p.analyze(&Accelerator::cpu(), None, true, 1).is_empty());
        assert!(!p.plan()[0].has_content);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_image_changed_since_its_analysis_is_not_rendered() {
        let (dir, mut p) = analyzed_spread("changed");
        let accel = Accelerator::cpu();
        let plan = p.plan()[0].clone();
        let src = p.images[0].load().unwrap();
        assert!(p.render_page(&accel, &src, &plan, None).is_ok());

        let page = OutputImage::Gray(crate::sample::spread(80, 0.0, false).to_gray());
        let none = crate::io::TiffCompression::None;
        let png = io::OutputFormat::Png;
        io::save_image(&page, &p.images[0].path, png, Dpi::square(72), none).unwrap();
        let src = p.images[0].load().unwrap();
        let mut ink = p.clone();
        ink.options.output.color_mode = ColorMode::Mixed;
        for (what, e) in [
            ("page", p.render_page(&accel, &src, &plan, None).err()),
            (
                "pictures",
                ink.found_picture_zones(&accel, &plan, &src).err(),
            ),
            ("ink", p.ink_outside(&accel, &src, &plan).err()),
            (
                "analysis",
                crate::preview::analysis_overlay(&p, &accel, 0, &src, 400).err(),
            ),
        ] {
            let e = format!("{:#}", e.unwrap_or_else(|| panic!("no error: {what}")));
            assert!(e.contains("it needs a new analysis"), "{what}: {e}");
        }
        let report = p.process(&accel, None, false, 1);
        assert!(report.outputs.is_empty() && report.errors.len() == 1);
        let e = &report.errors[0].error;
        let size = format!("{}x{} pixels", src.width(), src.height());
        assert!(e.contains(&size) && e.contains("a new analysis"), "{e}");

        assert!(p.analyze(&accel, None, true, 1).is_empty());
        let report = p.process(&accel, None, false, 1);
        assert_eq!((report.outputs.len(), report.errors.len()), (2, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pages_and_images_too_large_for_memory_are_errors() {
        let (dir, mut p) = analyzed_spread("large");
        let accel = Accelerator::cpu();
        p.options.page_layout.margins = Margins::uniform(Margins::MAX_MM);
        p.options.output.dpi = Dpi::square(2400);
        p.options.check().unwrap();
        let report = p.process(&accel, None, false, 1);
        assert_eq!(report.errors.len(), 1);
        let e = &report.errors[0].error;
        assert!(e.contains("a page of") && e.contains("its margins"), "{e}");

        // An image taken for one of 10 DPI: its copy at 300 DPI would have 900 times its pixels.
        let mut src = p.images[0].load().unwrap();
        src.gray = GrayImage::filled(3000, 3000, 255);
        p.options.force_input_dpi = Some(Dpi::square(10));
        let e = p.analyze_source(0, &src, &accel).unwrap_err();
        let e = format!("{e:#}");
        assert!(e.contains("at 10 DPI the image has 7620x7620 mm"), "{e}");
        assert!(e.contains("a copy at 300 DPI of 90000x90000 pixels"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fewer_images_at_a_time_when_their_pages_do_not_fit_in_memory() {
        let (dir, p) = analyzed_spread("fit");
        let plans = p.plan();
        let mut groups = vec![(0, plans.clone()); 5];
        assert_eq!(p.fit_in_memory(&groups, 3), 3);
        assert_eq!(p.fit_in_memory(&groups[..2], 3), 2);
        // The largest page of an image counts, and the first image is always worked on.
        let mut huge = plans;
        huge[1].output_size = [u32::MAX; 2];
        groups[2].1 = huge;
        assert_eq!(p.fit_in_memory(&groups, 5), 2);
        assert_eq!(p.fit_in_memory(&groups[2..], 3), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_written_by_older_versions_are_up_to_date() {
        let (dir, mut p) = analyzed_spread("stamps");
        let report = p.process(&Accelerator::cpu(), None, false, 1);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let plan = p.plan()[0].clone();
        let [new, old] = p.output_files().stamps(&plan).unwrap();
        assert_ne!(new, old);
        for (stamp, status) in [
            (new, OutputStatus::UpToDate),
            (old, OutputStatus::UpToDate),
            ("0".repeat(16), OutputStatus::Outdated),
        ] {
            p.images[0].written.insert(plan.id.sub, stamp);
            assert_eq!(p.output_status(&plan), status);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stamps_leave_out_the_settings_older_versions_did_not_have() {
        let (dir, mut p) = analyzed_spread("made-with");
        let plan = p.plan_for(LEFT).unwrap();
        let text = |p: &Project| p.output_files().made_with(&plan).unwrap();
        let old = text(&p);
        for name in [
            "auto:",
            "bw_zones",
            "filters",
            "dewarp",
            "pictures",
            "palette",
            "posterize",
            "morphology",
        ] {
            assert!(!old.contains(name), "{name} in {old}");
        }
        // The automatic adjustment changes the pages that need one.
        p.options.output.threshold.auto = true;
        for (adjustment, same) in [(None, true), (Some(0), true), (Some(40), false)] {
            p.images[0].analysis.as_mut().unwrap().pages[0].light_print = adjustment;
            assert_eq!(text(&p) == old, same, "{adjustment:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_files_are_known_by_any_of_their_names() {
        let dir = std::env::temp_dir().join(format!("st-inputs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("fr/0001")).unwrap();
        std::fs::write(dir.join("scan.pdf"), b"%PDF").unwrap();
        let p = Project::new(
            &["scan.pdf", "gone.png", "fr/0001"].map(|f| dir.join(f)),
            &dir.join("out"),
            ProcessingOptions::default(),
        );
        let inputs = p.input_files();
        let has = |f: &str| inputs.contains(&dir.join(f));
        assert!(has("scan.pdf") && has("fr/../scan.pdf"));
        // One that is gone, and what is in the folder of a page of FineReader.
        assert!(has("gone.png") && has("fr/0001") && has("fr/0001/Image"));
        assert!(!has("scan.tif") && !has("fr/0002/Image") && !has("fr"));
        // Another name of it only where the file system takes it for one.
        assert_eq!(has("SCAN.PDF"), dir.join("SCAN.PDF").exists());
        let e = inputs.check("the PDF", &dir.join("scan.pdf")).unwrap_err();
        assert!(e.to_string().contains("would overwrite an input"), "{e}");
        // Neither a project nor a PDF is written over them.
        assert!(p.save(&dir.join("scan.pdf")).is_err());
        let mut go_on = |_: PdfStep, _: usize, _: usize| true;
        let e = p.export_pdf(&dir.join("scan.pdf"), None, 1, &mut go_on);
        assert!(e.unwrap_err().to_string().contains("would overwrite"));
        assert_eq!(std::fs::read(dir.join("scan.pdf")).unwrap(), b"%PDF");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_files_of_newer_versions_are_refused_before_being_read() {
        let tmp = std::env::temp_dir().join(format!("st-proj-ver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("book.json");
        // A later version may write values this one does not know.
        let newer = format!(
            r#"{{"version": {}, "options": {{"page_layout": {{"horizontal": "somewhere"}}}}}}"#,
            PROJECT_VERSION + 1
        );
        std::fs::write(&file, newer).unwrap();
        let err = Project::load(&file).unwrap_err();
        let e = format!("{err:#}");
        assert!(e.contains("newer version of the program"), "{e}");
        // The GUI recognizes it, to say it in the user's language.
        let newer = err.downcast_ref::<NewerProjectVersion>().unwrap();
        assert_eq!(
            (newer.path.as_path(), newer.version),
            (file.as_path(), PROJECT_VERSION + 1)
        );

        // A file of version 1 is read, and saved again in the format of this version.
        std::fs::write(
            &file,
            r#"{"version": 1, "output_dir": "out", "images": []}"#,
        )
        .unwrap();
        let p = Project::load(&file).unwrap();
        p.save(&file).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        // Without pages of files of several, version 2 holds it all.
        assert_eq!(json["version"], 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// The pages of a file of several are named as in ScanTailor (`_page0003`); the index of
    /// the image tells apart files of the same stem.
    #[test]
    fn output_names_of_pages() {
        let p = Project::new(
            &[
                InputImage::new("a/book.pdf", Some(1)),
                InputImage::new("a/book.pdf", Some(2)),
                InputImage::new("a/book.tif", None),
                InputImage::new("b/scan.tif", Some(1)),
                InputImage::new("c/Scan.pdf", Some(1)),
                InputImage::new("c/Scan.pdf", Some(12)),
            ],
            Path::new("out"),
            ProcessingOptions::default(),
        );
        let name = |i, sub| {
            let path = p.output_path(PageId { image: i, sub });
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name(0, SubPage::Single), "book_page0001.tif");
        assert_eq!(name(1, SubPage::Left), "book_page0002_1L.tif");
        assert_eq!(name(1, SubPage::Right), "book_page0002_2R.tif");
        assert_eq!(name(2, SubPage::Single), "book.tif");
        assert_eq!(name(3, SubPage::Single), "scan_3_page0001.tif");
        assert_eq!(name(4, SubPage::Single), "Scan_4_page0001.tif");
        assert_eq!(name(5, SubPage::Single), "Scan_5_page0012.tif");
        assert_eq!(p.images[1].file_name(), "book.pdf #2");
        assert_eq!(p.images[2].file_name(), "book.tif");
    }

    /// The page of an image is saved and read back; a project file without pages (of version 2)
    /// reads as files of one image.
    #[test]
    fn pages_round_trip() {
        let tmp = std::env::temp_dir().join(format!("st-proj-pages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("book.json");
        let p = Project::new(
            &[
                InputImage::new(tmp.join("book.pdf"), Some(1)),
                InputImage::new(tmp.join("book.pdf"), Some(2)),
                InputImage::new(tmp.join("cover.png"), None),
            ],
            &tmp.join("out"),
            ProcessingOptions::default(),
        );
        p.save(&file).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(json["version"], 3);
        assert_eq!(json["images"][1]["path"], "book.pdf");
        assert_eq!(json["images"][1]["page"], 2);
        assert!(json["images"][2].get("page").is_none());
        let q = Project::load(&file).unwrap();
        assert_eq!(q, p);
        assert_eq!(
            q.images[1].input(),
            InputImage::new(tmp.join("book.pdf"), Some(2))
        );

        std::fs::write(
            &file,
            r#"{"version": 2, "output_dir": "out", "images": [{"path": "a.tif"}]}"#,
        )
        .unwrap();
        let mut old = Project::load(&file).unwrap();
        assert_eq!(old.images[0].page, None);
        assert_eq!(old.file_version(), 2);
        // A filter that is off loses nothing in an older program; one that is on would.
        let knn = |coef| crate::FilterSetting::new(crate::Filter::Knn, None, coef);
        old.options.output.filters = vec![knn(0.0)];
        assert_eq!(old.file_version(), 2);
        old.options.output.filters = vec![knn(0.5)];
        assert_eq!(old.file_version(), 5);
        // So with the dewarping: of every page, a page's, or its depth.
        old.options.output.dewarping = DewarpMode::Auto;
        assert_eq!(old.file_version(), 6);
        old.options.output.dewarping = DewarpMode::Off;
        old.options.output.depth_perception = 2.5;
        assert_eq!(old.file_version(), 6);
        old.options.output.depth_perception = DEFAULT_DEPTH_PERCEPTION;
        assert_eq!(old.file_version(), 5);
        old.images[0].pages.insert(
            SubPage::Single,
            PageOverrides {
                dewarping: Some(DewarpMode::Trapezoid),
                ..Default::default()
            },
        );
        assert_eq!(old.file_version(), 6);
        // And with the pictures: their shape, their sensitivity, or a page's zones.
        old.options.output.picture_shape = PictureShape::Rectangular;
        assert_eq!(old.file_version(), 7);
        old.options.output.picture_shape = PictureShape::Free;
        old.options.output.higher_picture_sensitivity = true;
        assert_eq!(old.file_version(), 7);
        old.options.output.higher_picture_sensitivity = false;
        assert_eq!(old.file_version(), 6);
        let zone = PictureZone::rect([10.0, 20.0, 30.0, 40.0], PictureZoneKind::Text);
        old.images[0]
            .pages
            .get_mut(&SubPage::Single)
            .unwrap()
            .picture_zones
            .push(zone.clone());
        assert_eq!(old.file_version(), 7);
        // And with colored text or posterizing.
        old.options.output.text_color = TextColor::Reduced;
        assert_eq!(old.file_version(), 8);
        old.options.output.text_color = TextColor::Black;
        old.options.output.posterize = Some(Default::default());
        assert_eq!(old.file_version(), 8);
        old.options.output.posterize = None;
        assert_eq!(old.file_version(), 7);
        // And with the automatic alignment or margins.
        old.options.page_layout.horizontal = HAlign::Auto;
        assert_eq!(old.file_version(), 9);
        old.options.page_layout.horizontal = HAlign::Center;
        old.options.page_layout.auto_margins = true;
        assert_eq!(old.file_version(), 9);
        old.options.page_layout.auto_margins = false;
        assert_eq!(old.file_version(), 7);
        // And with the marginal or manual dewarping, curves set by hand, or even letters.
        old.options.output.dewarping = DewarpMode::Marginal;
        assert_eq!(old.file_version(), 10);
        old.options.output.dewarping = DewarpMode::Off;
        old.options.output.even_letter_widths = true;
        assert_eq!(old.file_version(), 10);
        old.options.output.even_letter_widths = false;
        let single = old.images[0].pages.get_mut(&SubPage::Single).unwrap();
        single.dewarp_curves = Some(DewarpCurves {
            top: vec![[0.0, 0.0], [10.0, 0.0]],
            bottom: vec![[0.0, 10.0], [10.0, 10.0]],
        });
        assert_eq!(old.file_version(), 10);
        old.images[0]
            .pages
            .get_mut(&SubPage::Single)
            .unwrap()
            .dewarp_curves = None;
        assert_eq!(old.file_version(), 7);
        // And with settings of a page for OCR.
        let single = old.images[0].pages.get_mut(&SubPage::Single).unwrap();
        single.ocr_languages = Some("por".into());
        assert_eq!(old.file_version(), 14);
        let single = old.images[0].pages.get_mut(&SubPage::Single).unwrap();
        single.ocr_languages = None;
        assert_eq!(old.file_version(), 7);
        // And with those of version 15.
        let of_page: [fn(&mut PageOverrides); 5] = [
            |o| o.ocr_rotation = Some(Orientation::Right),
            |o| o.ocr_skip_drawings = Some(true),
            |o| {
                o.ocr_zones = vec![OcrZone {
                    polygon: vec![[0.0, 0.0]; 3],
                    rotation: Orientation::Left,
                }]
            },
            |o| o.despeckle = Some(Despeckling::Off),
            |o| {
                o.bw_zones = vec![BwZone {
                    polygon: vec![[0.0, 0.0]; 3],
                    threshold_adjustment: Some(10),
                    despeckle: None,
                }]
            },
        ];
        for (n, set) in of_page.into_iter().enumerate() {
            let mut newer = old.clone();
            set(newer.images[0].pages.get_mut(&SubPage::Single).unwrap());
            assert_eq!(newer.file_version(), 15, "{n}");
        }
        let of_book: [fn(&mut ProcessingOptions); 5] = [
            |o| o.pdf.ocr_min_confidence = 50,
            |o| o.pdf.ocr_skip_drawings = true,
            |o| o.pdf.title = Some("Title".into()),
            |o| o.pdf.author = Some("Author".into()),
            |o| o.pdf.language = Some("pt-BR".into()),
        ];
        for (n, set) in of_book.into_iter().enumerate() {
            let mut newer = old.clone();
            set(&mut newer.options);
            assert_eq!(newer.file_version(), 15, "{n}");
        }
        // And with the morphology.
        old.options.output.morphology = Some(0.5);
        assert_eq!(old.file_version(), 11);
        old.options.output.morphology = None;
        assert_eq!(old.file_version(), 7);
        // And with boxes of pictures cut down.
        old.options.output.picture_box_sensitivity = 80;
        assert_eq!(old.file_version(), 12);
        old.options.output.picture_box_sensitivity = FULL_BOX_SENSITIVITY;
        assert_eq!(old.file_version(), 7);
        // And with the split at vertical lines.
        old.options.split_detection = crate::params::SplitDetection::Lines;
        assert_eq!(old.file_version(), 13);
        old.options.split_detection = crate::params::SplitDetection::Whitespace;
        assert_eq!(old.file_version(), 7);
        old.save(&file).unwrap();
        let again = Project::load(&file).unwrap();
        let page = &again.images[0].pages[&SubPage::Single];
        assert_eq!(page.dewarping, Some(DewarpMode::Trapezoid));
        assert_eq!(page.picture_zones, [zone]);
        old.images[0].pages.clear();
        old.save(&file).unwrap();
        assert_eq!(
            Project::load(&file).unwrap().options.output.filters,
            [knn(0.5)]
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// A scanned PDF, a multi-page TIFF and a comic book archive go through the whole pipeline
    /// page by page, at the resolution of the PDF's page, of the TIFF's and of the images in the
    /// archive.
    #[test]
    fn pages_of_files_are_processed() {
        use crate::pdf::testing::*;
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("st-proj-pdf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let spread = crate::sample::spread(150, 0.0, false).to_gray();
        let (w, h) = spread.size();

        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        z.write_all(spread.data()).unwrap();
        let data = z.finish().unwrap();
        let size = (w as f64 * 72.0 / 150.0, h as f64 * 72.0 / 150.0);
        let page = || TestPage {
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
                data: data.clone(),
            }],
            content: full_page(size),
        };
        std::fs::write(tmp.join("book.pdf"), pdf(&[page(), page()])).unwrap();

        // The same spread on two pages of a TIFF, at 200 DPI.
        {
            use tiff::encoder::{Rational, TiffEncoder, colortype::Gray8};
            use tiff::tags::ResolutionUnit;
            let mut enc =
                TiffEncoder::new(std::fs::File::create(tmp.join("scans.tif")).unwrap()).unwrap();
            for _ in 0..2 {
                let mut img = enc.new_image::<Gray8>(w, h).unwrap();
                img.resolution(ResolutionUnit::Inch, Rational { n: 200, d: 1 });
                img.write_data(spread.data()).unwrap();
            }
        }

        // And in a cbz, as two PNG files at 300 DPI, in a folder.
        {
            let png =
                io::encode_png(&io::OutputImage::Gray(spread.clone()), Dpi::square(300)).unwrap();
            let mut z = zip::ZipWriter::new(std::fs::File::create(tmp.join("comic.cbz")).unwrap());
            for name in ["pages/02.png", "pages/01.png"] {
                z.start_file(name, zip::write::SimpleFileOptions::default())
                    .unwrap();
                z.write_all(&png).unwrap();
            }
            z.finish().unwrap();
        }

        let inputs = io::collect_inputs(&[
            tmp.join("book.pdf"),
            tmp.join("scans.tif"),
            tmp.join("comic.cbz"),
        ])
        .unwrap();
        assert_eq!(inputs.len(), 6);
        let options = ProcessingOptions {
            layout: LayoutType::TwoPages,
            output: crate::params::OutputOptions {
                dpi: Dpi::square(150),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut p = Project::new(&inputs, &tmp.join("out"), options);
        let report = p.process(&Accelerator::cpu(), None, false, 2);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.outputs.len(), 12);
        for (i, dpi) in [(0, 150), (1, 150), (2, 200), (3, 200), (4, 300), (5, 300)] {
            let a = p.analysis(i).unwrap();
            assert_eq!((a.dpi, a.dpi_source), (Dpi::square(dpi), DpiSource::File));
        }
        let mut names: Vec<String> = report
            .outputs
            .iter()
            .map(|o| o.output.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "book_page0001_1L.tif",
                "book_page0001_2R.tif",
                "book_page0002_1L.tif",
                "book_page0002_2R.tif",
                "comic_page0001_1L.tif",
                "comic_page0001_2R.tif",
                "comic_page0002_1L.tif",
                "comic_page0002_2R.tif",
                "scans_page0001_1L.tif",
                "scans_page0001_2R.tif",
                "scans_page0002_1L.tif",
                "scans_page0002_2R.tif",
            ]
        );
        for o in &report.outputs {
            assert_eq!(o.input_page, p.images[o.page.image].page);
            let out = io::load_image(&o.output).unwrap();
            assert_eq!(out.dpi_from_file, Some(Dpi::square(150)));
        }
        // The two pages of the PDF are the same scan: the same output.
        let a = io::load_image(&tmp.join("out").join("book_page0001_1L.tif")).unwrap();
        let b = io::load_image(&tmp.join("out").join("book_page0002_1L.tif")).unwrap();
        assert_eq!(a.gray, b.gray);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn images_are_added_after_the_others_once() {
        let dir = std::env::temp_dir();
        let mut p = Project::new(
            &[dir.join("a.png"), dir.join("b.png")],
            &dir,
            ProcessingOptions::default(),
        );
        p.images[0].overrides.dpi = Some(Dpi::square(200));
        let added = p.add_images(&[
            InputImage::new(dir.join("b.png"), None),
            InputImage::new(dir.join("c.tif"), Some(0)),
            InputImage::new(dir.join("c.tif"), Some(1)),
            InputImage::new(dir.join("c.tif"), Some(0)),
        ]);
        assert_eq!(added, 2);
        let names: Vec<(String, Option<u32>)> = p
            .images
            .iter()
            .map(|i| (i.path.file_name().unwrap().to_string_lossy().into(), i.page))
            .collect();
        assert_eq!(
            names,
            [
                ("a.png".into(), None),
                ("b.png".into(), None),
                ("c.tif".into(), Some(0)),
                ("c.tif".into(), Some(1)),
            ]
        );
        assert_eq!(p.images[0].overrides.dpi, Some(Dpi::square(200)));
        assert!(p.images[3].analysis.is_none());
    }

    /// Paths inside the project folder are saved relative to it, so the folder can move.
    #[test]
    fn saved_paths_are_relative_to_the_project() {
        let tmp = std::env::temp_dir().join(format!("st-proj-rel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let book = tmp.join("book");
        std::fs::create_dir_all(&book).unwrap();
        let outside = absolute(&tmp.join("elsewhere").join("x.png"));
        let p = Project::new(
            &[book.join("scans").join("001.png"), outside.clone()],
            &book.join("out"),
            ProcessingOptions::default(),
        );
        let file = book.join("book.json");
        p.save(&file).unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(json["output_dir"], "out");
        assert_eq!(json["images"][0]["path"], "scans/001.png");
        assert_eq!(json["images"][1]["path"], outside.to_str().unwrap());
        // Saving does not change the project in memory, and loading gives it back.
        assert_eq!(
            p.images[0].path,
            absolute(&book.join("scans").join("001.png"))
        );
        assert_eq!(Project::load(&file).unwrap(), p);

        // The folder moves with its scans.
        let moved = tmp.join("moved");
        std::fs::rename(&book, &moved).unwrap();
        let q = Project::load(&moved.join("book.json")).unwrap();
        assert_eq!(
            q.images[0].path,
            absolute(&moved.join("scans").join("001.png"))
        );
        assert_eq!(q.output_dir, absolute(&moved.join("out")));

        // A project saved in its output folder: the output folder is ".".
        std::fs::create_dir_all(moved.join("out")).unwrap();
        q.save(&moved.join("out").join("p.json")).unwrap();
        let json: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(moved.join("out").join("p.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(json["output_dir"], ".");
        assert_eq!(
            Project::load(&moved.join("out").join("p.json"))
                .unwrap()
                .output_dir,
            absolute(&moved.join("out"))
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_folder_of_a_bare_file_name_is_the_current_one() {
        assert_eq!(
            project_dir(Path::new("book.json")),
            absolute(Path::new("."))
        );
    }

    /// Inputs of different stems whose pages would get the same output file are told apart by
    /// the index of the image, as those of the same stem are; the others keep their names.
    #[test]
    fn output_names_that_would_be_the_same_get_the_index() {
        let p = Project::new(
            &[
                InputImage::new("a/scan_page0001.png", None),
                InputImage::new("a/scan.pdf", Some(1)),
                InputImage::new("a/scan.pdf", Some(2)),
                InputImage::new("b/leaf_1L.tif", None),
                InputImage::new("b/Leaf.tif", None),
                InputImage::new("b/other.tif", None),
            ],
            Path::new("out"),
            ProcessingOptions::default(),
        );
        let name = |i, sub| {
            let path = p.output_path(PageId { image: i, sub });
            path.file_name().unwrap().to_string_lossy().into_owned()
        };
        assert_eq!(name(0, SubPage::Single), "scan_page0001_0.tif");
        assert_eq!(name(1, SubPage::Single), "scan_1_page0001.tif");
        assert_eq!(name(2, SubPage::Left), "scan_2_page0002_1L.tif");
        assert_eq!(name(3, SubPage::Single), "leaf_1L_3.tif");
        assert_eq!(name(4, SubPage::Left), "Leaf_4_1L.tif");
        assert_eq!(name(5, SubPage::Single), "other.tif");
        // No two pages share a file.
        let mut all = HashSet::new();
        for i in 0..p.images.len() {
            for sub in [SubPage::Single, SubPage::Left, SubPage::Right] {
                assert!(all.insert(name(i, sub).to_lowercase()), "{}", name(i, sub));
            }
        }
    }

    /// A project file whose resolutions would make images of an impossible size is refused
    /// when it is read, before anything is analyzed.
    #[test]
    fn project_files_with_impossible_resolutions_are_refused() {
        let tmp = std::env::temp_dir().join(format!("st-proj-dpi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let file = tmp.join("book.json");
        let refused = |text: &str, what: &str| {
            std::fs::write(&file, text).unwrap();
            let e = format!("{:#}", Project::load(&file).unwrap_err());
            assert!(
                e.contains("invalid project file") && e.contains(what),
                "{e}"
            );
        };
        refused(
            r#"{"version": 2, "output_dir": "out", "images": [],
                "options": {"force_input_dpi": 0}}"#,
            "force_input_dpi 0",
        );
        refused(
            r#"{"version": 2, "output_dir": "out", "images": [],
                "options": {"output": {"dpi": {"x": 600, "y": 0}}}}"#,
            "output.dpi 600x0",
        );
        refused(
            r#"{"version": 2, "output_dir": "out",
                "images": [{"path": "a.tif", "overrides": {"dpi": 5}}]}"#,
            "the dpi 5 of image 0",
        );
        // Within the range, it is read.
        std::fs::write(
            &file,
            r#"{"version": 2, "output_dir": "out", "images": [],
                "options": {"force_input_dpi": 300, "output": {"dpi": 600}}}"#,
        )
        .unwrap();
        assert_eq!(
            Project::load(&file).unwrap().options.force_input_dpi,
            Some(Dpi::square(300))
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

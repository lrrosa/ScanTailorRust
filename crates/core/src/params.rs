//! Processing options. Names and defaults follow ScanTailor Universal's command line
//! (`scantailor-cli --help`) and settings.

use scantailor_imageproc::filters::{Filter, FilterSetting};
use scantailor_imageproc::{BinarizeParams, DespeckleLevel, ThresholdMethod};
use serde::{Deserialize, Serialize};

use crate::io::{Dpi, OutputFormat, TiffCompression};
use crate::pdf::write::PdfOptions;

/// Stage 1, "Fix Orientation": rotation by a multiple of 90 degrees.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Orientation {
    #[default]
    None,
    /// 90 degrees clockwise.
    Right,
    UpsideDown,
    /// 90 degrees counter-clockwise.
    Left,
}

impl Orientation {
    /// Clockwise quarter turns.
    pub fn quarter_turns(self) -> u32 {
        match self {
            Orientation::None => 0,
            Orientation::Right => 1,
            Orientation::UpsideDown => 2,
            Orientation::Left => 3,
        }
    }

    /// The one of `turns` clockwise quarter turns.
    pub fn from_quarter_turns(turns: u32) -> Self {
        match turns % 4 {
            0 => Orientation::None,
            1 => Orientation::Right,
            2 => Orientation::UpsideDown,
            _ => Orientation::Left,
        }
    }

    /// Degrees clockwise: 0, 90, 180 or 270.
    pub fn degrees(self) -> u32 {
        90 * self.quarter_turns()
    }

    /// This turn, and then `next`.
    pub fn then(self, next: Self) -> Self {
        Self::from_quarter_turns(self.quarter_turns() + next.quarter_turns())
    }

    /// The turn that undoes this one.
    pub fn inverse(self) -> Self {
        Self::from_quarter_turns(4 - self.quarter_turns())
    }

    pub fn is_none(&self) -> bool {
        *self == Orientation::None
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" | "0" => Some(Self::None),
            "right" | "90" => Some(Self::Right),
            "upsidedown" | "upside_down" | "180" => Some(Self::UpsideDown),
            "left" | "270" | "-90" => Some(Self::Left),
            _ => None,
        }
    }
}

/// Stage 2, "Split Pages": `--layout=<0|1|1.5|2>`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutType {
    #[default]
    Auto,
    SinglePageUncut,
    PagePlusOffcut,
    TwoPages,
}

impl LayoutType {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "0" | "auto" => Some(Self::Auto),
            "1" | "single" | "single_page_uncut" => Some(Self::SinglePageUncut),
            "1.5" | "offcut" | "page_plus_offcut" => Some(Self::PagePlusOffcut),
            "2" | "two" | "two_pages" => Some(Self::TwoPages),
            _ => None,
        }
    }
}

/// How the split stage finds where to cut.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDetection {
    /// This port's: the widest whitespace between the pages, then the fold where the scan shows
    /// one ([`crate::stages::spine`]).
    #[default]
    Whitespace,
    /// ScanTailor's: vertical lines first (`VertLineFinder`, [`crate::stages::vertlines`]), the
    /// whitespace when none fits.
    Lines,
}

impl SplitDetection {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "whitespace" => Some(Self::Whitespace),
            "lines" => Some(Self::Lines),
            _ => None,
        }
    }

    pub fn is_whitespace(&self) -> bool {
        *self == Self::Whitespace
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutDirection {
    #[default]
    Lr,
    Rl,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Auto,
    Manual,
}

/// Stage 3, "Deskew".
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeskewOptions {
    pub mode: Mode,
    /// Rotation to apply in manual mode, degrees, positive = clockwise (`--rotate`).
    pub angle: f64,
    /// Maximum skew searched for in auto mode, degrees.
    pub max_angle: f64,
}

impl Default for DeskewOptions {
    fn default() -> Self {
        Self {
            mode: Mode::Auto,
            angle: 0.0,
            max_angle: 7.0,
        }
    }
}

/// Stage 4, "Select Content".
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContentOptions {
    /// `--disable-content-detection` turns this off: the whole page becomes the content.
    pub enabled: bool,
    /// `--content-detection=<cautious|normal|aggressive>`.
    pub detection: DespeckleLevel,
    /// `--content-box=<x>x<y>:<w>x<h>`: manual content box in pixels of the deskewed page
    /// (at the input resolution). Sets the stage to manual mode.
    pub manual_box: Option<[f64; 4]>,
    /// Millimeters added on each side of every content box, detected or manual, within the
    /// page: what lies there is kept too, such as accents and descenders that a tight box would
    /// cut. The margins are added around it.
    pub padding: f64,
}

impl ContentOptions {
    /// The options the analysis depends on (the padding is applied to its results).
    fn for_analysis(&self) -> Self {
        Self {
            padding: 0.0,
            ..*self
        }
    }
}

impl Default for ContentOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            detection: DespeckleLevel::Normal,
            manual_box: None,
            padding: 0.0,
        }
    }
}

/// Margins in millimeters. Deserializes from an object (missing sides are 0) or from a single
/// number (the same margin on every side).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Margins {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl<'de> Deserialize<'de> for Margins {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Sides {
            left: f64,
            top: f64,
            right: f64,
            bottom: f64,
        }
        #[derive(Deserialize)]
        #[serde(
            untagged,
            expecting = "margins in millimeters: a number or {\"left\", \"top\", \"right\", \"bottom\"}"
        )]
        enum Repr {
            Uniform(f64),
            Sides(Sides),
        }
        Ok(match Repr::deserialize(d)? {
            Repr::Uniform(v) => Margins::uniform(v),
            Repr::Sides(s) => Margins {
                left: s.left,
                top: s.top,
                right: s.right,
                bottom: s.bottom,
            },
        })
    }
}

impl Margins {
    /// The widest margin, millimeters. Pages of any size are not possible: they are made in
    /// memory.
    pub const MAX_MM: f64 = 1000.0;

    pub fn uniform(v: f64) -> Self {
        Self {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }

    /// Checks that each margin is from 0 to [`Margins::MAX_MM`]; `name` is what the error calls
    /// them.
    pub fn check(&self, name: &str) -> anyhow::Result<()> {
        for (side, v) in [
            ("left", self.left),
            ("top", self.top),
            ("right", self.right),
            ("bottom", self.bottom),
        ] {
            anyhow::ensure!(v >= 0.0, "{name} cannot be negative ({side}: {v})");
            anyhow::ensure!(
                v <= Self::MAX_MM,
                "{name} cannot be wider than {} mm ({side}: {v})",
                Self::MAX_MM
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VAlign {
    #[default]
    Top,
    Center,
    Bottom,
    /// Where the content is on the paper: the extra height goes above and below it in the
    /// proportion of the paper above and below it (`VORIGINAL`).
    Original,
    /// The side the content is nearest on the paper, if the paper on the other is more than three
    /// times as high, else the center (`VAUTO` of ScanTailor Advanced).
    Auto,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
    /// Where the content is on the paper: the extra width goes left and right of it in the
    /// proportion of the paper left and right of it (`HORIGINAL`).
    Original,
    /// The side the content is nearest on the paper, if the paper on the other is more than three
    /// times as wide, else the center (`HAUTO` of ScanTailor Advanced).
    Auto,
}

/// Stage 5, "Margins" (page layout).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutOptions {
    pub margins: Margins,
    pub vertical: VAlign,
    pub horizontal: HAlign,
    /// `--match-layout`: all pages get the size of the largest one.
    pub match_layout: bool,
    /// The margins of a page are the paper around its content (ScanTailor Advanced's automatic
    /// margins): the page is the paper where the scan shows its edges, else the whole page. A
    /// page's own margins win.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_margins: bool,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            margins: Margins::default(),
            vertical: VAlign::Top,
            horizontal: HAlign::Center,
            match_layout: true,
            auto_margins: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorMode {
    #[default]
    BlackAndWhite,
    ColorGrayscale,
    /// Text in black and white, pictures in color or gray: the pictures are found on the page
    /// ([`OutputOptions::picture_shape`]), and the picture zones of a page add or take away some.
    Mixed,
    /// Chosen for each page from its colors ([`crate::stages::color`]): black and white for
    /// text, mixed for text with pictures, color or grayscale for the rest, written in gray when
    /// the page has no color.
    Auto,
}

impl ColorMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "black_and_white" | "bw" | "bilevel" => Some(Self::BlackAndWhite),
            "color_grayscale" | "color" | "grayscale" => Some(Self::ColorGrayscale),
            "mixed" => Some(Self::Mixed),
            "auto" | "automatic" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Dewarping (`DewarpingOptions`): straightening the curved lines of text of a page, as on a
/// book scanned or photographed open ([`scantailor_imageproc::dewarp`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DewarpMode {
    #[default]
    Off,
    /// The curves of the page from its lines of text; a flat page gets the trapezoid of its
    /// lines, bent where they all bend. A page whose lines are too few is left as it is.
    Auto,
    /// The lines of text taken as straight: the trapezoid they make is made a rectangle, for a
    /// page photographed at an angle.
    Trapezoid,
    /// The curves of the page from the edges of its paper, on a dark background: for a book
    /// whose pages curl up near the spine (ScanTailor Advanced's marginal dewarping).
    Marginal,
    /// The curves of the page set by hand ([`crate::project::PageOverrides::dewarp_curves`]);
    /// until they are, those of the automatic mode.
    Manual,
}

/// The top and the bottom curves of a page dewarped by hand: points the curves pass through,
/// from left to right, in original image pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DewarpCurves {
    pub top: Vec<[f64; 2]>,
    pub bottom: Vec<[f64; 2]>,
}

impl DewarpMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "auto" | "automatic" => Some(Self::Auto),
            "trapezoid" | "perspective" => Some(Self::Trapezoid),
            "marginal" | "margins" => Some(Self::Marginal),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub fn is_off(&self) -> bool {
        *self == Self::Off
    }
}

/// The shape of the pictures the mixed color mode finds on a page (`PictureShapeOptions`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureShape {
    /// The outline of each picture as it is found.
    #[default]
    Free,
    /// Each picture made the box around it, and pictures close to each other one box.
    Rectangular,
    /// None found: only the picture zones of a page are pictures.
    Off,
}

impl PictureShape {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "free" | "freeform" | "free_shape" => Some(Self::Free),
            "rectangular" | "rectangle" | "rect" => Some(Self::Rectangular),
            "off" | "none" => Some(Self::Off),
            _ => None,
        }
    }

    pub fn is_free(&self) -> bool {
        *self == Self::Free
    }
}

/// The colors of the text of black-and-white and mixed pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextColor {
    /// Black, as always.
    #[default]
    Black,
    /// The colors the text has on the page, each segment of one color in its average (the
    /// color segmentation of ScanTailor Advanced), posterized if
    /// [`OutputOptions::posterize`] is on.
    Original,
    /// The colors the text has on the page reduced to [`OutputOptions::text_colors`] colors,
    /// black among them (the k-means of ScanTailor OCR).
    Reduced,
}

impl TextColor {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "black" | "off" | "none" => Some(Self::Black),
            "original" | "segmented" | "colored" | "color" => Some(Self::Original),
            "reduced" | "kmeans" | "k-means" | "few" => Some(Self::Reduced),
            _ => None,
        }
    }

    pub fn is_black(&self) -> bool {
        *self == Self::Black
    }
}

/// Posterizing of color and grayscale pages and of colored text (ScanTailor Advanced).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Posterize {
    /// Steps a channel, 2 to 255; 4 by default.
    pub levels: u8,
    /// The colors are stretched to the full range first.
    pub normalize: bool,
    /// Grayish colors are made black or white; on by default.
    pub black_and_white: bool,
}

impl Default for Posterize {
    fn default() -> Self {
        let p = scantailor_imageproc::textcolor::Posterize::default();
        Self {
            levels: p.levels,
            normalize: p.normalize,
            black_and_white: p.black_and_white,
        }
    }
}

impl Posterize {
    pub fn to_params(self) -> scantailor_imageproc::textcolor::Posterize {
        scantailor_imageproc::textcolor::Posterize {
            levels: self.levels.max(2),
            normalize: self.normalize,
            black_and_white: self.black_and_white,
        }
    }
}

/// The default number of colors of [`TextColor::Reduced`].
pub const DEFAULT_TEXT_COLORS: u8 = scantailor_imageproc::textcolor::DEFAULT_KMEANS_COLORS;

/// The [`OutputOptions::picture_box_sensitivity`] that keeps the whole box around each picture.
pub const FULL_BOX_SENSITIVITY: u8 = scantailor_imageproc::pictures::FULL_BOX_SENSITIVITY;

fn is_default_text_colors(n: &u8) -> bool {
    *n == DEFAULT_TEXT_COLORS
}

/// What a picture zone of a page makes of its area in the mixed color mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureZoneKind {
    /// A picture, kept in color or gray, whatever is found there.
    #[default]
    Picture,
    /// No picture: black and white, whatever is found there. Taken away after the pictures are
    /// added.
    Text,
}

impl PictureZoneKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "picture" | "image" | "photo" => Some(Self::Picture),
            "text" | "no_picture" | "black_and_white" | "bw" => Some(Self::Text),
            _ => None,
        }
    }

    pub fn is_picture(&self) -> bool {
        *self == Self::Picture
    }
}

/// How deep the curve of a dewarped page is taken to be, by default (`DepthPerception`).
pub const DEFAULT_DEPTH_PERCEPTION: f64 = 2.0;
/// The range of the depth perception.
pub const DEPTH_PERCEPTION_RANGE: std::ops::RangeInclusive<f64> = 1.0..=3.0;

fn is_default_depth(d: &f64) -> bool {
    *d == DEFAULT_DEPTH_PERCEPTION
}

/// Stage 6, "Output".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputOptions {
    pub color_mode: ColorMode,
    pub dpi: Dpi,
    pub threshold: ThresholdSettings,
    /// `None` = off. Written as `null`; read from `null`, `"off"` or `"none"` too, so that an
    /// options patch, where `null` means the default, can turn it off.
    #[serde(deserialize_with = "despeckle_level")]
    pub despeckle: Option<DespeckleLevel>,
    /// Color/grayscale mode: paint everything outside the content box white.
    pub white_margins: bool,
    /// Color/grayscale and mixed modes (requires white margins, like the original): flatten
    /// illumination.
    pub normalize_illumination: bool,
    pub format: OutputFormat,
    pub tiff_compression: TiffCompression,
    /// The filters of scantailor-experimental, applied to the gray of every page before the
    /// rest of the output stage ([`scantailor_imageproc::filters`]); none by default. Kept last:
    /// the stamps of the output files leave out an empty list ([`crate::project::OutputFiles`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub filters: Vec<FilterSetting>,
    /// Dewarping of every page; pages may have their own ([`crate::project::PageOverrides`]).
    /// Off by default; this and the depth are left out of the stamps of the output files.
    #[serde(skip_serializing_if = "DewarpMode::is_off")]
    pub dewarping: DewarpMode,
    /// How deep the curve of a dewarped page is taken to be: from 1 to 3, 2 by default; a page
    /// that comes out too narrow in the middle wants more.
    #[serde(skip_serializing_if = "is_default_depth")]
    pub depth_perception: f64,
    /// The shape of the pictures found on the pages in the mixed color mode (and the automatic
    /// one, on a page it makes mixed). Left out of the stamps of the other pages.
    #[serde(skip_serializing_if = "PictureShape::is_free")]
    pub picture_shape: PictureShape,
    /// Pictures with fainter tones are found too ("higher search sensitivity").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub higher_picture_sensitivity: bool,
    /// The colors of the text of black-and-white pages (in the black-and-white mode, not on a
    /// page the automatic mode makes black and white) and of mixed pages; black by default.
    #[serde(skip_serializing_if = "TextColor::is_black")]
    pub text_color: TextColor,
    /// How many colors [`TextColor::Reduced`] leaves, black one of them: 2 to 16, 6 by default.
    #[serde(skip_serializing_if = "is_default_text_colors")]
    pub text_colors: u8,
    /// Posterizing of color and grayscale pages, and of text in [`TextColor::Original`];
    /// `None` (off) by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posterize: Option<Posterize>,
    /// Dewarped pages get the widths of their letters evened out, where the depth of the page
    /// was guessed wrong (ScanTailor OCR); off by default.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub even_letter_widths: bool,
    /// The morphology of scantailor-experimental on the text of black-and-white and mixed
    /// pages, with its strength from 0 to 1: the gray smoothed before the threshold, the edges
    /// of the letters after it ([`scantailor_imageproc::smooth`]); `None` (off) by default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub morphology: Option<f64>,
    /// The sensitivity of the boxes of [`PictureShape::Rectangular`], in percent (ScanTailor
    /// Advanced): below 100 (the default), each box is cut down to its first and last rows and
    /// columns that are more than that much picture, leaving out bits of text or specks joined
    /// to it.
    #[serde(skip_serializing_if = "is_full_box_sensitivity")]
    pub picture_box_sensitivity: u8,
}

fn is_full_box_sensitivity(s: &u8) -> bool {
    *s >= FULL_BOX_SENSITIVITY
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            color_mode: ColorMode::BlackAndWhite,
            dpi: Dpi::square(600),
            threshold: ThresholdSettings::default(),
            despeckle: Some(DespeckleLevel::Normal),
            white_margins: false,
            normalize_illumination: false,
            format: OutputFormat::Tiff,
            tiff_compression: TiffCompression::Lzw,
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
        }
    }
}

/// A despeckling level, or `None` for `null`, `"off"` and `"none"`.
fn despeckle_level<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<DespeckleLevel>, D::Error> {
    match Option::<String>::deserialize(d)? {
        None => Ok(None),
        Some(s) if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") => Ok(None),
        Some(s) => DespeckleLevel::parse(&s).map(Some).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "unknown despeckle level `{s}`, expected cautious, normal, aggressive or off"
            ))
        }),
    }
}

/// The despeckling of a page or of an area of it that has its own: a level, or none. Unlike in
/// [`OutputOptions::despeckle`], where no level is off, no value here is that of the book.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Despeckling {
    Off,
    Cautious,
    Normal,
    Aggressive,
}

impl Despeckling {
    pub fn level(self) -> Option<DespeckleLevel> {
        match self {
            Self::Off => None,
            Self::Cautious => Some(DespeckleLevel::Cautious),
            Self::Normal => Some(DespeckleLevel::Normal),
            Self::Aggressive => Some(DespeckleLevel::Aggressive),
        }
    }
}

impl From<Option<DespeckleLevel>> for Despeckling {
    fn from(level: Option<DespeckleLevel>) -> Self {
        match level {
            None => Self::Off,
            Some(DespeckleLevel::Cautious) => Self::Cautious,
            Some(DespeckleLevel::Normal) => Self::Normal,
            Some(DespeckleLevel::Aggressive) => Self::Aggressive,
        }
    }
}

/// Binarization settings (`BlackWhiteOptions`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThresholdSettings {
    pub method: ThresholdMethod,
    /// `--threshold`: negative = thinner, positive = thicker.
    pub adjustment: i32,
    pub window_size: u32,
    pub coef: f64,
    /// Each page takes the adjustment its analysis found for it in place of `adjustment`
    /// ([`crate::project::PageAnalysis::light_print`]), with Otsu's method: more on a light print
    /// whose letters would break, none on a clear one.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

impl Default for ThresholdSettings {
    fn default() -> Self {
        Self {
            method: ThresholdMethod::Otsu,
            adjustment: 0,
            window_size: 200,
            coef: 0.3,
            auto: false,
        }
    }
}

impl ThresholdSettings {
    /// Whether the pages take the adjustment found for them: only the global threshold has one.
    pub fn is_auto(&self) -> bool {
        self.auto && self.method == ThresholdMethod::Otsu
    }

    pub fn to_params(&self) -> BinarizeParams {
        BinarizeParams {
            method: self.method,
            delta: self.adjustment,
            window: self.window_size,
            coef: self.coef,
        }
    }
}

/// Where per-pixel heavy work runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccelMode {
    /// Use the GPU when available, fall back to the CPU per operation.
    #[default]
    Auto,
    Cpu,
    /// Fail if no GPU is available.
    Gpu,
}

impl AccelMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "cpu" | "off" => Some(Self::Cpu),
            "gpu" | "on" => Some(Self::Gpu),
            _ => None,
        }
    }
}

/// Everything that controls processing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessingOptions {
    /// Resolution to assume when a file has none (`--dpi`, default 600 like the original CLI).
    pub default_input_dpi: Dpi,
    /// Overrides the resolution of every input, even if the file has one.
    pub force_input_dpi: Option<Dpi>,
    /// The orientation of the images whose text does not tell theirs (with
    /// [`detect_orientation`](Self::detect_orientation)), or of all of them.
    pub orientation: Orientation,
    /// Turn the images whose text shows that they lie on their side, or upside down
    /// ([`crate::stages::orientation`]). On by default.
    pub detect_orientation: bool,
    pub layout: LayoutType,
    pub layout_direction: LayoutDirection,
    /// How the split stage finds where to cut; this port's whitespace by default.
    #[serde(skip_serializing_if = "SplitDetection::is_whitespace")]
    pub split_detection: SplitDetection,
    pub deskew: DeskewOptions,
    pub content: ContentOptions,
    pub page_layout: LayoutOptions,
    pub output: OutputOptions,
    /// The PDF made of the output files ([`crate::pdf`]); not part of the output files.
    pub pdf: PdfOptions,
}

impl Default for ProcessingOptions {
    fn default() -> Self {
        Self {
            default_input_dpi: Dpi::default(),
            force_input_dpi: None,
            orientation: Orientation::default(),
            detect_orientation: true,
            layout: LayoutType::default(),
            layout_direction: LayoutDirection::default(),
            split_detection: SplitDetection::default(),
            deskew: DeskewOptions::default(),
            content: ContentOptions::default(),
            page_layout: LayoutOptions::default(),
            output: OutputOptions::default(),
            pdf: PdfOptions::default(),
        }
    }
}

impl Default for Dpi {
    fn default() -> Self {
        Dpi::square(600)
    }
}

impl ProcessingOptions {
    pub fn input_dpi(&self, from_file: Option<Dpi>) -> Dpi {
        self.force_input_dpi
            .or(from_file)
            .unwrap_or(self.default_input_dpi)
    }

    /// Whether the analysis stages (orientation, split, deskew, content) can give different
    /// results with `other`.
    pub fn analysis_differs(&self, other: &ProcessingOptions) -> bool {
        self.default_input_dpi != other.default_input_dpi
            || self.force_input_dpi != other.force_input_dpi
            || self.orientation != other.orientation
            || self.detect_orientation != other.detect_orientation
            || self.layout != other.layout
            || self.layout_direction != other.layout_direction
            || self.split_detection != other.split_detection
            || self.deskew != other.deskew
            || self.content.for_analysis() != other.content.for_analysis()
    }

    /// Checks the numbers that their types let through but the processing cannot take: the
    /// resolutions (one of 0 would make images of an impossible size), the angles, the
    /// padding and the margins, and the ranges of the output's settings. The options of
    /// project files and of the MCP server are checked with it; the command line checks each
    /// option as it reads it. The error names the option as the files write it.
    pub fn check(&self) -> anyhow::Result<()> {
        use anyhow::ensure;
        let (low, high) = (Dpi::RANGE.start(), Dpi::RANGE.end());
        let resolutions = [
            ("default_input_dpi", Some(self.default_input_dpi)),
            ("force_input_dpi", self.force_input_dpi),
            ("output.dpi", Some(self.output.dpi)),
        ];
        for (name, dpi) in resolutions {
            if let Some(d) = dpi {
                ensure!(
                    d.is_plausible(),
                    "{name} {d} is not between {low} and {high} DPI"
                );
            }
        }
        ensure!(
            self.deskew.angle.is_finite(),
            "deskew.angle {} is not a number of degrees",
            self.deskew.angle
        );
        let max_angle = self.deskew.max_angle;
        ensure!(
            (0.0..=45.0).contains(&max_angle),
            "deskew.max_angle {max_angle} is not between 0 and 45"
        );
        if let Some(b) = self.content.manual_box {
            ensure!(
                b.iter().all(|v| v.is_finite()) && b[2] > 0.0 && b[3] > 0.0,
                "content.manual_box is [x, y, width, height] with a positive width and height"
            );
        }
        let padding = self.content.padding;
        ensure!(
            padding.is_finite() && padding >= 0.0,
            "content.padding {padding} is not 0 or more millimeters"
        );
        self.page_layout.margins.check("page_layout.margins")?;
        let output = &self.output;
        // Any finite number gives a page, if one of a single color. JSON has no others: a project
        // saved with one would not open again.
        let coef = output.threshold.coef;
        ensure!(
            coef.is_finite(),
            "output.threshold.coef {coef} is not a number"
        );
        let depth = output.depth_perception;
        ensure!(
            DEPTH_PERCEPTION_RANGE.contains(&depth),
            "output.depth_perception {depth} is not between {} and {}",
            DEPTH_PERCEPTION_RANGE.start(),
            DEPTH_PERCEPTION_RANGE.end()
        );
        if let Some(m) = output.morphology {
            ensure!(
                (0.0..=1.0).contains(&m),
                "output.morphology {m} is not between 0 and 1"
            );
        }
        let boxes = output.picture_box_sensitivity;
        ensure!(
            boxes <= FULL_BOX_SENSITIVITY,
            "output.picture_box_sensitivity {boxes} is not between 0 and 100"
        );
        for f in &output.filters {
            let name = f.filter.name();
            ensure!(
                Filter::COEFS.contains(&f.coef),
                "the coef of the filter {name} is not between -1 and 1"
            );
            if let Some(size) = f.size {
                ensure!(
                    Filter::SIZES.contains(&size),
                    "the size of the filter {name} is not between 1 and 99"
                );
            }
        }
        self.pdf.check()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The defaults and the ends of the ranges pass; resolutions that would make images of an
    /// impossible size, and numbers out of their ranges, are refused by name.
    #[test]
    fn options_out_of_their_ranges_are_refused() {
        let with = |change: fn(&mut ProcessingOptions)| {
            let mut o = ProcessingOptions::default();
            change(&mut o);
            o.check()
        };
        assert!(with(|_| {}).is_ok());
        assert!(
            with(|o| {
                o.default_input_dpi = Dpi::square(*Dpi::RANGE.start());
                o.output.dpi = Dpi::square(*Dpi::RANGE.end());
                o.deskew.max_angle = 45.0;
                o.page_layout.margins = Margins::uniform(Margins::MAX_MM);
                o.output.threshold.window_size = u32::MAX;
                o.output.threshold.adjustment = i32::MIN;
            })
            .is_ok()
        );
        let refused = |change: fn(&mut ProcessingOptions), what: &str| {
            let e = format!("{:#}", with(change).unwrap_err());
            assert!(e.contains(what), "{e}");
        };
        refused(
            |o| o.default_input_dpi = Dpi::square(0),
            "default_input_dpi 0 is not between 20 and 10000 DPI",
        );
        refused(
            |o| o.force_input_dpi = Some(Dpi::new(300, 0)),
            "force_input_dpi 300x0",
        );
        refused(|o| o.output.dpi = Dpi::square(20_000), "output.dpi 20000");
        refused(|o| o.deskew.angle = f64::NAN, "deskew.angle");
        refused(|o| o.deskew.max_angle = 90.0, "deskew.max_angle");
        refused(|o| o.content.padding = -1.0, "content.padding");
        refused(
            |o| o.content.manual_box = Some([0.0, 0.0, f64::INFINITY, 10.0]),
            "content.manual_box",
        );
        refused(
            |o| o.page_layout.margins.left = -1.0,
            "page_layout.margins cannot be negative (left: -1)",
        );
        refused(|o| o.page_layout.margins.top = f64::NAN, "margins");
        refused(
            |o| o.page_layout.margins.right = 100_000.0,
            "page_layout.margins cannot be wider than 1000 mm (right: 100000)",
        );
        refused(|o| o.page_layout.margins.bottom = f64::INFINITY, "margins");
        refused(|o| o.output.threshold.coef = f64::NAN, "threshold.coef");
        refused(|o| o.output.depth_perception = 4.0, "depth_perception");
        refused(|o| o.output.morphology = Some(1.5), "morphology");
        refused(
            |o| o.output.picture_box_sensitivity = 101,
            "picture_box_sensitivity",
        );
    }
}

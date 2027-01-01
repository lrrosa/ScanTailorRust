//! `scantailor-cli`: batch processing from the command line. Option names follow ScanTailor
//! Universal's `scantailor-cli`; `--accel`, `--jobs`, `--threshold-method`, `--output-format`,
//! `--project`, `--analyze-only`, `--pdf` (and the options that start as it does), `--gpu-info`
//! and `--benchmark` are extensions of this port.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{ArgAction, Parser};
use scantailor_core::imageproc::background::estimate_background;
use scantailor_core::imageproc::{Affine2, GrayImage, PointF};
use scantailor_core::io::collect_inputs;
use scantailor_core::*;

#[derive(Parser, Debug)]
#[command(
    name = "scantailor-cli",
    version,
    about = "ScanTailor Universal (Rust port): batch post-processing of scanned pages",
    after_help = "Examples:\n  scantailor-cli scans/ out/\n  scantailor-cli --layout=2 --color-mode=black_and_white --output-dpi=600 scans/*.tif out/\n  scantailor-cli book.pdf out/\n  scantailor-cli --analyze-only --json scans/ out/\n  scantailor-cli --tiff-compression=g4 --pdf=book.pdf scans/ out/\n  scantailor-cli --pdf=book.pdf --pdf-ocr=por+eng scans/ out/\n  scantailor-cli --project=book.json --output-project=book.json"
)]
struct Cli {
    /// Input images (every page of a multi-page TIFF, of a PDF or of a cbz, cbr or cb7 archive
    /// is one) or directories, then the output directory (unless --output-dir or --project gives
    /// it). An ABBYY FineReader project (its folder or its _FRBatch.pac) gives its pages, in the
    /// order of the document.
    paths: Vec<PathBuf>,

    /// Output directory.
    #[arg(short = 'o', long, value_name = "DIR")]
    output_dir: Option<PathBuf>,

    /// Load a project file (JSON) with images, options and per-page settings.
    #[arg(long, value_name = "FILE")]
    project: Option<PathBuf>,

    /// Save the project (options, per-page settings, analysis results) to this file.
    #[arg(long, alias = "save-project", value_name = "FILE")]
    output_project: Option<PathBuf>,

    // ---- Stage 1: fix orientation
    /// left | right | upsidedown | none: the orientation of the images whose text does not show
    /// theirs (or of all images, with --detect-orientation=false)
    #[arg(long, value_parser = parse_with(Orientation::parse))]
    orientation: Option<Orientation>,

    /// Turn the images whose lines of text run up or down, or that are upside down: true |
    /// false (default true)
    #[arg(long, value_parser = parse_with(parse_bool))]
    detect_orientation: Option<bool>,

    // ---- Stage 2: split pages
    /// 0 (auto) | 1 (one page) | 1.5 (one page with offcut) | 2 (two pages)
    #[arg(short = 'l', long, value_parser = parse_with(LayoutType::parse))]
    layout: Option<LayoutType>,

    /// lr | rl
    #[arg(long, value_parser = parse_with(parse_direction))]
    layout_direction: Option<LayoutDirection>,

    /// whitespace (the default: the widest whitespace between the pages, then the fold where
    /// the scan shows one) | lines (ScanTailor's: vertical lines first, such as the fold or the
    /// edges of the paper, then the whitespace)
    #[arg(long, value_parser = parse_with(SplitDetection::parse))]
    split_detection: Option<SplitDetection>,

    // ---- Stage 3: deskew
    /// auto | manual
    #[arg(long, value_parser = parse_with(parse_mode))]
    deskew: Option<Mode>,

    /// Deskew rotation in degrees, clockwise; sets deskew to manual.
    #[arg(long, allow_hyphen_values = true, value_name = "DEGREES")]
    rotate: Option<f64>,

    /// Largest skew searched for by automatic deskew, degrees (default 7).
    #[arg(long, value_name = "DEGREES")]
    max_skew_angle: Option<f64>,

    // ---- Stage 4: select content
    /// The whole page is the content, or only the paper when a dark border surrounds it.
    #[arg(long)]
    disable_content_detection: bool,

    /// cautious | normal | aggressive
    #[arg(long, value_parser = parse_with(DespeckleLevel::parse))]
    content_detection: Option<DespeckleLevel>,

    /// Manual content box <left>x<top>:<width>x<height>, pixels of the deskewed page.
    #[arg(long, value_parser = parse_content_box, value_name = "BOX")]
    content_box: Option<[f64; 4]>,
    /// Millimeters added around every content box, within the page: what lies there is kept
    /// too (accents and descenders that a tight box would cut).
    #[arg(long, value_name = "MM")]
    content_padding: Option<f64>,

    // ---- Stage 5: margins
    /// All margins, millimeters.
    #[arg(long, value_parser = parse_margin, value_name = "MM")]
    margins: Option<f64>,
    #[arg(long, value_parser = parse_margin, value_name = "MM")]
    margins_left: Option<f64>,
    #[arg(long, value_parser = parse_margin, value_name = "MM")]
    margins_top: Option<f64>,
    #[arg(long, value_parser = parse_margin, value_name = "MM")]
    margins_right: Option<f64>,
    #[arg(long, value_parser = parse_margin, value_name = "MM")]
    margins_bottom: Option<f64>,

    /// top | center | bottom | original (where the content is on the paper) | auto (the side it
    /// is nearest on the paper, or the center)
    #[arg(long, value_parser = parse_with(parse_valign))]
    alignment_vertical: Option<VAlign>,

    /// left | center | right | original (where the content is on the paper) | auto (the side it
    /// is nearest on the paper, or the center)
    #[arg(long, value_parser = parse_with(parse_halign))]
    alignment_horizontal: Option<HAlign>,

    /// Give all pages the size of the largest one: true | false
    #[arg(long, value_parser = parse_with(parse_bool))]
    match_layout: Option<bool>,

    /// The margins of each page are the paper around its content: the page becomes the paper
    /// where the scan shows its edges (the --margins-* options then do nothing)
    #[arg(long)]
    auto_margins: bool,

    // ---- Stage 6: output
    /// Input resolution for files that store none, or one below 150 (default 600). When an
    /// image would be smaller than 90 mm at it, the resolution is estimated from its pixel size
    /// instead (a page about 280 mm tall). Resolutions go from 20 to 10000 DPI.
    #[arg(long, value_parser = parse_dpi)]
    dpi: Option<u32>,
    #[arg(long, value_parser = parse_dpi)]
    dpi_x: Option<u32>,
    #[arg(long, value_parser = parse_dpi)]
    dpi_y: Option<u32>,

    /// Input resolution for every file, even those that store one.
    #[arg(long, value_parser = parse_dpi)]
    force_dpi: Option<u32>,

    /// Output resolution (default 600).
    #[arg(long, value_parser = parse_dpi)]
    output_dpi: Option<u32>,
    #[arg(long, value_parser = parse_dpi)]
    output_dpi_x: Option<u32>,
    #[arg(long, value_parser = parse_dpi)]
    output_dpi_y: Option<u32>,

    /// black_and_white | color_grayscale | mixed (text in black and white, pictures in color or
    /// gray) | auto (chosen for each page)
    #[arg(long, value_parser = parse_with(ColorMode::parse))]
    color_mode: Option<ColorMode>,

    /// Color/grayscale: paint everything outside the content white.
    #[arg(long)]
    white_margins: bool,

    /// Color/grayscale and mixed: flatten the illumination (implies --white-margins).
    #[arg(long)]
    normalize_illumination: bool,

    /// Threshold adjustment: negative = thinner, positive = thicker.
    #[arg(long, allow_hyphen_values = true)]
    threshold: Option<i32>,

    /// Each page gets the threshold adjustment that keeps its letters whole, in place of
    /// --threshold: more on a light print, such as a faint copy, none on a clear one (otsu only).
    #[arg(long)]
    threshold_auto: bool,

    /// otsu | mean | bmtiled | niblack | gatos | sauvola | wolf | window | bradley | nick | grad |
    /// singh | fox | laab | lcam | wan | obbpm | edgeplus | blurdiv | edgediv | edgeadapt |
    /// robust | grain | grainem | multiscale (otsu and mean are global, the others local)
    #[arg(long, value_parser = parse_with(ThresholdMethod::parse))]
    threshold_method: Option<ThresholdMethod>,

    /// Window of the local threshold methods, pixels (default 200; the README suggests a value
    /// for each method).
    #[arg(long)]
    threshold_window_size: Option<u32>,

    /// Coefficient of the local threshold methods (default 0.3; the README suggests a value for
    /// each method).
    #[arg(long)]
    threshold_coef: Option<f64>,

    /// off | cautious | normal | aggressive
    #[arg(long, value_parser = parse_with(parse_despeckle))]
    despeckle: Option<DespeckleArg>,

    /// The morphology of scantailor-experimental on the text of black-and-white and mixed
    /// pages, with its strength from 0 to 1 (1 is usual): the edges of the letters smoothed,
    /// specks and notches finer than the strength taken away; off for none (the default)
    #[arg(long, value_parser = parse_with(parse_morphology), value_name = "STRENGTH")]
    morphology: Option<MorphologyArg>,

    /// A filter of scantailor-experimental, run on the gray of every page before the rest of the
    /// output stage: NAME:COEF[:SIZE], the coefficient from -1 to 1 (0 removes the filter), the
    /// size from 1 to 99 (the filter's default without it). Repeat it for more filters; they run
    /// in a fixed order. Names: curve, sqr, ris, deblur5, autolevel, balance, overblur, retinex,
    /// subtractbg, equalize, wiener, knn, em, cdespeckle, sigma, blur, smooth, screen, edgediv,
    /// robust, grain, bggauss, comix, engraving, dots8, unpaper (see the README).
    #[arg(long = "filter", value_name = "NAME:COEF[:SIZE]", value_parser = parse_filter)]
    filters: Vec<FilterSetting>,

    /// Dewarping, straightening curved lines of text: off | auto (curves from the lines of
    /// text; a flat page gets the trapezoid of its lines) | trapezoid (the lines taken as
    /// straight, for a page photographed at an angle) | marginal (curves from the edges of the
    /// paper, on a dark background, for pages curling up near the spine) | manual (the curves
    /// set by hand in a project, else those of auto). A page with too few lines is left as it
    /// is. Pages dewarped marginal or manual are deskewed again afterwards.
    #[arg(long, value_parser = parse_with(DewarpMode::parse))]
    dewarping: Option<DewarpMode>,

    /// How deep the curve of a dewarped page is taken to be, from 1 to 3 (default 2): more when
    /// a page comes out too narrow in the middle.
    #[arg(long, value_parser = parse_depth)]
    depth_perception: Option<f64>,

    /// The pictures of the mixed color mode: free (their outline, the default) | rectangular
    /// (boxes, pictures close to each other in one box) | off (none found: only the picture
    /// zones of a project).
    #[arg(long, value_parser = parse_with(PictureShape::parse))]
    picture_shape: Option<PictureShape>,

    /// Mixed color mode: find pictures with fainter tones too.
    #[arg(long)]
    higher_picture_sensitivity: bool,

    /// With --picture-shape=rectangular: below 100 (the default), each box is cut down to its
    /// first and last rows and columns that are more than this percent picture, leaving out
    /// bits of text or specks joined to it (ScanTailor Advanced's sensitivity)
    #[arg(long, value_parser = clap::value_parser!(u8).range(0..=100), value_name = "PERCENT")]
    picture_box_sensitivity: Option<u8>,

    /// Dewarped pages: even out the widths of the letters, where the depth of the page was
    /// guessed wrong (letters narrower or wider than elsewhere on the page).
    #[arg(long)]
    even_letter_widths: bool,

    /// The text of black-and-white and mixed pages: black (the default) | original (the colors
    /// it has on the page, each letter in one) | reduced (those colors reduced to
    /// --text-colors, black one of them)
    #[arg(long, value_parser = parse_with(TextColor::parse))]
    text_color: Option<TextColor>,

    /// How many colors --text-color=reduced leaves, 2 to 16 (default 6)
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=16))]
    text_colors: Option<u8>,

    /// Posterize color and grayscale pages, and text in --text-color=original, to this many
    /// steps a channel (2 to 255; 4 is usual); grayish colors become black or white
    #[arg(long, value_parser = clap::value_parser!(u8).range(2..=255), value_name = "LEVELS")]
    posterize: Option<u8>,

    /// With --posterize: stretch the colors to the full range first
    #[arg(long)]
    posterize_normalize: bool,

    /// With --posterize: keep grayish colors instead of making them black or white
    #[arg(long)]
    posterize_keep_grays: bool,

    /// lzw | deflate | packbits | none | g4 (CCITT Group 4, the smallest for black-and-white
    /// pages; color and grayscale pages get LZW)
    #[arg(long, value_parser = parse_with(TiffCompression::parse))]
    tiff_compression: Option<TiffCompression>,

    /// tiff | png
    #[arg(long, value_parser = parse_with(parse_format))]
    output_format: Option<OutputFormat>,

    // ---- PDF
    /// After writing, put the output files of all pages in this PDF file, in the order of the
    /// book: black-and-white pages as lossless JBIG2 or CCITT Group 4 (--pdf-bilevel-compression),
    /// color and grayscale pages as JPEG or Flate (--pdf-image-compression). Pages without an
    /// output file are left out, with a warning.
    #[arg(long, value_name = "FILE", conflicts_with = "analyze_only")]
    pdf: Option<PathBuf>,

    /// jbig2 | g4: how black-and-white pages go in the PDF, both lossless (default jbig2, about a
    /// third smaller; g4 for the oldest readers)
    #[arg(long, value_parser = parse_with(PdfBilevelCompression::parse))]
    pdf_bilevel_compression: Option<PdfBilevelCompression>,

    /// jpeg | flate (lossless): how color and grayscale pages go in the PDF (default jpeg)
    #[arg(long, value_parser = parse_with(PdfImageCompression::parse))]
    pdf_image_compression: Option<PdfImageCompression>,

    /// JPEG quality of the color and grayscale pages in the PDF, 1-100 (default 85).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    pdf_jpeg_quality: Option<u8>,

    /// Read the text of the pages with Tesseract (OCR) and put it in the PDF, invisible over
    /// the images, so that it can be searched and copied: the languages of the text,
    /// Tesseract's names joined with + (eng, por+eng), or off. Tesseract must be installed, with
    /// those languages. What it reads is kept in ocr/ in the output directory.
    #[arg(long, value_name = "LANGUAGES")]
    pdf_ocr: Option<String>,

    /// Leave out of the PDF the lines of text that Tesseract is less sure of than this, 0-100
    /// (default 0: none). With 50 most of what it reads in screens, drawings and stains goes,
    /// and hardly any text.
    #[arg(long, value_name = "0-100", value_parser = clap::value_parser!(u8).range(0..=100))]
    pdf_ocr_min_confidence: Option<u8>,

    /// Do not read the drawings found on the pages, nor the rules of their tables and frames.
    #[arg(long)]
    pdf_ocr_skip_drawings: bool,

    /// The title of the book in the PDF, which PDF readers show instead of the name of the file
    /// ("" for none).
    #[arg(long, value_name = "TITLE")]
    pdf_title: Option<String>,

    /// The author of the book in the PDF ("" for none).
    #[arg(long, value_name = "AUTHOR")]
    pdf_author: Option<String>,

    /// The language of the book in the PDF, for screen readers and searches: pt-BR, en, ja ("",
    /// the default, for the first of --pdf-ocr).
    #[arg(long, value_name = "LANGUAGE", value_parser = parse_language)]
    pdf_language: Option<String>,

    /// The Tesseract program, when it is neither on the PATH nor in the folder of its
    /// installer (also the environment variable SCANTAILOR_TESSERACT).
    #[arg(long, value_name = "FILE")]
    tesseract: Option<PathBuf>,

    // ---- Execution
    /// auto | cpu | gpu
    #[arg(long, value_parser = parse_with(AccelMode::parse), default_value = "auto")]
    accel: AccelMode,

    /// Images processed at the same time (each one is also processed in parallel).
    #[arg(short = 'j', long)]
    jobs: Option<usize>,

    /// Run stages 1-5 only and print what was found.
    #[arg(long)]
    analyze_only: bool,

    /// Run the stages again from this one: 1 fix orientation, 2 split pages, 3 deskew, 4 select
    /// content, 5 margins, 6 output. The stages before it keep what the analysis of the project
    /// (--project) found, whatever their options say; images not analyzed yet are analyzed
    /// whole.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=6), value_name = "1-6")]
    start_filter: Option<u8>,

    /// Stop after this stage (numbered as for --start-filter; default 6). Below 6 no output is
    /// written, as with --analyze-only: the analysis runs stages 1 to 4 together, and the
    /// margins are worked out from it when the pages are printed or written.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=6), value_name = "1-6")]
    end_filter: Option<u8>,

    /// Write only the pages whose output files are not up to date: never written from the
    /// project, gone, or with settings, analysis, layout or input changed since (needs a
    /// --project saved after the last run, with --output-project).
    #[arg(long)]
    only_changed: bool,

    /// Write, for each input, a PNG of the oriented image with the detected page outlines
    /// (blue), the paper where dark borders were found around it (magenta), content boxes (red)
    /// and page rects with margins (green).
    #[arg(long, value_name = "DIR")]
    overlay_dir: Option<PathBuf>,

    /// Print the GPU that would be used and exit.
    #[arg(long)]
    gpu_info: bool,

    /// Time the accelerated operations on the GPU and on the CPU and exit.
    #[arg(long)]
    benchmark: bool,

    /// Print the results as JSON.
    #[arg(long)]
    json: bool,

    /// More output (-vv for debug output).
    #[arg(short, long, action = ArgAction::Count)]
    verbose: u8,

    /// Only errors.
    #[arg(short, long)]
    quiet: bool,
}

#[derive(Clone, Copy, Debug)]
struct DespeckleArg(Option<DespeckleLevel>);

fn parse_with<T: Clone + Send + Sync + 'static>(
    f: impl Fn(&str) -> Option<T> + Clone + Send + Sync + 'static,
) -> impl Fn(&str) -> Result<T, String> + Clone + Send + Sync + 'static {
    move |s: &str| f(s).ok_or_else(|| format!("invalid value {s:?}"))
}

fn parse_direction(s: &str) -> Option<LayoutDirection> {
    match s.to_ascii_lowercase().as_str() {
        "lr" | "ltr" => Some(LayoutDirection::Lr),
        "rl" | "rtl" => Some(LayoutDirection::Rl),
        _ => None,
    }
}

fn parse_mode(s: &str) -> Option<Mode> {
    match s.to_ascii_lowercase().as_str() {
        "auto" => Some(Mode::Auto),
        "manual" => Some(Mode::Manual),
        _ => None,
    }
}

fn parse_valign(s: &str) -> Option<VAlign> {
    match s.to_ascii_lowercase().as_str() {
        "top" => Some(VAlign::Top),
        "center" | "vcenter" => Some(VAlign::Center),
        "bottom" => Some(VAlign::Bottom),
        "original" | "voriginal" => Some(VAlign::Original),
        "auto" | "vauto" => Some(VAlign::Auto),
        _ => None,
    }
}

fn parse_halign(s: &str) -> Option<HAlign> {
    match s.to_ascii_lowercase().as_str() {
        "left" => Some(HAlign::Left),
        "center" | "hcenter" => Some(HAlign::Center),
        "right" => Some(HAlign::Right),
        "original" | "horiginal" => Some(HAlign::Original),
        "auto" | "hauto" => Some(HAlign::Auto),
        _ => None,
    }
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// `--morphology`: a strength from 0 to 1, or off.
#[derive(Clone, Copy, Debug)]
struct MorphologyArg(Option<f64>);

fn parse_morphology(s: &str) -> Option<MorphologyArg> {
    if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") {
        return Some(MorphologyArg(None));
    }
    let v: f64 = s.parse().ok()?;
    (0.0..=1.0).contains(&v).then_some(MorphologyArg(Some(v)))
}

fn parse_despeckle(s: &str) -> Option<DespeckleArg> {
    if s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("none") {
        Some(DespeckleArg(None))
    } else {
        DespeckleLevel::parse(s).map(|l| DespeckleArg(Some(l)))
    }
}

fn parse_depth(s: &str) -> Result<f64, String> {
    let v: f64 = s.parse().map_err(|_| format!("{s:?} is not a number"))?;
    if DEPTH_PERCEPTION_RANGE.contains(&v) {
        Ok(v)
    } else {
        Err(format!(
            "the depth perception goes from {} to {}",
            DEPTH_PERCEPTION_RANGE.start(),
            DEPTH_PERCEPTION_RANGE.end()
        ))
    }
}

fn parse_filter(s: &str) -> Result<FilterSetting, String> {
    let mut parts = s.split(':');
    let name = parts.next().unwrap_or_default();
    let filter = Filter::parse(name).ok_or_else(|| {
        let names: Vec<&str> = Filter::ALL.iter().map(|f| f.name()).collect();
        format!(
            "unknown filter {name:?}, expected one of {}",
            names.join(", ")
        )
    })?;
    let coef: f64 = parts
        .next()
        .ok_or_else(|| format!("no coefficient in {s:?}, expected NAME:COEF[:SIZE]"))?
        .trim()
        .parse()
        .map_err(|_| format!("invalid coefficient in {s:?}"))?;
    if !Filter::COEFS.contains(&coef) {
        return Err(format!("the coefficient of {s:?} is not between -1 and 1"));
    }
    let size = match parts.next() {
        None => None,
        Some(v) => {
            let v: u32 = v
                .trim()
                .parse()
                .map_err(|_| format!("invalid size in {s:?}"))?;
            if !Filter::SIZES.contains(&v) {
                return Err(format!("the size of {s:?} is not between 1 and 99"));
            }
            Some(v)
        }
    };
    if parts.next().is_some() {
        return Err(format!(
            "too many parts in {s:?}, expected NAME:COEF[:SIZE]"
        ));
    }
    Ok(FilterSetting::new(filter, size, coef))
}

fn parse_format(s: &str) -> Option<OutputFormat> {
    match s.to_ascii_lowercase().as_str() {
        "tif" | "tiff" => Some(OutputFormat::Tiff),
        "png" => Some(OutputFormat::Png),
        _ => None,
    }
}

/// A language as PDF files name it, or none.
fn parse_language(s: &str) -> Result<String, String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    language_tag(s).map_err(|e| e.to_string())
}

/// A resolution within [`Dpi::RANGE`]: one of 0 would make images of an impossible size.
fn parse_dpi(s: &str) -> Result<u32, String> {
    let (low, high) = (Dpi::RANGE.start(), Dpi::RANGE.end());
    s.trim()
        .parse::<u32>()
        .ok()
        .filter(|v| Dpi::RANGE.contains(v))
        .ok_or_else(|| format!("{s:?} is not a resolution between {low} and {high} DPI"))
}

/// A margin: millimeters, from 0 to [`Margins::MAX_MM`].
fn parse_margin(s: &str) -> Result<f64, String> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..=Margins::MAX_MM).contains(v))
        .ok_or_else(|| {
            format!(
                "{s:?} is not a margin from 0 to {} millimeters",
                Margins::MAX_MM
            )
        })
}

/// `<left>x<top>:<width>x<height>`.
fn parse_content_box(s: &str) -> Result<[f64; 4], String> {
    let err = || format!("invalid content box {s:?}, expected e.g. 100x100:1500x2500");
    let (pos, size) = s.split_once(':').ok_or_else(err)?;
    let pair = |t: &str| -> Result<(f64, f64), String> {
        let (a, b) = t.split_once(['x', 'X']).ok_or_else(err)?;
        Ok((
            a.trim().parse().map_err(|_| err())?,
            b.trim().parse().map_err(|_| err())?,
        ))
    };
    let ((x, y), (w, h)) = (pair(pos)?, pair(size)?);
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
        return Err(err());
    }
    Ok([x, y, w, h])
}

impl Cli {
    /// Applies the command line on top of `o`.
    fn apply(&self, o: &mut ProcessingOptions) {
        if let Some(v) = self.orientation {
            o.orientation = v;
        }
        if let Some(v) = self.detect_orientation {
            o.detect_orientation = v;
        }
        if let Some(v) = self.layout {
            o.layout = v;
        }
        if let Some(v) = self.split_detection {
            o.split_detection = v;
        }
        if let Some(v) = self.layout_direction {
            o.layout_direction = v;
        }
        if let Some(v) = self.deskew {
            o.deskew.mode = v;
        }
        if let Some(v) = self.rotate {
            o.deskew.mode = Mode::Manual;
            o.deskew.angle = v;
        }
        if let Some(v) = self.max_skew_angle {
            o.deskew.max_angle = v.clamp(0.0, 45.0);
        }
        if self.disable_content_detection {
            o.content.enabled = false;
        }
        if let Some(v) = self.content_detection {
            o.content.detection = v;
        }
        if let Some(v) = self.content_padding {
            o.content.padding = v.max(0.0);
        }
        if let Some(v) = self.content_box {
            o.content.manual_box = Some(v);
        }
        if let Some(v) = self.margins {
            o.page_layout.margins = Margins::uniform(v);
        }
        let m = &mut o.page_layout.margins;
        for (src, dst) in [
            (self.margins_left, &mut m.left),
            (self.margins_top, &mut m.top),
            (self.margins_right, &mut m.right),
            (self.margins_bottom, &mut m.bottom),
        ] {
            if let Some(v) = src {
                *dst = v;
            }
        }
        if let Some(v) = self.alignment_vertical {
            o.page_layout.vertical = v;
        }
        if let Some(v) = self.alignment_horizontal {
            o.page_layout.horizontal = v;
        }
        if let Some(v) = self.match_layout {
            o.page_layout.match_layout = v;
        }
        if self.auto_margins {
            o.page_layout.auto_margins = true;
        }
        if let Some(v) = self.dpi {
            o.default_input_dpi = Dpi::square(v);
        }
        if let Some(v) = self.dpi_x {
            o.default_input_dpi.x = v;
        }
        if let Some(v) = self.dpi_y {
            o.default_input_dpi.y = v;
        }
        if let Some(v) = self.force_dpi {
            o.force_input_dpi = Some(Dpi::square(v));
        }
        let out = &mut o.output;
        if let Some(v) = self.output_dpi {
            out.dpi = Dpi::square(v);
        }
        if let Some(v) = self.output_dpi_x {
            out.dpi.x = v;
        }
        if let Some(v) = self.output_dpi_y {
            out.dpi.y = v;
        }
        if let Some(v) = self.color_mode {
            out.color_mode = v;
        }
        if self.white_margins {
            out.white_margins = true;
        }
        if self.normalize_illumination {
            out.white_margins = true;
            out.normalize_illumination = true;
        }
        if let Some(v) = self.threshold {
            out.threshold.adjustment = v;
        }
        if self.threshold_auto {
            out.threshold.auto = true;
        }
        if let Some(v) = self.threshold_method {
            out.threshold.method = v;
        }
        if let Some(v) = self.threshold_window_size {
            out.threshold.window_size = v.max(3);
        }
        if let Some(v) = self.threshold_coef {
            out.threshold.coef = v;
        }
        if let Some(v) = self.despeckle {
            out.despeckle = v.0;
        }
        if let Some(v) = self.morphology {
            out.morphology = v.0;
        }
        for f in &self.filters {
            out.filters.retain(|g| g.filter != f.filter);
            if f.is_on() {
                out.filters.push(*f);
            }
        }
        if let Some(v) = self.dewarping {
            out.dewarping = v;
        }
        if let Some(v) = self.depth_perception {
            out.depth_perception = v;
        }
        if let Some(v) = self.picture_shape {
            out.picture_shape = v;
        }
        if self.higher_picture_sensitivity {
            out.higher_picture_sensitivity = true;
        }
        if let Some(v) = self.picture_box_sensitivity {
            out.picture_box_sensitivity = v;
        }
        if self.even_letter_widths {
            out.even_letter_widths = true;
        }
        if let Some(v) = self.text_color {
            out.text_color = v;
        }
        if let Some(v) = self.text_colors {
            out.text_colors = v;
        }
        if let Some(levels) = self.posterize {
            out.posterize = Some(Posterize {
                levels,
                normalize: self.posterize_normalize,
                black_and_white: !self.posterize_keep_grays,
            });
        }
        if let Some(v) = self.tiff_compression {
            out.tiff_compression = v;
        }
        if let Some(v) = self.output_format {
            out.format = v;
        }
        if let Some(v) = self.pdf_bilevel_compression {
            o.pdf.bilevel_compression = v;
        }
        if let Some(v) = self.pdf_image_compression {
            o.pdf.image_compression = v;
        }
        if let Some(v) = self.pdf_jpeg_quality {
            o.pdf.jpeg_quality = v;
        }
        if let Some(v) = &self.pdf_ocr {
            let off = ["off", "none", "no", "false"];
            if off.contains(&v.trim().to_ascii_lowercase().as_str()) {
                o.pdf.ocr = false;
            } else {
                o.pdf.ocr = true;
                o.pdf.ocr_languages = v.trim().to_string();
            }
        }
        if let Some(v) = self.pdf_ocr_min_confidence {
            o.pdf.ocr_min_confidence = v;
        }
        if self.pdf_ocr_skip_drawings {
            o.pdf.ocr_skip_drawings = true;
        }
        for (given, option) in [
            (&self.pdf_title, &mut o.pdf.title),
            (&self.pdf_author, &mut o.pdf.author),
            (&self.pdf_language, &mut o.pdf.language),
        ] {
            if let Some(v) = given {
                *option = Some(v.trim().to_string()).filter(|v| !v.is_empty());
            }
        }
    }
}

fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 4).clamp(1, 4)
}

fn init_logging(cli: &Cli) {
    let level = if cli.quiet {
        log::LevelFilter::Error
    } else {
        match cli.verbose {
            0 => log::LevelFilter::Info,
            1 => log::LevelFilter::Debug,
            _ => log::LevelFilter::Trace,
        }
    };
    let mut b = env_logger::Builder::new();
    b.filter_level(level)
        .format_target(false)
        .format_timestamp(None);
    // The graphics stack is chatty (Vulkan loader messages etc.).
    let noisy_level = match cli.verbose {
        0 => log::LevelFilter::Error,
        1 => log::LevelFilter::Warn,
        _ => log::LevelFilter::Debug,
    };
    for noisy in ["wgpu", "wgpu_core", "wgpu_hal", "naga"] {
        b.filter_module(noisy, noisy_level);
    }
    b.parse_default_env().init();
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_logging(&cli);
    match run(&cli) {
        Ok(code) => code,
        Err(e) => {
            log::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: &Cli) -> Result<ExitCode> {
    if cli.gpu_info {
        return gpu_info(cli);
    }
    if cli.benchmark {
        return benchmark();
    }

    let mut paths = cli.paths.clone();
    let mut project = if let Some(file) = &cli.project {
        let mut p = Project::load(file)?;
        if let Some(dir) = &cli.output_dir {
            p.output_dir = std::path::absolute(dir).unwrap_or(dir.clone());
        }
        if !paths.is_empty() {
            let extra = collect_inputs(&paths)?;
            // Those the project has are left as they are, with their settings and analysis.
            let added = p.add_images(&extra);
            if added < extra.len() {
                log::info!(
                    "{added} image(s) added to the project; {} already in it",
                    extra.len() - added
                );
            }
        }
        p
    } else {
        let output_dir = match &cli.output_dir {
            Some(d) => d.clone(),
            None if paths.len() >= 2 => paths.pop().unwrap(),
            None => bail!(
                "expected input images or directories followed by the output directory (see --help)"
            ),
        };
        let inputs = collect_inputs(&paths)?;
        if inputs.is_empty() {
            bail!("no input images found");
        }
        Project::new(&inputs, &output_dir, ProcessingOptions::default())
    };
    let stage = |n: Option<u8>| n.and_then(PipelineStage::from_number);
    let start = stage(cli.start_filter);
    let end = stage(cli.end_filter).unwrap_or(PipelineStage::Output);
    if let Some(s) = start
        && s > end
    {
        bail!(
            "--start-filter {} is after --end-filter {}",
            s.number(),
            end.number()
        );
    }
    let analyze_only = cli.analyze_only || end < PipelineStage::Output;
    if analyze_only && cli.pdf.is_some() {
        bail!("--pdf needs the output stage: no --end-filter below 6");
    }
    let mut options = project.options.clone();
    cli.apply(&mut options);
    // The options are checked one by one as they are read; this catches what is left, such
    // as a --rotate of inf.
    options.check().context("invalid options")?;
    // New options of the analysis drop it; the stages before the start filter still take
    // what it found.
    project.set_options(options);
    if let Some(t) = &cli.tesseract {
        ocr::tesseract::set_program(Some(t.clone()));
    }
    // Before the pages are written, not after.
    let inputs = project.input_files();
    for (what, file) in [
        ("the PDF", &cli.pdf),
        ("the project file", &cli.output_project),
    ] {
        if let Some(file) = file {
            inputs.check(what, file)?;
        }
    }
    // Tesseract and its languages are checked before the pages are written.
    if cli.pdf.is_some() && project.options.pdf.ocr {
        let o = ocr::TesseractOcr::new(&project.options.pdf.ocr_languages)
            .context("cannot read the text of the pages for the PDF")?;
        log::info!(
            "OCR: Tesseract {} ({}), languages {}",
            o.tesseract.version,
            o.tesseract.program.display(),
            o.languages
        );
    }

    let accel = Accelerator::new(cli.accel)?;
    match accel.gpu_info() {
        Some(g) => log::info!("GPU: {} ({})", g.name, g.backend),
        None => log::info!(
            "GPU: not used{}",
            accel
                .init_error()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default()
        ),
    }
    let jobs = cli.jobs.unwrap_or_else(default_jobs).max(1);
    log::info!(
        "{} image(s), output to {}",
        project.images.len(),
        project.output_dir.display()
    );

    let started = Instant::now();
    let again = start.map(|s| project.analyze_from(&accel, None, s, jobs));
    let code = if analyze_only {
        let errors = match again {
            Some(errors) => errors,
            None => project.analyze(&accel, None, false, jobs),
        };
        let plans = project.plan();
        let odd = warn_aspects(&project);
        if cli.json {
            let files = project.output_files();
            let pages: Vec<serde_json::Value> = plans
                .iter()
                .map(|plan| {
                    let img = &project.images[plan.id.image];
                    let mut v = serde_json::json!({
                        "page": plan.id,
                        "input": img.path,
                        "analysis": project.page_analysis(plan.id).ok(),
                        "plan": plan,
                        "output": files.path(plan.id),
                        "output_status": files.status(plan),
                    });
                    if let Some(n) = img.page {
                        v["input_page"] = n.into();
                    }
                    v
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "pages": pages,
                    "errors": errors,
                    "warnings": odd
                        .iter()
                        .map(|o| {
                            let img = &project.images[o.image];
                            let mut v = serde_json::json!({
                                "image": o.image,
                                "input": img.path,
                                "warning": o.message(),
                            });
                            if let Some(n) = img.page {
                                v["input_page"] = n.into();
                            }
                            v
                        })
                        .collect::<Vec<_>>(),
                }))?
            );
        } else {
            print_analysis(&project, &plans);
        }
        if errors.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    } else {
        let report = project.process(&accel, None, cli.only_changed, jobs);
        warn_aspects(&project);
        if cli.only_changed {
            log::info!("{} page(s) up to date, left alone", report.up_to_date.len());
        }
        let pdf = cli.pdf.as_ref().map(|file| {
            project
                .export_pdf(file, None, jobs, &mut |step, done, total| {
                    if step == PdfStep::Recognizing && done > 0 && (done % 10 == 0 || done == total)
                    {
                        log::info!("text read on {done} of {total} page(s)");
                    }
                    true
                })
                .with_context(|| format!("cannot write the PDF {}", file.display()))
        });
        if let Some(Err(e)) = &pdf {
            log::error!("{e:#}");
        }
        let pdf_failed = matches!(pdf, Some(Err(_)));
        let stats = accel.stats();
        if cli.json {
            let mut out = serde_json::json!({
                "outputs": report.outputs,
                "errors": report.errors,
                "up_to_date": report.up_to_date,
                "seconds": started.elapsed().as_secs_f64(),
                "accel": stats,
            });
            match pdf {
                Some(Ok(r)) => out["pdf"] = serde_json::to_value(r)?,
                Some(Err(e)) => out["pdf_error"] = format!("{e:#}").into(),
                None => {}
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            log::info!(
                "{} page(s) written in {:.1} s; GPU operations: {}, CPU: {}, GPU fallbacks: {}",
                report.outputs.len(),
                started.elapsed().as_secs_f64(),
                stats.gpu_ops,
                stats.cpu_ops,
                stats.gpu_fallbacks
            );
        }
        if report.errors.is_empty() && !pdf_failed {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        }
    };

    if let Some(file) = &cli.output_project {
        project
            .save(file)
            .with_context(|| format!("cannot save the project to {}", file.display()))?;
        log::info!("project saved to {}", file.display());
    }

    if let Some(dir) = &cli.overlay_dir {
        write_overlays(&project, &accel, dir)?;
    }
    Ok(code)
}

/// Warns about the images whose proportions differ from those of most images.
fn warn_aspects(project: &Project) -> Vec<AspectOutlier> {
    let odd = project.aspect_outliers();
    for o in &odd {
        log::warn!(
            "{}: {} (set the orientation of the image in a project, or --orientation for all \
             images)",
            project.images[o.image].name(),
            o.message()
        );
    }
    odd
}

fn print_analysis(project: &Project, plans: &[PagePlan]) {
    println!(
        "{:<6} {:<24} {:>9} {:>8} {:>6}  {:<26} {:>15}",
        "page", "input", "rotation", "skew", "conf", "content (px)", "page (mm)"
    );
    for plan in plans {
        let name = project.images[plan.id.image].file_name();
        let Ok(p) = project.page_analysis(plan.id) else {
            continue;
        };
        let (skew, conf) = match &p.skew {
            Some(s) => (format!("{:.2}", s.angle), format!("{:.1}", s.confidence)),
            None => ("manual".into(), "-".into()),
        };
        let content = match &p.content_box {
            Some(r) => format!("{:.0}x{:.0}:{:.0}x{:.0}", r.x, r.y, r.w, r.h),
            None => "blank".into(),
        };
        println!(
            "{:<6} {:<24} {:>9.2} {:>8} {:>6}  {:<26} {:>7.1}x{:<7.1}",
            plan.id.to_string(),
            name,
            p.rotation,
            skew,
            conf,
            content,
            plan.size_mm[0],
            plan.size_mm[1]
        );
    }
}

fn gpu_info(cli: &Cli) -> Result<ExitCode> {
    let mode = if cli.accel == AccelMode::Cpu {
        AccelMode::Auto
    } else {
        cli.accel
    };
    let accel = Accelerator::new(mode)?;
    let info = serde_json::json!({
        "gpu": accel.gpu_info(),
        "error": accel.init_error(),
    });
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&info)?);
    } else {
        match accel.gpu_info() {
            Some(g) => {
                println!("GPU:      {}", g.name);
                println!("Backend:  {}", g.backend);
                println!("Type:     {}", g.device_type);
                println!("Driver:   {} {}", g.driver, g.driver_info);
                println!(
                    "Max storage buffer binding: {} MiB",
                    g.max_buffer_binding / (1024 * 1024)
                );
            }
            None => println!(
                "No usable GPU: {}",
                accel.init_error().unwrap_or("unknown reason")
            ),
        }
    }
    Ok(if accel.gpu_info().is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// A synthetic A4 page at 600 DPI: text-like blocks under uneven illumination.
fn synthetic_page() -> GrayImage {
    let (w, h) = (4960u32, 7016u32);
    let mut data = vec![0u8; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let light = 230.0 - 50.0 * (x as f64 / w as f64) - 30.0 * (y as f64 / h as f64);
            let in_text = x > 500 && x < w - 500 && y > 600 && y < h - 600;
            let glyph = in_text && (y % 100) < 45 && (x % 60) < 38 && ((x / 60 + y / 100) % 7 != 0);
            data[(y * w + x) as usize] = if glyph { 35 } else { light as u8 };
        }
    }
    GrayImage::from_raw(w, h, data)
}

fn benchmark() -> Result<ExitCode> {
    let gpu = Accelerator::new(AccelMode::Gpu)?;
    let cpu = Accelerator::cpu();
    let info = gpu.gpu_info().expect("GPU accelerator without a GPU");
    println!("GPU: {} ({})", info.name, info.backend);
    let page = synthetic_page();
    let (w, h) = page.size();
    println!("Page: {w}x{h} (A4 at 600 DPI)\n");
    let rot = Affine2::rotate_deg_around(1.3, PointF::new(w as f64 / 2.0, h as f64 / 2.0));
    let surface = estimate_background(&page, None);
    let methods = [
        ThresholdMethod::Sauvola,
        ThresholdMethod::Wolf,
        ThresholdMethod::Bradley,
    ];

    let time = |f: &dyn Fn()| {
        f(); // warm-up (shader compilation, allocations)
        let t = Instant::now();
        f();
        t.elapsed().as_secs_f64() * 1000.0
    };
    println!(
        "{:<28} {:>10} {:>10} {:>8}",
        "operation", "CPU (ms)", "GPU (ms)", "speedup"
    );
    let row =
        |name: &str, c: f64, g: f64| println!("{name:<28} {c:>10.1} {g:>10.1} {:>7.1}x", c / g);
    row(
        "deskew warp (gray)",
        time(&|| drop(cpu.warp_gray(&page, &rot, w, h, 255))),
        time(&|| drop(gpu.warp_gray(&page, &rot, w, h, 255))),
    );
    row(
        "normalize illumination",
        time(&|| drop(cpu.normalize_illumination(&page, &surface))),
        time(&|| drop(gpu.normalize_illumination(&page, &surface))),
    );
    for m in methods {
        let params = BinarizeParams {
            method: m,
            ..Default::default()
        };
        row(
            &format!("binarize {}", m.name()),
            time(&|| drop(cpu.binarize(&page, &params, None))),
            time(&|| drop(gpu.binarize(&page, &params, None))),
        );
    }
    println!(
        "\nWith --accel auto, Sauvola and Bradley binarization run on the CPU: moving the image to \
         the GPU\nand back costs about as much as their whole CPU pass. --accel gpu runs all of \
         the above on the GPU."
    );
    let s = gpu.stats();
    if s.gpu_fallbacks > 0 {
        println!(
            "\nwarning: {} GPU operation(s) fell back to the CPU",
            s.gpu_fallbacks
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `--overlay-dir`: the analysis drawn over each input.
fn write_overlays(project: &Project, accel: &Accelerator, dir: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let (files, inputs) = (project.output_files(), project.input_files());
    for (i, img) in project.images.iter().enumerate() {
        if img.analysis.is_none() {
            continue;
        }
        let path = dir.join(format!("{}_analysis.png", files.image_name(i)));
        inputs.check("the overlay", &path)?;
        let src = img.load()?;
        let rgb = scantailor_core::preview::analysis_overlay(project, accel, i, &src, 1600)?;
        let png = scantailor_core::io::encode_png(&OutputImage::Rgb(rgb), Dpi::square(72))?;
        std::fs::write(&path, png).with_context(|| format!("cannot write {}", path.display()))?;
        log::info!("analysis overlay: {}", path.display());
    }
    Ok(())
}

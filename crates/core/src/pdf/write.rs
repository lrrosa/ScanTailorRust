//! Export of the written output pages to one PDF file.
//!
//! Each page of the PDF is one output file, embedded as an image the size of the page at the
//! resolution of the file: black-and-white pages as lossless JBIG2 (`JBIG2Decode`,
//! [`super::jbig2`]) or CCITT Group 4 (`CCITTFaxDecode`), color and grayscale pages as JPEG
//! (`DCTDecode`) or lossless Flate. Nothing is painted again: a G4 TIFF goes in as it is in a G4
//! PDF, and other files are only decoded and encoded once. The file is written page by page, so
//! a book of any length takes little memory.
//!
//! A mixed page (text in pure black and white, pictures in other tones, as the mixed color mode
//! writes them) goes in as two layers when they take less room than the page as one image: the
//! pictures, cut to the box around them, as a color or grayscale image, and over them the black
//! of the text as a mask, in JBIG2 or G4 ("mixed raster content"). The text stays sharp, and the
//! paper around the pictures costs nothing. With Flate the two layers give back the pixels of
//! the file.
//!
//! With [`PdfOptions::ocr`], the text of the pages is read first ([`crate::ocr`]), and each
//! page gets it invisible over its image ([`super::text`]): the PDF can be searched, and its
//! text selected and copied. The title and the author of the book go in the information of the
//! file, and its language in the catalog ([`super::info`]).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use scantailor_imageproc::BinaryImage;
use serde::{Deserialize, Serialize};

use super::info::{self, language_of_text, language_tag, text_string};
use super::jbig2;
use super::text::{self, FONT, FONT_NAME};
use crate::decode::{self, Pixels};
use crate::guard::guard;
use crate::io::{self, Dpi, G4_MAX_WIDTH};
use crate::memory;
use crate::ocr::{OcrSettings, Recognized, Recognizer};
use crate::project::PageId;

/// How color and grayscale pages are stored in a PDF.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PdfImageCompression {
    /// Lossy JPEG (`DCTDecode`) at [`PdfOptions::jpeg_quality`]: small files.
    #[default]
    Jpeg,
    /// Lossless Flate with the PNG predictors: the pixels of the output files, larger.
    Flate,
}

impl PdfImageCompression {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" | "dct" => Some(Self::Jpeg),
            "flate" | "deflate" | "zip" | "lossless" => Some(Self::Flate),
            _ => None,
        }
    }
}

/// How black-and-white pages are stored in a PDF. Both keep every pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfBilevelCompression {
    /// JBIG2 (`JBIG2Decode`), lossless: about a third smaller than G4, read by PDF 1.4 readers.
    #[default]
    Jbig2,
    /// CCITT Group 4 (`CCITTFaxDecode`), as in the TIFF files: read by every PDF reader.
    #[serde(rename = "ccitt_g4", alias = "g4")]
    CcittG4,
}

impl PdfBilevelCompression {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "jbig2" | "jb2" => Some(Self::Jbig2),
            "g4" | "ccitt" | "ccittg4" | "ccitt_g4" | "group4" | "fax" => Some(Self::CcittG4),
            _ => None,
        }
    }
}

/// Settings of the PDF export.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PdfOptions {
    /// Black-and-white pages.
    pub bilevel_compression: PdfBilevelCompression,
    /// Color and grayscale pages.
    pub image_compression: PdfImageCompression,
    /// JPEG quality, 1 to 100.
    pub jpeg_quality: u8,
    /// Read the text of the pages with Tesseract ([`crate::ocr`]) and put it in the PDF,
    /// invisible over the images: the PDF can be searched and its text copied.
    pub ocr: bool,
    /// The languages of the text, Tesseract's names joined with `+`: `eng`, `por+eng`.
    pub ocr_languages: String,
    /// The lines of text Tesseract is less sure of than this, 0 to 100, are left out
    /// ([`crate::ocr::OcrPage::drop_unsure`]): what it reads in screens, drawings and stains.
    /// Each line is judged by the average of its words. 0 leaves out none.
    pub ocr_min_confidence: u8,
    /// Do not read the drawings found on the pages, nor the rules of their tables and frames
    /// ([`scantailor_imageproc::drawings`]), unless a page says otherwise
    /// ([`crate::project::PageOverrides::ocr_skip_drawings`]).
    pub ocr_skip_drawings: bool,
    /// The title of the book, which PDF readers show instead of the name of the file.
    pub title: Option<String>,
    pub author: Option<String>,
    /// The language of the book, `pt-BR` ([`language_tag`]); when there is none, the first of
    /// those its text is read in.
    pub language: Option<String>,
}

impl PdfOptions {
    /// Checks the values that their types let through but that mean nothing.
    pub fn check(&self) -> Result<()> {
        ensure!(
            self.ocr_min_confidence <= 100,
            "pdf.ocr_min_confidence {} is not between 0 and 100",
            self.ocr_min_confidence
        );
        if let Some(l) = &self.language {
            language_tag(l).context("pdf.language")?;
        }
        Ok(())
    }
}

/// Words in lines that Tesseract is less sure of than this are mostly no words: what the report
/// of an export without a limit ([`PdfOptions::ocr_min_confidence`]) tells the number of.
pub const LIKELY_NOISE: u8 = 50;

/// The languages of [`PdfOptions::ocr_languages`] unless set.
pub const DEFAULT_OCR_LANGUAGES: &str = "eng";

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            bilevel_compression: PdfBilevelCompression::Jbig2,
            image_compression: PdfImageCompression::Jpeg,
            jpeg_quality: 85,
            ocr: false,
            ocr_languages: DEFAULT_OCR_LANGUAGES.into(),
            ocr_min_confidence: 0,
            ocr_skip_drawings: false,
            title: None,
            author: None,
            language: None,
        }
    }
}

/// An output file to put in a PDF, as its page `page`.
#[derive(Clone, Debug)]
pub struct PdfSource {
    pub page: PageId,
    pub file: PathBuf,
    /// Why the file may not be the one the current settings give, for the report.
    pub warning: Option<String>,
    /// How its text is read, with OCR.
    pub ocr: OcrSettings,
}

/// A page of a written PDF.
#[derive(Clone, Debug, Serialize)]
pub struct PdfPageRecord {
    pub page: PageId,
    pub file: PathBuf,
    /// `jbig2`, `ccitt_g4`, `jpeg` or `flate`; for a mixed page in two layers, the two joined
    /// with `+`, the pictures first: `jpeg+jbig2`.
    pub encoding: &'static str,
    pub width: u32,
    pub height: u32,
    pub dpi: Dpi,
    /// Size of the image in the PDF, bytes.
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The text put over the image, with OCR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<PageOcr>,
}

/// The text of a page of a PDF.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PageOcr {
    /// The words put in the PDF.
    pub words: usize,
    /// The words left out for being in lines that Tesseract is not sure enough of
    /// ([`PdfOptions::ocr_min_confidence`]).
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_words: usize,
    /// The languages of this page, when they are its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub languages: Option<String>,
    /// How many areas of the page were not read.
    #[serde(skip_serializing_if = "is_zero")]
    pub ignored_areas: usize,
    /// The turn clockwise the page was read with, degrees.
    #[serde(skip_serializing_if = "is_zero")]
    pub rotation: usize,
    /// How many areas were read apart, each with its turn.
    #[serde(skip_serializing_if = "is_zero")]
    pub areas: usize,
    /// How many drawings were found and not read.
    #[serde(skip_serializing_if = "is_zero")]
    pub drawings: usize,
    /// Kept from an earlier reading of the same file, rather than read again.
    pub cached: bool,
    /// Why the text could not be read: the page has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What OCR did for a PDF.
#[derive(Clone, Debug, Serialize)]
pub struct OcrSummary {
    /// The program, `Tesseract 5.4.0`.
    pub engine: String,
    /// The languages of the pages without their own ([`PageOcr::languages`]).
    pub languages: String,
    /// Pages read now.
    pub recognized: usize,
    /// Pages whose text was kept from an earlier reading.
    pub cached: usize,
    /// Pages whose text could not be read.
    pub failed: usize,
    /// Words in the PDF.
    pub words: usize,
    /// Words left out for being in lines that Tesseract is not sure enough of.
    pub dropped_words: usize,
    /// Words in the PDF that are in lines it is less than [`LIKELY_NOISE`] sure of: most are bits
    /// of pictures and stains.
    pub unsure_words: usize,
    /// Drawings found and not read.
    pub drawings: usize,
}

impl OcrSummary {
    /// Whether the unsure words are more than the few of every book.
    pub fn many_unsure(&self) -> bool {
        self.unsure_words >= 20 && self.unsure_words * 50 >= self.words
    }
}

/// Why a page was left out of a PDF.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipCause {
    /// Its image is not analyzed: its pages are not known yet.
    NotAnalyzed,
    /// Its output file was never written.
    NotWritten,
    /// Its output file was written, but it is gone.
    FileGone,
    /// Its output file cannot be read.
    Unreadable,
}

/// A page left out of a PDF.
#[derive(Clone, Debug, Serialize)]
pub struct PdfSkipped {
    pub page: PageId,
    pub file: PathBuf,
    pub cause: SkipCause,
    /// What the cause is, in words (with the error of an unreadable file).
    pub reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct PdfReport {
    pub path: PathBuf,
    pub pages: Vec<PdfPageRecord>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<PdfSkipped>,
    /// Size of the PDF file, bytes.
    pub bytes: u64,
    /// What the file says of the book.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// With OCR: what it read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ocr: Option<OcrSummary>,
}

/// What [`write_pdf`] is doing, for its progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfStep {
    /// Reading the text of the pages (OCR).
    Recognizing,
    /// Putting the pages in the file.
    Writing,
}

/// What [`write_pdf`] was stopped by.
#[derive(Debug, thiserror::Error)]
#[error("the PDF export was cancelled")]
pub struct Cancelled;

/// Writes `sources` to the PDF file `path`, in their order, `jobs` pages encoded at a time.
/// Files that cannot be read are left out (in [`PdfReport::skipped`]); none at all is an
/// error. With `ocr`, the text of all pages is read first, several at a time ([`ocr_threads`]),
/// and put over their images; a page whose text cannot be read goes in without it.
/// `progress(step, done, total)` is called as pages are read and before each group of pages is
/// written: false stops the export (with [`Cancelled`]). `fallback_dpi` sizes the pages of
/// files without a resolution. The file appears only once complete.
pub fn write_pdf(
    sources: &[PdfSource],
    path: &Path,
    options: &PdfOptions,
    fallback_dpi: Dpi,
    jobs: usize,
    ocr: Option<&dyn Recognizer>,
    progress: &mut dyn FnMut(PdfStep, usize, usize) -> bool,
) -> Result<PdfReport> {
    if sources.is_empty() {
        bail!("no page to put in the PDF");
    }
    let mut texts = match ocr {
        Some(r) => recognize_all(sources, r, fallback_dpi, ocr_threads(jobs), progress)?,
        None => (0..sources.len()).map(|_| None).collect(),
    }
    .into_iter();
    let mut summary = ocr.map(|r| OcrSummary {
        engine: r.engine(),
        languages: r.languages(),
        recognized: 0,
        cached: 0,
        failed: 0,
        words: 0,
        dropped_words: 0,
        unsure_words: 0,
        drawings: 0,
    });
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    io::write_whole(path, "pdf.part", |file| {
        let mut pdf = PdfWriter::new(file)?;
        let mut pages = Vec::new();
        let mut skipped = Vec::new();
        let mut kids = Vec::new();
        let mut done = 0;
        for chunk in sources.chunks(jobs.max(1)) {
            if !progress(PdfStep::Writing, done, sources.len()) {
                return Err(Cancelled.into());
            }
            let encoded: Vec<Result<PageImage>> = chunk
                .par_iter()
                .map(|s| {
                    guard("internal error", || {
                        encode_page(&s.file, options, fallback_dpi)
                    })
                    .with_context(|| format!("cannot read {}", s.file.display()))
                })
                .collect();
            for (s, image) in chunk.iter().zip(encoded) {
                let recognized = texts.next().flatten();
                match image {
                    Ok(image) => {
                        let as_set = PageOcr {
                            languages: s.ocr.languages.clone(),
                            ignored_areas: s.ocr.ignore.len(),
                            rotation: s.ocr.rotation.degrees() as usize,
                            areas: s.ocr.areas.len(),
                            ..Default::default()
                        };
                        let (layer, ocr) = match recognized {
                            Some(Ok(mut r)) => {
                                let least = options.ocr_min_confidence as f32;
                                let dropped_words = r.page.drop_unsure(least);
                                let layer =
                                    text::text_layer(&r.page, image.width, image.height, image.dpi);
                                let words = r.page.word_count();
                                if let Some(sum) = summary.as_mut() {
                                    sum.words += words;
                                    sum.dropped_words += dropped_words;
                                    sum.unsure_words += r.page.unsure(LIKELY_NOISE as f32);
                                    sum.drawings += r.drawings;
                                    if r.cached {
                                        sum.cached += 1;
                                    } else {
                                        sum.recognized += 1;
                                    }
                                }
                                let ocr = PageOcr {
                                    words,
                                    dropped_words,
                                    drawings: r.drawings,
                                    cached: r.cached,
                                    ..as_set
                                };
                                (layer, Some(ocr))
                            }
                            Some(Err(e)) => {
                                log::warn!("{}: its text cannot be read: {e:#}", s.page);
                                if let Some(sum) = summary.as_mut() {
                                    sum.failed += 1;
                                }
                                let ocr = PageOcr {
                                    error: Some(format!("{e:#}")),
                                    ..as_set
                                };
                                (String::new(), Some(ocr))
                            }
                            None => (String::new(), None),
                        };
                        kids.push(pdf.page(&image, &layer)?);
                        pages.push(PdfPageRecord {
                            page: s.page,
                            file: s.file.clone(),
                            encoding: image.encoding_name(),
                            width: image.width,
                            height: image.height,
                            dpi: image.dpi,
                            bytes: image.layers.iter().map(|l| l.data.len() as u64).sum(),
                            warning: s.warning.clone(),
                            ocr,
                        });
                    }
                    Err(e) => {
                        log::warn!("{}: {e:#}; left out of the PDF", s.page);
                        skipped.push(PdfSkipped {
                            page: s.page,
                            file: s.file.clone(),
                            cause: SkipCause::Unreadable,
                            reason: format!("{e:#}"),
                        });
                    }
                }
            }
            done += chunk.len();
        }
        if kids.is_empty() {
            bail!("none of the {} page(s) could be read", sources.len());
        }
        progress(PdfStep::Writing, done, sources.len());
        let about = About {
            title: options.title.as_deref().and_then(info::one_line),
            author: options.author.as_deref().and_then(info::one_line),
            language: match &options.language {
                Some(l) => Some(language_tag(l)?),
                None => ocr.and_then(|r| language_of_text(&r.languages())),
            },
        };
        let bytes = pdf.finish(&kids, &about)?;
        Ok(PdfReport {
            path: path.to_path_buf(),
            pages,
            skipped,
            bytes,
            title: about.title,
            author: about.author,
            language: about.language,
            ocr: summary,
        })
    })
}

/// How many pages [`write_pdf`] reads the text of at a time, `jobs` being the pages encoded at
/// a time: half the processors (each Tesseract run takes one), at least `jobs`.
pub fn ocr_threads(jobs: usize) -> usize {
    let cpus = std::thread::available_parallelism().map_or(4, |n| n.get());
    (cpus / 2).max(jobs).max(1)
}

/// The text of every source, read by `threads` threads, in the order of `sources`.
type Texts = Vec<Option<Result<Recognized>>>;

fn recognize_all(
    sources: &[PdfSource],
    recognizer: &dyn Recognizer,
    fallback_dpi: Dpi,
    threads: usize,
    progress: &mut dyn FnMut(PdfStep, usize, usize) -> bool,
) -> Result<Texts> {
    let n = sources.len();
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(!progress(PdfStep::Recognizing, 0, n));
    let mut texts: Texts = (0..n).map(|_| None).collect();
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..threads.clamp(1, n) {
            let (tx, next, stop) = (tx.clone(), &next, &stop);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(s) = sources.get(i) else {
                        break;
                    };
                    let dpi = file_dpi(&s.file, fallback_dpi);
                    let text = recognizer
                        .recognize(&s.file, dpi, &s.ocr)
                        .with_context(|| format!("cannot read the text of {}", s.file.display()));
                    if tx.send((i, text)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut done = 0;
        for (i, text) in rx {
            texts[i] = Some(text);
            done += 1;
            if !stop.load(Ordering::Relaxed) && !progress(PdfStep::Recognizing, done, n) {
                stop.store(true, Ordering::Relaxed);
            }
        }
    });
    if stop.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(texts)
}

/// A date as PDF writes it, with its offset from UTC: `D:20261230201500-03'00'`.
fn pdf_date<Tz: chrono::TimeZone>(t: &chrono::DateTime<Tz>) -> String {
    use chrono::Offset;
    let minutes = t.offset().fix().local_minus_utc() / 60;
    let sign = if minutes < 0 { '-' } else { '+' };
    let (hours, rest) = (minutes.abs() / 60, minutes.abs() % 60);
    format!(
        "D:{}{sign}{hours:02}'{rest:02}'",
        t.naive_local().format("%Y%m%d%H%M%S")
    )
}

/// The resolution of a file, as its page in the PDF has it: its own, or `fallback`.
fn file_dpi(path: &Path, fallback: Dpi) -> Dpi {
    io::read_dpi(path)
        .ok()
        .flatten()
        .filter(Dpi::is_plausible)
        .unwrap_or(fallback)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// CCITT Group 4; `black_is_1` when 0 bits are white in the decoded image.
    G4 {
        black_is_1: bool,
    },
    /// Lossless JBIG2, 1 for black.
    Jbig2,
    Jpeg,
    /// Zlib with a PNG predictor in front of every row.
    Flate,
}

impl Encoding {
    fn name(self) -> &'static str {
        match self {
            Encoding::G4 { .. } => "ccitt_g4",
            Encoding::Jbig2 => "jbig2",
            Encoding::Jpeg => "jpeg",
            Encoding::Flate => "flate",
        }
    }
}

/// An output file, encoded for a PDF: one image, or the two layers of a mixed page.
struct PageImage {
    width: u32,
    height: u32,
    dpi: Dpi,
    /// Painted in their order.
    layers: Vec<Layer>,
}

/// An image on a page of a PDF.
struct Layer {
    /// Where it is on the page, pixels from the top left corner.
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    /// 1 (gray or black and white) or 3 (RGB).
    colors: u8,
    encoding: Encoding,
    data: Vec<u8>,
    /// A stencil mask (`/ImageMask`): its black pixels painted in this color (RGB), the others
    /// left as they are.
    fill: Option<[u8; 3]>,
}

impl PageImage {
    /// The page as one image covering it.
    fn whole(
        width: u32,
        height: u32,
        dpi: Dpi,
        colors: u8,
        encoding: Encoding,
        data: Vec<u8>,
    ) -> Self {
        let layer = Layer {
            x: 0,
            y: 0,
            width,
            height,
            colors,
            encoding,
            data,
            fill: None,
        };
        Self {
            width,
            height,
            dpi,
            layers: vec![layer],
        }
    }

    fn encoding_name(&self) -> &'static str {
        // Text of a few colors, each a mask.
        if self.layers.len() > 1 && self.layers.iter().all(|l| l.fill.is_some()) {
            return match self.layers[0].encoding {
                Encoding::Jbig2 => "jbig2_colors",
                _ => "ccitt_g4_colors",
            };
        }
        match self.layers.as_slice() {
            [one] => one.encoding.name(),
            [pictures, text] => match (pictures.encoding, text.encoding) {
                (Encoding::Jpeg, Encoding::Jbig2) => "jpeg+jbig2",
                (Encoding::Jpeg, _) => "jpeg+ccitt_g4",
                (_, Encoding::Jbig2) => "flate+jbig2",
                _ => "flate+ccitt_g4",
            },
            _ => "mixed",
        }
    }

    fn bytes(&self) -> usize {
        self.layers.iter().map(|l| l.data.len()).sum()
    }
}

impl Layer {
    fn xobject_dict(&self) -> String {
        let (w, h) = (self.width, self.height);
        let space = if self.fill.is_some() {
            "/ImageMask true".to_string()
        } else if self.colors == 3 {
            "/ColorSpace /DeviceRGB".to_string()
        } else {
            "/ColorSpace /DeviceGray".to_string()
        };
        let head = format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} {space}");
        match self.encoding {
            Encoding::G4 { black_is_1 } => format!(
                "{head} /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 \
                 /Columns {w} /Rows {h}{} >>",
                if black_is_1 { " /BlackIs1 true" } else { "" }
            ),
            Encoding::Jbig2 => format!("{head} /BitsPerComponent 1 /Filter /JBIG2Decode"),
            Encoding::Jpeg => format!("{head} /BitsPerComponent 8 /Filter /DCTDecode"),
            Encoding::Flate => format!(
                "{head} /BitsPerComponent 8 /Filter /FlateDecode /DecodeParms << /Predictor 15 \
                 /Colors {} /BitsPerComponent 8 /Columns {w} >>",
                self.colors
            ),
        }
    }
}

/// Reads an output file and encodes it for a PDF.
fn encode_page(path: &Path, options: &PdfOptions, fallback_dpi: Dpi) -> Result<PageImage> {
    let dpi = file_dpi(path, fallback_dpi);
    if let Some((data, (width, height), black_is_1)) = tiff_g4_strip(path) {
        // The G4 data of the file as it is, or its pixels in JBIG2.
        let pixels = match options.bilevel_compression {
            PdfBilevelCompression::Jbig2 => jbig2::decode_g4(&data, width, height, black_is_1),
            PdfBilevelCompression::CcittG4 => None,
        };
        return Ok(match pixels {
            Some(img) => {
                let (encoding, data) = encode_bilevel(&img, options)?;
                PageImage::whole(width, height, dpi, 1, encoding, data)
            }
            None => PageImage::whole(width, height, dpi, 1, Encoding::G4 { black_is_1 }, data),
        });
    }
    let ((width, height), samples, colors) =
        match decode::decode(BufReader::new(File::open(path)?), path)? {
            Pixels::Gray(g) => (g.size(), g.into_raw(), 1),
            Pixels::Rgb(c) => (c.size(), c.into_raw(), 3),
        };
    if width == 0 || height == 0 {
        bail!("empty image");
    }
    let tones = Tones::of(&samples, colors as usize);
    // Black-and-white files: only black and white in them.
    if tones.pure == tones.pixels {
        let bytes: Vec<u8> = (0..tones.pixels)
            .map(|i| u8::from(samples[i * colors as usize] == 0))
            .collect();
        let img = BinaryImage::from_bytes(width, height, &bytes);
        let (encoding, data) = encode_bilevel(&img, options)?;
        return Ok(PageImage::whole(width, height, dpi, 1, encoding, data));
    }
    let (encoding, data) = encode_tones(&samples, width, height, colors, options)?;
    let mut best = PageImage::whole(width, height, dpi, colors, encoding, data);
    let layered = |layers| PageImage {
        width,
        height,
        dpi,
        layers,
    };
    // A mixed page in two layers, a page of a few colors in a mask for each: if smaller.
    if tones.is_mixed() {
        let split = layered(mixed_layers(&samples, width, height, colors, options)?);
        if split.bytes() < best.bytes() {
            best = split;
        }
    }
    if let Some(layers) = color_masks(&samples, width, colors, options)? {
        let masks = layered(layers);
        if masks.bytes() < best.bytes() {
            best = masks;
        }
    }
    // A page of flat colors on white paper, as text in its colors, is smaller in Flate than in
    // JPEG, and sharper.
    if options.image_compression == PdfImageCompression::Jpeg
        && best.layers.len() == 1
        && tones.white * 2 >= tones.pixels
        && has_few_colors(&samples, colors as usize, FLAT_COLORS)
    {
        let flate = PdfOptions {
            image_compression: PdfImageCompression::Flate,
            ..options.clone()
        };
        let (encoding, data) = encode_tones(&samples, width, height, colors, &flate)?;
        let lossless = PageImage::whole(width, height, dpi, colors, encoding, data);
        if lossless.bytes() < best.bytes() {
            best = lossless;
        }
    }
    Ok(best)
}

/// How many pixels of an image are pure black or white.
struct Tones {
    pixels: usize,
    /// Black or white in every channel.
    pure: usize,
    black: usize,
    white: usize,
}

impl Tones {
    fn of(samples: &[u8], colors: usize) -> Self {
        let (mut pure, mut black) = (0, 0);
        for px in samples.chunks_exact(colors) {
            if px.iter().all(|&v| v == 0) {
                pure += 1;
                black += 1;
            } else if px.iter().all(|&v| v == 255) {
                pure += 1;
            }
        }
        Self {
            pixels: samples.len() / colors,
            pure,
            black,
            white: pure - black,
        }
    }

    /// Text in black and white with pictures, as the mixed mode writes it: a quarter of the
    /// page or more pure black or white, and some black (1 in 2000 pixels).
    fn is_mixed(&self) -> bool {
        self.pure * 4 >= self.pixels && self.black * 2000 >= self.pixels
    }
}

/// A black-and-white image for a PDF, as `options` want it.
fn encode_bilevel(img: &BinaryImage, options: &PdfOptions) -> Result<(Encoding, Vec<u8>)> {
    Ok(match options.bilevel_compression {
        PdfBilevelCompression::CcittG4 if img.width() <= G4_MAX_WIDTH => {
            (Encoding::G4 { black_is_1: false }, io::encode_g4(img)?)
        }
        _ => (Encoding::Jbig2, jbig2::encode(img)),
    })
}

/// A color or grayscale image for a PDF, as `options` want it.
fn encode_tones(
    samples: &[u8],
    width: u32,
    height: u32,
    colors: u8,
    options: &PdfOptions,
) -> Result<(Encoding, Vec<u8>)> {
    Ok(match options.image_compression {
        PdfImageCompression::Jpeg => {
            use image::ImageEncoder;
            let mut buf = Vec::new();
            let quality = options.jpeg_quality.clamp(1, 100);
            let color = if colors == 3 {
                image::ExtendedColorType::Rgb8
            } else {
                image::ExtendedColorType::L8
            };
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality)
                .write_image(samples, width, height, color)?;
            (Encoding::Jpeg, buf)
        }
        PdfImageCompression::Flate => {
            let filtered = paeth_rows(samples, width as usize * colors as usize, colors as usize);
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(&filtered)?;
            (Encoding::Flate, enc.finish()?)
        }
    })
}

/// The most colors of a page of flat colors (half of it white at least), which the PDF tries in
/// Flate too.
const FLAT_COLORS: usize = 4096;

/// Whether an image has at most `limit` colors.
fn has_few_colors(samples: &[u8], colors: usize, limit: usize) -> bool {
    let mut seen = std::collections::HashSet::new();
    let mut last = None;
    for px in samples.chunks_exact(colors) {
        if last == Some(px) {
            continue;
        }
        last = Some(px);
        if seen.insert(px) && seen.len() > limit {
            return false;
        }
    }
    true
}

/// The most colors (white aside) a page is written in a mask for each.
const MAX_MASK_COLORS: usize = 64;

/// A page of at most [`MAX_MASK_COLORS`] colors besides white (text in a few colors,
/// posterized pages) as a mask for each, cut to the box of its pixels; `None` for a page of
/// more colors, or none.
fn color_masks(
    samples: &[u8],
    width: u32,
    colors: u8,
    options: &PdfOptions,
) -> Result<Option<Vec<Layer>>> {
    let c = colors as usize;
    let w = width as usize;
    // Each pixel the index of its color, 0 for white.
    let mut palette: Vec<[u8; 3]> = Vec::new();
    let mut boxes: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut index = vec![0u8; samples.len() / c];
    let mut last = (None, 0u8);
    for (i, px) in samples.chunks_exact(c).enumerate() {
        let color = if c == 3 {
            [px[0], px[1], px[2]]
        } else {
            [px[0]; 3]
        };
        if color == [0xff; 3] {
            continue;
        }
        let k = if last.0 == Some(color) {
            last.1
        } else {
            let k = match palette.iter().position(|&p| p == color) {
                Some(k) => k,
                None if palette.len() == MAX_MASK_COLORS => return Ok(None),
                None => {
                    palette.push(color);
                    boxes.push((usize::MAX, usize::MAX, 0, 0));
                    palette.len() - 1
                }
            } as u8;
            last = (Some(color), k);
            k
        };
        index[i] = k + 1;
        let (x, y) = (i % w, i / w);
        let b = &mut boxes[k as usize];
        *b = (b.0.min(x), b.1.min(y), b.2.max(x + 1), b.3.max(y + 1));
    }
    if palette.is_empty() {
        return Ok(None);
    }
    let mut layers = Vec::with_capacity(palette.len());
    for (k, (&color, &(x0, y0, x1, y1))) in palette.iter().zip(&boxes).enumerate() {
        let (bw, bh) = (x1 - x0, y1 - y0);
        let mut bytes = Vec::with_capacity(bw * bh);
        for y in y0..y1 {
            bytes.extend(
                index[y * w + x0..y * w + x1]
                    .iter()
                    .map(|&i| u8::from(i == k as u8 + 1)),
            );
        }
        let mask = BinaryImage::from_bytes(bw as u32, bh as u32, &bytes);
        let (encoding, data) = encode_bilevel(&mask, options)?;
        layers.push(Layer {
            x: x0 as u32,
            y: y0 as u32,
            width: bw as u32,
            height: bh as u32,
            colors: 1,
            encoding,
            data,
            fill: Some(color),
        });
    }
    Ok(Some(layers))
}

/// The two layers of a mixed page: its pictures (the pixels neither pure black nor white),
/// cut to the box around them, with the black in that box made white; then the black of the
/// page as a mask. No pictures, no first layer.
fn mixed_layers(
    samples: &[u8],
    width: u32,
    height: u32,
    colors: u8,
    options: &PdfOptions,
) -> Result<Vec<Layer>> {
    let c = colors as usize;
    let (w, h) = (width as usize, height as usize);
    let mut black = vec![0u8; w * h];
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (i, px) in samples.chunks_exact(c).enumerate() {
        if px.iter().all(|&v| v == 0) {
            black[i] = 1;
        } else if !px.iter().all(|&v| v == 255) {
            let (x, y) = (i % w, i / w);
            x0 = x0.min(x);
            x1 = x1.max(x + 1);
            y0 = y0.min(y);
            y1 = y1.max(y + 1);
        }
    }
    let mut layers = Vec::with_capacity(2);
    if x0 < x1 {
        let (bw, bh) = (x1 - x0, y1 - y0);
        let mut cut = Vec::with_capacity(bw * bh * c);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = y * w + x;
                if black[i] == 1 {
                    cut.extend(std::iter::repeat_n(255, c));
                } else {
                    cut.extend_from_slice(&samples[i * c..(i + 1) * c]);
                }
            }
        }
        let (encoding, data) = encode_tones(&cut, bw as u32, bh as u32, colors, options)?;
        layers.push(Layer {
            x: x0 as u32,
            y: y0 as u32,
            width: bw as u32,
            height: bh as u32,
            colors,
            encoding,
            data,
            fill: None,
        });
    }
    let mask = BinaryImage::from_bytes(width, height, &black);
    let (encoding, data) = encode_bilevel(&mask, options)?;
    layers.push(Layer {
        x: 0,
        y: 0,
        width,
        height,
        colors: 1,
        encoding,
        data,
        fill: Some([0; 3]),
    });
    Ok(layers)
}

/// The rows of `samples` (`row` bytes each, `bpp` bytes per pixel), each after the PNG filter
/// byte 4 and filtered with the Paeth predictor (what `/Predictor 15` undoes).
fn paeth_rows(samples: &[u8], row: usize, bpp: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() + samples.len() / row.max(1));
    let zero = vec![0u8; row];
    let mut above: &[u8] = &zero;
    for line in samples.chunks_exact(row) {
        out.push(4);
        for i in 0..row {
            let a = if i >= bpp { line[i - bpp] } else { 0 };
            let b = above[i];
            let c = if i >= bpp { above[i - bpp] } else { 0 };
            let p = a as i16 + b as i16 - c as i16;
            let (pa, pb, pc) = (
                (p - a as i16).abs(),
                (p - b as i16).abs(),
                (p - c as i16).abs(),
            );
            let pred = if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                b
            } else {
                c
            };
            out.push(line[i].wrapping_sub(pred));
        }
        above = line;
    }
    out
}

/// The CCITT G4 data of a TIFF file in one strip, as it is, with the size of the image and
/// whether 0 bits are black in it (`BlackIsZero`); `None` for any other file.
fn tiff_g4_strip(path: &Path) -> Option<(Vec<u8>, (u32, u32), bool)> {
    use tiff::tags::Tag;
    let mut f = BufReader::new(File::open(path).ok()?);
    let mut magic = [0u8; 4];
    f.read_exact(&mut magic).ok()?;
    if &magic != b"II*\0" && &magic != b"MM\0*" {
        return None;
    }
    f.rewind().ok()?;
    let mut dec = tiff::decoder::Decoder::new(f).ok()?;
    let tag = |dec: &mut tiff::decoder::Decoder<_>, t: Tag, default: u32| -> Option<u32> {
        match dec.find_tag_unsigned::<u32>(t) {
            Ok(v) => Some(v.unwrap_or(default)),
            Err(_) => None,
        }
    };
    if tag(&mut dec, Tag::Compression, 1)? != 4
        || tag(&mut dec, Tag::BitsPerSample, 1)? != 1
        || tag(&mut dec, Tag::SamplesPerPixel, 1)? != 1
        || tag(&mut dec, Tag::FillOrder, 1)? != 1
        || tag(&mut dec, Tag::Orientation, 1)? != 1
        // Uncompressed mode, which PDF readers need not understand.
        || tag(&mut dec, Tag::Unknown(293), 0)? & 2 != 0
    {
        return None;
    }
    let black_is_1 = match tag(&mut dec, Tag::PhotometricInterpretation, 0)? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let (width, height) = dec.dimensions().ok()?;
    memory::check_image(width.into(), height.into(), 1, 1).ok()?;
    let offsets = dec.get_tag_u64_vec(Tag::StripOffsets).ok()?;
    let counts = dec.get_tag_u64_vec(Tag::StripByteCounts).ok()?;
    let ([offset], [count]) = (offsets.as_slice(), counts.as_slice()) else {
        return None;
    };
    let f = dec.inner();
    f.seek(SeekFrom::Start(*offset)).ok()?;
    let mut data = Vec::new();
    f.take(*count).read_to_end(&mut data).ok()?;
    (data.len() as u64 == *count).then_some((data, (width, height), black_is_1))
}

/// A number for a PDF: at most 4 decimals, no trailing zeros.
pub(crate) fn num(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// What a PDF says of its book.
struct About {
    title: Option<String>,
    author: Option<String>,
    language: Option<String>,
}

/// Object 1 is the catalog, 2 the page tree, 3 the document information; the pages follow.
const CATALOG: usize = 1;
const PAGES: usize = 2;
const INFO: usize = 3;

/// The largest file whose cross-reference table can hold the offsets, of 10 digits.
const MAX_SIZE: u64 = 9_999_999_999;

/// Writes the objects of a PDF one after the other, and the cross-reference table at the end.
struct PdfWriter<W: Write> {
    w: W,
    pos: u64,
    /// Offsets of the objects, by number (0 is the head of the free list).
    offsets: Vec<u64>,
    /// The font of the text of OCR, once written.
    font: Option<usize>,
}

/// `data` compressed with zlib, for `/FlateDecode`.
fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data)?;
    Ok(enc.finish()?)
}

impl<W: Write> PdfWriter<W> {
    fn new(w: W) -> Result<Self> {
        let mut pdf = Self {
            w,
            pos: 0,
            offsets: vec![0; INFO + 1],
            font: None,
        };
        // A comment with bytes above 127 tells transfer programs the file is binary.
        pdf.raw(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len() as u64;
        ensure!(self.pos <= MAX_SIZE, "a PDF cannot be larger than 10 GB");
        Ok(())
    }

    fn alloc(&mut self) -> usize {
        self.offsets.push(0);
        self.offsets.len() - 1
    }

    fn object(&mut self, id: usize, dict: &str) -> Result<()> {
        self.offsets[id] = self.pos;
        self.raw(format!("{id} 0 obj\n<< {dict} >>\nendobj\n").as_bytes())
    }

    fn stream(&mut self, id: usize, dict: &str, data: &[u8]) -> Result<()> {
        self.offsets[id] = self.pos;
        self.raw(format!("{id} 0 obj\n<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes())?;
        self.raw(data)?;
        self.raw(b"\nendstream\nendobj\n")
    }

    /// The font of the text of OCR ([`text`]): its object number, the objects written the
    /// first time.
    fn ocr_font(&mut self) -> Result<usize> {
        if let Some(font) = self.font {
            return Ok(font);
        }
        let (font, cid, descriptor, program, map, unicode) = (
            self.alloc(),
            self.alloc(),
            self.alloc(),
            self.alloc(),
            self.alloc(),
            self.alloc(),
        );
        let ttf = text::glyphless_font();
        self.stream(
            program,
            &format!("/Length1 {} /Filter /FlateDecode", ttf.len()),
            &deflate(&ttf)?,
        )?;
        self.stream(
            map,
            "/Filter /FlateDecode",
            &deflate(&text::cid_to_gid_map())?,
        )?;
        self.stream(
            unicode,
            "/Filter /FlateDecode",
            &deflate(text::to_unicode_cmap().as_bytes())?,
        )?;
        self.object(
            descriptor,
            &format!(
                "/Type /FontDescriptor /FontName /{FONT_NAME} /Flags 5 /FontBBox [0 -200 500 \
                 800] /ItalicAngle 0 /Ascent 800 /Descent -200 /CapHeight 700 /StemV 80 \
                 /FontFile2 {program} 0 R"
            ),
        )?;
        self.object(
            cid,
            &format!(
                "/Type /Font /Subtype /CIDFontType2 /BaseFont /{FONT_NAME} /CIDSystemInfo << \
                 /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor \
                 {descriptor} 0 R /DW 500 /CIDToGIDMap {map} 0 R"
            ),
        )?;
        self.object(
            font,
            &format!(
                "/Type /Font /Subtype /Type0 /BaseFont /{FONT_NAME} /Encoding /Identity-H \
                 /DescendantFonts [{cid} 0 R] /ToUnicode {unicode} 0 R"
            ),
        )?;
        self.font = Some(font);
        Ok(font)
    }

    /// A page with `image` filling it, and the content stream `text` over it (the text of
    /// OCR, [`text::text_layer`], or nothing); its object number.
    fn page(&mut self, image: &PageImage, text: &str) -> Result<usize> {
        let font = if text.is_empty() {
            None
        } else {
            Some(self.ocr_font()?)
        };
        let (page, contents) = (self.alloc(), self.alloc());
        let (sx, sy) = (
            72.0 / image.dpi.x.max(1) as f64,
            72.0 / image.dpi.y.max(1) as f64,
        );
        let mut draws = Vec::with_capacity(image.layers.len());
        let mut xobjects = Vec::with_capacity(image.layers.len());
        for (n, l) in image.layers.iter().enumerate() {
            let id = self.alloc();
            self.stream(id, &l.xobject_dict(), &l.data)?;
            xobjects.push(format!("/Im{n} {id} 0 R"));
            // PDF pages go up from the bottom.
            let (lw, lh) = (num(l.width as f64 * sx), num(l.height as f64 * sy));
            let (lx, ly) = (
                num(l.x as f64 * sx),
                num((image.height - l.y - l.height) as f64 * sy),
            );
            let paint = match l.fill {
                Some([v, g, b]) if v == g && g == b => format!("{} g ", num(v as f64 / 255.0)),
                Some(c) => {
                    let [r, g, b] = c.map(|v| num(v as f64 / 255.0));
                    format!("{r} {g} {b} rg ")
                }
                None => String::new(),
            };
            draws.push(format!("q {paint}{lw} 0 0 {lh} {lx} {ly} cm /Im{n} Do Q"));
        }
        let w = num(image.width as f64 * sx);
        let h = num(image.height as f64 * sy);
        let draw = draws.join("\n");
        let fonts = match font {
            Some(f) => {
                let all = format!("{draw}\n{text}");
                self.stream(contents, "/Filter /FlateDecode", &deflate(all.as_bytes())?)?;
                format!(" /Font << /{FONT} {f} 0 R >>")
            }
            None => {
                self.stream(contents, "", draw.as_bytes())?;
                String::new()
            }
        };
        self.object(
            page,
            &format!(
                "/Type /Page /Parent {PAGES} 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject \
                 << {} >>{fonts} >> /Contents {contents} 0 R",
                xobjects.join(" ")
            ),
        )?;
        Ok(page)
    }

    /// The page tree with `kids`, the catalog, the information and the cross-reference table;
    /// the size of the file.
    fn finish(mut self, kids: &[usize], about: &About) -> Result<u64> {
        let refs: Vec<String> = kids.iter().map(|k| format!("{k} 0 R")).collect();
        self.object(
            PAGES,
            &format!(
                "/Type /Pages /Kids [{}] /Count {}",
                refs.join(" "),
                kids.len()
            ),
        )?;
        let mut catalog = format!("/Type /Catalog /Pages {PAGES} 0 R");
        if let Some(l) = &about.language {
            catalog += &format!(" /Lang {}", text_string(l));
        }
        if about.title.is_some() {
            // In the title of the window of a reader, instead of the name of the file.
            catalog += " /ViewerPreferences << /DisplayDocTitle true >>";
        }
        self.object(CATALOG, &catalog)?;
        let mut names = String::new();
        for (key, value) in [("Title", &about.title), ("Author", &about.author)] {
            if let Some(v) = value {
                names += &format!("/{key} {} ", text_string(v));
            }
        }
        self.object(
            INFO,
            &format!(
                "{names}/Producer (ScanTailor Universal \\(Rust port\\)) /CreationDate ({})",
                pdf_date(&chrono::Local::now())
            ),
        )?;
        let xref = self.pos;
        let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", self.offsets.len());
        for off in &self.offsets[1..] {
            table.push_str(&format!("{off:010} 00000 n \n"));
        }
        table.push_str(&format!(
            "trailer\n<< /Size {} /Root {CATALOG} 0 R /Info {INFO} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            self.offsets.len()
        ));
        self.raw(table.as_bytes())?;
        self.w.flush()?;
        Ok(self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{OutputFormat, OutputImage, TiffCompression, save_image};
    use crate::stages::split::SubPage;
    use scantailor_imageproc::{GrayImage, RgbImage};

    fn page(image: usize) -> PageId {
        PageId {
            image,
            sub: SubPage::Single,
        }
    }

    /// The objects of a PDF by number, found through its cross-reference table, which must
    /// point at each of them.
    fn parse_objects(pdf: &[u8]) -> Vec<(usize, Vec<u8>)> {
        let text = String::from_utf8_lossy(pdf);
        assert!(text.starts_with("%PDF-1.4\n"));
        assert!(text.ends_with("%%EOF\n"));
        let startxref: usize = text
            .rsplit("startxref\n")
            .next()
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let xref = &pdf[startxref..];
        assert!(xref.starts_with(b"xref\n0 "));
        let xref_text = String::from_utf8_lossy(xref);
        let mut lines = xref_text.lines().skip(1);
        let count: usize = lines
            .next()
            .unwrap()
            .split(' ')
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut objects = Vec::new();
        for (id, line) in lines.take(count).enumerate() {
            assert_eq!(line.len(), 19, "xref entries are 20 bytes: {line:?}");
            if id == 0 {
                assert_eq!(line, "0000000000 65535 f ");
                continue;
            }
            let off: usize = line[..10].parse().unwrap();
            let head = format!("{id} 0 obj\n");
            assert!(pdf[off..].starts_with(head.as_bytes()), "object {id}");
            let end = off + find(&pdf[off..], b"endobj\n").unwrap();
            objects.push((id, pdf[off + head.len()..end].to_vec()));
        }
        assert!(
            xref_text.contains(&format!("/Size {count} /Root 1 0 R")),
            "{xref_text}"
        );
        objects
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    fn dict(obj: &[u8]) -> String {
        let end = find(obj, b"stream\n").unwrap_or(obj.len());
        String::from_utf8_lossy(&obj[..end]).into_owned()
    }

    /// The data of a stream object, checked against its `/Length`.
    fn stream_data(obj: &[u8]) -> Vec<u8> {
        let d = dict(obj);
        let len: usize = d
            .split("/Length ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        let start = find(obj, b"stream\n").unwrap() + 7;
        assert_eq!(&obj[start + len..], b"\nendstream\n");
        obj[start..start + len].to_vec()
    }

    #[test]
    fn dates_have_their_offset() {
        use chrono::{FixedOffset, TimeZone};
        let at = |offset: i32| {
            let zone = FixedOffset::east_opt(offset * 60).unwrap();
            pdf_date(&zone.with_ymd_and_hms(2026, 12, 30, 20, 5, 9).unwrap())
        };
        assert_eq!(at(-180), "D:20261230200509-03'00'");
        assert_eq!(at(330), "D:20261230200509+05'30'");
        assert_eq!(at(0), "D:20261230200509+00'00'");
    }

    #[test]
    fn pdf_structure_and_images() {
        let dir = std::env::temp_dir().join(format!("st-pdf-{}", std::process::id()));
        let bw = crate::io::tests::busy_bilevel(700, 900, 3);
        let rgb = RgbImage::from_raw(
            64,
            48,
            (0..64 * 48 * 3).map(|i| (i * 7 % 251) as u8).collect(),
        );
        let mut gray = GrayImage::new(40, 30);
        for (i, v) in gray.data_mut().iter_mut().enumerate() {
            *v = (i % 200) as u8 + 20;
        }
        let files = [
            (
                OutputImage::Bilevel(bw.clone()),
                "a.tif",
                TiffCompression::G4,
                300,
            ),
            (
                OutputImage::Bilevel(bw.clone()),
                "b.tif",
                TiffCompression::Lzw,
                600,
            ),
            (
                OutputImage::Rgb(rgb.clone()),
                "c.tif",
                TiffCompression::Lzw,
                200,
            ),
            (
                OutputImage::Gray(gray.clone()),
                "d.png",
                TiffCompression::Lzw,
                150,
            ),
        ];
        let mut sources = Vec::new();
        for (i, (img, name, comp, dpi)) in files.iter().enumerate() {
            let p = dir.join(name);
            let fmt = if name.ends_with("png") {
                OutputFormat::Png
            } else {
                OutputFormat::Tiff
            };
            save_image(img, &p, fmt, Dpi::square(*dpi), *comp).unwrap();
            sources.push(PdfSource {
                page: page(i),
                file: p,
                warning: None,
                ocr: Default::default(),
            });
        }
        // A page whose file cannot be read is left out.
        std::fs::write(dir.join("broken.tif"), b"II*\0garbage").unwrap();
        sources.insert(
            2,
            PdfSource {
                page: page(9),
                file: dir.join("broken.tif"),
                warning: None,
                ocr: Default::default(),
            },
        );
        for (compression, bilevel) in [
            (PdfImageCompression::Jpeg, PdfBilevelCompression::CcittG4),
            (PdfImageCompression::Flate, PdfBilevelCompression::Jbig2),
        ] {
            let out = dir.join(format!("book-{compression:?}.pdf"));
            let options = PdfOptions {
                bilevel_compression: bilevel,
                image_compression: compression,
                jpeg_quality: 90,
                ..Default::default()
            };
            let mut calls = Vec::new();
            let report = write_pdf(
                &sources,
                &out,
                &options,
                Dpi::square(600),
                2,
                None,
                &mut |step, done, total| {
                    assert_eq!(step, PdfStep::Writing);
                    calls.push((done, total));
                    true
                },
            )
            .unwrap();
            assert_eq!(calls.last(), Some(&(5, 5)));
            let pages: Vec<usize> = report.pages.iter().map(|p| p.page.image).collect();
            assert_eq!(pages, vec![0, 1, 2, 3]);
            assert_eq!(report.skipped.len(), 1);
            assert_eq!(report.skipped[0].page, page(9));
            assert_eq!(report.skipped[0].cause, SkipCause::Unreadable);
            let encodings: Vec<&str> = report.pages.iter().map(|p| p.encoding).collect();
            let color = if compression == PdfImageCompression::Jpeg {
                "jpeg"
            } else {
                "flate"
            };
            let bw_name = if bilevel == PdfBilevelCompression::Jbig2 {
                "jbig2"
            } else {
                "ccitt_g4"
            };
            assert_eq!(encodings, vec![bw_name, bw_name, color, color]);
            let bytes = std::fs::read(&out).unwrap();
            assert_eq!(report.bytes, bytes.len() as u64);
            assert!(!dir.join(format!("book-{compression:?}.pdf.part")).exists());

            let objects = parse_objects(&bytes);
            let get = |id: usize| &objects.iter().find(|(i, _)| *i == id).unwrap().1;
            assert!(dict(get(1)).contains("/Type /Catalog /Pages 2 0 R"));
            let tree = dict(get(2));
            assert!(tree.contains("/Count 4"), "{tree}");
            let kids: Vec<usize> = tree
                .split("/Kids [")
                .nth(1)
                .unwrap()
                .split(']')
                .next()
                .unwrap()
                .split(" 0 R")
                .filter_map(|s| s.trim().parse().ok())
                .collect();
            assert_eq!(kids.len(), 4);
            // Page sizes come from the resolution of each file: 700 px at 300 DPI = 168 pt.
            let sizes = ["168 216", "84 108", "23.04 17.28", "19.2 14.4"];
            for (n, kid) in kids.iter().enumerate() {
                let p = dict(get(*kid));
                assert!(p.contains("/Type /Page /Parent 2 0 R"), "{p}");
                assert!(p.contains(&format!("/MediaBox [0 0 {}]", sizes[n])), "{p}");
                let num_after = |key: &str| -> usize {
                    p.split(key)
                        .nth(1)
                        .unwrap()
                        .trim()
                        .split(' ')
                        .next()
                        .unwrap()
                        .parse()
                        .unwrap()
                };
                let contents =
                    String::from_utf8(stream_data(get(num_after("/Contents ")))).unwrap();
                let (w, h) = sizes[n].split_once(' ').unwrap();
                assert_eq!(contents, format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q"));
                let image = get(num_after("/Im0 "));
                let d = dict(image);
                let data = stream_data(image);
                assert!(d.contains("/Type /XObject /Subtype /Image"), "{d}");
                match n {
                    0 | 1 if bilevel == PdfBilevelCompression::Jbig2 => {
                        assert!(d.contains("/Width 700 /Height 900 /ColorSpace /DeviceGray"));
                        assert!(
                            d.contains("/BitsPerComponent 1 /Filter /JBIG2Decode"),
                            "{d}"
                        );
                        assert!(!d.contains("/Decode"), "{d}");
                        // The same data whether decoded from the G4 TIFF or from the LZW one.
                        assert_eq!(data, super::jbig2::encode(&bw));
                        let settings = hayro_jbig2::DecodeSettings::default();
                        let page = hayro_jbig2::Page::new_embedded(&data, None, &settings);
                        let back = page.unwrap().decode().unwrap().data_u8().unwrap();
                        let back = GrayImage::from_raw(700, 900, back);
                        assert_eq!(BinaryImage::from_gray(&back, 128), bw);
                    }
                    0 | 1 => {
                        assert!(d.contains("/Width 700 /Height 900 /ColorSpace /DeviceGray"));
                        assert!(d.contains("/BitsPerComponent 1 /Filter /CCITTFaxDecode"));
                        assert!(d.contains("/K -1 /Columns 700 /Rows 900"), "{d}");
                        assert!(!d.contains("BlackIs1"));
                        // The same data whether copied from the G4 TIFF or encoded again.
                        assert_eq!(data, crate::io::encode_g4(&bw).unwrap());
                    }
                    2 if compression == PdfImageCompression::Jpeg => {
                        assert!(d.contains("/ColorSpace /DeviceRGB /BitsPerComponent 8"));
                        assert!(d.contains("/Filter /DCTDecode"));
                        let back = image::load_from_memory(&data).unwrap().to_rgb8();
                        assert_eq!(back.dimensions(), (64, 48));
                    }
                    3 if compression == PdfImageCompression::Jpeg => {
                        assert!(d.contains("/ColorSpace /DeviceGray /BitsPerComponent 8"));
                        let back = image::load_from_memory(&data).unwrap();
                        assert_eq!(back.color(), image::ColorType::L8);
                    }
                    _ => {
                        assert!(d.contains("/Filter /FlateDecode"), "{d}");
                        let (colors, w, raw) = if n == 2 {
                            (3, 64, rgb.data().to_vec())
                        } else {
                            (1, 40, gray.data().to_vec())
                        };
                        assert!(d.contains(&format!(
                            "/Predictor 15 /Colors {colors} /BitsPerComponent 8 /Columns {w}"
                        )));
                        let mut z = flate2::read::ZlibDecoder::new(data.as_slice());
                        let mut filtered = Vec::new();
                        z.read_to_end(&mut filtered).unwrap();
                        assert_eq!(unpaeth(&filtered, w * colors, colors), raw);
                    }
                }
            }
        }
        // Stopping before the end leaves no file.
        let out = dir.join("stopped.pdf");
        let r = write_pdf(
            &sources,
            &out,
            &PdfOptions::default(),
            Dpi::square(600),
            1,
            None,
            &mut |_, d, _| d < 2,
        );
        assert!(r.unwrap_err().is::<Cancelled>());
        assert!(!out.exists() && !dir.join("stopped.pdf.part").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Undoes [`paeth_rows`], like a PDF reader.
    fn unpaeth(data: &[u8], row: usize, bpp: usize) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::new();
        for (y, line) in data.chunks_exact(row + 1).enumerate() {
            assert_eq!(line[0], 4);
            for i in 0..row {
                let a = if i >= bpp { out[y * row + i - bpp] } else { 0 };
                let b = if y > 0 { out[(y - 1) * row + i] } else { 0 };
                let c = if y > 0 && i >= bpp {
                    out[(y - 1) * row + i - bpp]
                } else {
                    0
                };
                let p = a as i16 + b as i16 - c as i16;
                let (pa, pb, pc) = (
                    (p - a as i16).abs(),
                    (p - b as i16).abs(),
                    (p - c as i16).abs(),
                );
                let pred = if pa <= pb && pa <= pc {
                    a
                } else if pb <= pc {
                    b
                } else {
                    c
                };
                out.push(line[1 + i].wrapping_add(pred));
            }
        }
        out
    }

    #[test]
    fn numbers() {
        assert_eq!(num(168.0), "168");
        assert_eq!(num(23.04), "23.04");
        assert_eq!(num(595.27559), "595.2756");
        assert_eq!(num(0.00001), "0");
    }
}

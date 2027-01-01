//! Recognition of the text of the written pages (OCR), for the text layer of a PDF
//! ([`crate::pdf::write`]): the PDF can then be searched and its text copied.
//!
//! The text is read by [Tesseract](https://github.com/tesseract-ocr/tesseract), a program
//! installed apart ([`tesseract`]), which writes it as hOCR ([`hocr`]). What it read is kept
//! next to the output file, in `ocr/<file name>.hocr`, and taken again while the file, the
//! languages, the other settings of the page and the version of Tesseract stay the same. A page
//! can have its own languages, areas that are not read, text that lies on its side, all of it or
//! that of some areas, and drawings left out ([`OcrSettings`]).

pub mod hocr;
pub mod tesseract;

use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use scantailor_imageproc::binarize::binarize_otsu;
use scantailor_imageproc::drawings::{Drawings, drawings};
use scantailor_imageproc::{GrayImage, PointF, Rect, RgbImage};

use crate::decode::{Pixels, decode};
use crate::io::{Dpi, OutputImage, encode_png, write_whole};
use crate::params::Orientation;
use crate::stages::output::{fill_zones_gray, fill_zones_rgb, zone_spans};
pub use hocr::{OcrLine, OcrPage, OcrWord};
pub use tesseract::{Tesseract, TextLayout};

/// The text of a page, and where it comes from.
#[derive(Clone, Debug)]
pub struct Recognized {
    pub page: OcrPage,
    /// How many drawings were left out ([`OcrSettings::skip_drawings`]).
    pub drawings: usize,
    /// Read again from what an earlier recognition of the same file kept.
    pub cached: bool,
}

/// How the text of one page is read, where it is not as that of the others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcrSettings {
    /// Its languages (`por+eng`), when they are not those of the others.
    pub languages: Option<String>,
    /// Areas whose text is not read, such as logos and handwriting: polygons in pixels of the
    /// output file.
    pub ignore: Vec<Vec<PointF>>,
    /// The turn clockwise that makes its text upright, for a page whose text lies on its side.
    pub rotation: Orientation,
    /// Areas that are read apart from the rest of the page, each turned in its own way.
    pub areas: Vec<OcrArea>,
    /// Whether the drawings found on the page are left out, and its rules
    /// ([`scantailor_imageproc::drawings`]); not those of the `areas`.
    pub skip_drawings: bool,
}

impl OcrSettings {
    /// Whether the page is read as it is, but for the areas ignored.
    fn is_one_reading(&self) -> bool {
        self.rotation.is_none() && self.areas.is_empty() && !self.skip_drawings
    }
}

/// An area of a page whose text is read apart: labels here and there, as those of a drawing that
/// lies on its side. All the text that can be found in it is read, in no order.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrArea {
    /// Its corners, in pixels of the output file.
    pub polygon: Vec<PointF>,
    /// The turn clockwise that makes its text upright.
    pub rotation: Orientation,
}

/// What reads the text of the output files.
pub trait Recognizer: Sync {
    /// The text of the image file `path`, whose resolution is `dpi`, read with `settings`.
    fn recognize(&self, path: &Path, dpi: Dpi, settings: &OcrSettings) -> Result<Recognized>;
    /// The program and its version, for the report: `Tesseract 5.4.0`.
    fn engine(&self) -> String;
    /// The languages read: `por+eng`.
    fn languages(&self) -> String;
}

/// Tesseract reading the languages `languages` (joined with `+`), with the text kept next to
/// the files ([`cache_path`]).
#[derive(Clone, Debug)]
pub struct TesseractOcr {
    pub tesseract: Tesseract,
    pub languages: String,
}

impl TesseractOcr {
    /// Tesseract ([`Tesseract::find`]) for `languages`, all of which it must have.
    pub fn new(languages: &str) -> Result<Self> {
        let tesseract = Tesseract::find()?;
        let languages = tesseract.check_languages(languages)?;
        Ok(Self {
            tesseract,
            languages,
        })
    }

    /// The languages of a page with `settings`.
    fn languages_of<'a>(&'a self, settings: &'a OcrSettings) -> &'a str {
        settings.languages.as_deref().unwrap_or(&self.languages)
    }

    /// What tells whether the text kept for `path` is still its text.
    fn cache_key(&self, path: &Path, dpi: Dpi, settings: &OcrSettings) -> Result<String> {
        let meta = std::fs::metadata(path)?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Ok(format!(
            "{CACHE_MARK} source={}:{modified} dpi={}x{} languages={} engine={}{} -->",
            meta.len(),
            dpi.x,
            dpi.y,
            self.languages_of(settings),
            self.tesseract.version,
            settings_key(settings)
        ))
    }

    /// The text of `image` read in `languages`.
    fn read(
        &self,
        image: Pixels,
        languages: &str,
        dpi: Dpi,
        layout: TextLayout,
    ) -> Result<OcrPage> {
        let (width, height) = image.size();
        let has_ink = match &image {
            Pixels::Gray(g) => g.data().iter().any(|&v| v < 255),
            Pixels::Rgb(c) => c.data().iter().any(|&v| v < 255),
        };
        if !has_ink {
            return Ok(OcrPage {
                width: width as f64,
                height: height as f64,
                lines: Vec::new(),
            });
        }
        let png = encode_png(&output_image(image), dpi)?;
        let text = self.tesseract.hocr(&png, languages, dpi, layout)?;
        hocr::parse(&text).context(UNREADABLE_HOCR)
    }

    /// The text of a page that is not read as it is ([`OcrSettings::is_one_reading`]), and the
    /// number of drawings left out.
    fn read_parts(
        &self,
        path: &Path,
        dpi: Dpi,
        settings: &OcrSettings,
    ) -> Result<(OcrPage, usize)> {
        let languages = self.languages_of(settings);
        let turned_dpi = |rotation: Orientation| match rotation.quarter_turns() % 2 {
            0 => dpi,
            _ => Dpi::new(dpi.y, dpi.x),
        };
        let mut image = decode(BufReader::new(File::open(path)?), path)?;
        whiten(&mut image, &settings.ignore);
        let (width, height) = image.size();
        let size = (width as f64, height as f64);
        let border = (dpi.x.max(dpi.y) as f64 * BORDER_INCHES).ceil() as i32;
        let parts: Vec<(Rect, Pixels)> = settings
            .areas
            .iter()
            .map(|a| cut(&image, &a.polygon, border))
            .collect();
        let areas: Vec<Vec<PointF>> = settings.areas.iter().map(|a| a.polygon.clone()).collect();
        whiten(&mut image, &areas);

        let mut image = image.turned(settings.rotation.quarter_turns());
        let dpi_read = turned_dpi(settings.rotation);
        let found = settings.skip_drawings.then(|| {
            let found = drawings_of(&image, dpi_read);
            leave_out(&mut image, &found);
            found
        });
        let mut page = self.read(image, languages, dpi_read, TextLayout::Page)?;
        if let Some(found) = &found {
            drop_noise(&mut page, &found.areas);
        }
        let mut page = page.placed(settings.rotation, (0.0, 0.0), size);
        for (area, (rect, part)) in settings.areas.iter().zip(parts) {
            let part = part.turned(area.rotation.quarter_turns());
            let dpi = turned_dpi(area.rotation);
            let read = self.read(part, languages, dpi, TextLayout::Labels)?;
            page.join(read.placed(area.rotation, (rect.x as f64, rect.y as f64), size));
        }
        Ok((page, found.map_or(0, |f| f.count)))
    }
}

const UNREADABLE_HOCR: &str = "cannot read what Tesseract wrote";

/// The white around an area read apart: Tesseract misses letters at the edge of an image.
const BORDER_INCHES: f64 = 0.05;

/// A word where a drawing is stays when Tesseract is so sure of its line, and it has so many
/// letters or digits: most of the others are bits of the drawing.
const SURE_OF_A_LABEL: f32 = 80.0;
const LETTERS_OF_A_LABEL: usize = 3;

/// Leaves out of `page` the words in the `areas` of its drawings that are likely not words.
fn drop_noise(page: &mut OcrPage, areas: &[Rect]) {
    for line in &mut page.lines {
        let sure = line.confidence() >= SURE_OF_A_LABEL;
        line.words.retain(|w| {
            let letters = w.text.chars().filter(|c| c.is_alphanumeric()).count();
            let x = ((w.bbox[0] + w.bbox[2]) / 2.0) as i32;
            let y = ((w.bbox[1] + w.bbox[3]) / 2.0) as i32;
            (sure && letters >= LETTERS_OF_A_LABEL)
                || !areas
                    .iter()
                    .any(|r| (r.x..r.right()).contains(&x) && (r.y..r.bottom()).contains(&y))
        });
    }
    page.lines.retain(|l| !l.words.is_empty());
}

/// What the settings of a page other than its languages add to the key of a kept text: nothing
/// without them, as the texts kept before there were any have it.
fn settings_key(settings: &OcrSettings) -> String {
    let polygon = |p: &[PointF]| {
        let corners: Vec<String> = p.iter().map(|c| format!("{:.0},{:.0}", c.x, c.y)).collect();
        corners.join(" ")
    };
    let mut key = ignore_key(&settings.ignore);
    if !settings.rotation.is_none() {
        key += &format!(" rotation={}", settings.rotation.degrees());
    }
    if !settings.areas.is_empty() {
        let areas: Vec<String> = settings
            .areas
            .iter()
            .map(|a| format!("{}:{}", a.rotation.degrees(), polygon(&a.polygon)))
            .collect();
        key += &format!(" areas={}", areas.join(";"));
    }
    if settings.skip_drawings {
        // The number changes when the drawings are found in another way.
        key += " drawings=1";
    }
    key
}

/// The areas `ignore` in the key of a kept text: nothing without them, as the texts kept before
/// there were any have it.
fn ignore_key(ignore: &[Vec<PointF>]) -> String {
    let polygons: Vec<String> = ignore
        .iter()
        .map(|p| {
            let corners: Vec<String> = p.iter().map(|c| format!("{:.0},{:.0}", c.x, c.y)).collect();
            corners.join(" ")
        })
        .collect();
    if polygons.is_empty() {
        String::new()
    } else {
        format!(" ignore={}", polygons.join(";"))
    }
}

/// The image file `path` with the areas `ignore` made white, as a PNG file: the page Tesseract
/// reads in the place of the output file.
fn without_areas(path: &Path, dpi: Dpi, ignore: &[Vec<PointF>]) -> Result<Vec<u8>> {
    let mut image = decode(BufReader::new(File::open(path)?), path)?;
    whiten(&mut image, ignore);
    encode_png(&output_image(image), dpi)
}

fn output_image(image: Pixels) -> OutputImage {
    match image {
        Pixels::Gray(g) => OutputImage::Gray(g),
        Pixels::Rgb(c) => OutputImage::Rgb(c),
    }
}

/// Makes the areas `polygons` of `image` white.
fn whiten(image: &mut Pixels, polygons: &[Vec<PointF>]) {
    let white: Vec<(Vec<PointF>, [u8; 3])> =
        polygons.iter().map(|p| (p.clone(), [255; 3])).collect();
    match image {
        Pixels::Gray(g) => fill_zones_gray(g, &white),
        Pixels::Rgb(c) => fill_zones_rgb(c, &white),
    }
}

/// The area `polygon` of `image` cut out, with white around it, `border` pixels at least; and
/// where the cut is on the image.
fn cut(image: &Pixels, polygon: &[PointF], border: i32) -> (Rect, Pixels) {
    let (width, height) = image.size();
    let rows = zone_spans(polygon, width, height);
    let left = rows.iter().flat_map(|r| &r.1).map(|s| s.0).min();
    let right = rows.iter().flat_map(|r| &r.1).map(|s| s.1).max();
    let (Some(left), Some(right), Some(first), Some(last)) =
        (left, right, rows.first(), rows.last())
    else {
        return (
            Rect::new(0, 0, 1, 1),
            Pixels::Gray(GrayImage::filled(1, 1, 255)),
        );
    };
    let rect = Rect::from_ltrb(left as i32, first.0 as i32, right as i32, last.0 as i32 + 1);
    let rect = Rect::new(
        rect.x - border,
        rect.y - border,
        rect.w + 2 * border,
        rect.h + 2 * border,
    );
    let copy = |from: &[u8], to: &mut [u8], bytes: usize| {
        for (y, spans) in &rows {
            let (from_row, to_row) = (*y as usize * width as usize, (*y as i32 - rect.y) as usize);
            for &(x0, x1) in spans {
                let n = (x1 - x0) as usize * bytes;
                let from_at = (from_row + x0 as usize) * bytes;
                let to_at = (to_row * rect.w as usize + (x0 as i32 - rect.x) as usize) * bytes;
                to[to_at..to_at + n].copy_from_slice(&from[from_at..from_at + n]);
            }
        }
    };
    let (w, h) = (rect.w as u32, rect.h as u32);
    let part = match image {
        Pixels::Gray(g) => {
            let mut part = GrayImage::filled(w, h, 255);
            copy(g.data(), part.data_mut(), 1);
            Pixels::Gray(part)
        }
        Pixels::Rgb(c) => {
            let mut part = RgbImage::filled(w, h, [255; 3]);
            copy(c.data(), part.data_mut(), 3);
            Pixels::Rgb(part)
        }
    };
    (rect, part)
}

/// The drawings of `image`, whose resolution is `dpi`.
fn drawings_of(image: &Pixels, dpi: Dpi) -> Drawings {
    let bw = match image {
        Pixels::Gray(g) => binarize_otsu(g, 0),
        Pixels::Rgb(c) => binarize_otsu(&c.to_gray(), 0),
    };
    drawings(&bw, (dpi.x as f64, dpi.y as f64))
}

/// Makes the `drawings` of `image` white.
fn leave_out(image: &mut Pixels, drawings: &Drawings) {
    let (width, _) = image.size();
    let covers = |i: usize| drawings.covers(i as u32 % width, i as u32 / width);
    match image {
        Pixels::Gray(g) => {
            let pixels = g.data_mut().iter_mut().enumerate();
            pixels
                .filter(|(i, _)| covers(*i))
                .for_each(|(_, v)| *v = 255);
        }
        Pixels::Rgb(c) => {
            let pixels = c.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate();
            pixels
                .filter(|(i, _)| covers(*i))
                .for_each(|(_, v)| *v = [255; 3]);
        }
    }
}

/// The start of the comment of an hOCR file kept by [`TesseractOcr`].
const CACHE_MARK: &str = "<!-- scantailor-ocr";

/// The start of the comment after it that tells how many drawings were left out.
const DRAWINGS_MARK: &str = "<!-- drawings left out: ";

/// The number of drawings left out of the kept text `hocr`.
fn kept_drawings(hocr: &str) -> usize {
    let mark = hocr
        .lines()
        .take(4)
        .find_map(|l| l.strip_prefix(DRAWINGS_MARK));
    mark.and_then(|l| l.split(' ').next()?.parse().ok())
        .unwrap_or(0)
}

/// Where the text read from the output file `path` is kept: `ocr/<file name>.hocr` in its
/// folder.
pub fn cache_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".hocr");
    path.parent()
        .unwrap_or(Path::new(""))
        .join("ocr")
        .join(name)
}

impl Recognizer for TesseractOcr {
    fn recognize(&self, path: &Path, dpi: Dpi, settings: &OcrSettings) -> Result<Recognized> {
        let key = self.cache_key(path, dpi, settings)?;
        let cache = cache_path(path);
        if let Ok(kept) = std::fs::read_to_string(&cache)
            && kept.lines().take(3).any(|l| l == key)
            && let Ok(page) = hocr::parse(&kept)
        {
            return Ok(Recognized {
                page,
                drawings: kept_drawings(&kept),
                cached: true,
            });
        }
        let (page, drawings, text) = if settings.is_one_reading() {
            let image = if settings.ignore.is_empty() {
                std::fs::read(path).map_err(anyhow::Error::from)
            } else {
                without_areas(path, dpi, &settings.ignore)
            }
            .with_context(|| format!("cannot read {}", path.display()))?;
            let languages = self.languages_of(settings);
            let text = self
                .tesseract
                .hocr(&image, languages, dpi, TextLayout::Page)?;
            let page = hocr::parse(&text).context(UNREADABLE_HOCR)?;
            (page, 0, with_key(&text, &key))
        } else {
            let (page, drawings) = self.read_parts(path, dpi, settings)?;
            let key = match drawings {
                0 => key,
                n => format!("{key}\n{DRAWINGS_MARK}{n} -->"),
            };
            let text = with_key(&hocr::write(&page), &key);
            (page, drawings, text)
        };
        if let Err(e) = keep(&cache, &text) {
            log::warn!("cannot keep the text of {}: {e:#}", path.display());
        }
        Ok(Recognized {
            page,
            drawings,
            cached: false,
        })
    }

    fn engine(&self) -> String {
        format!("Tesseract {}", self.tesseract.version)
    }

    fn languages(&self) -> String {
        self.languages.clone()
    }
}

/// `hocr` with the comment `key` after its XML declaration.
fn with_key(hocr: &str, key: &str) -> String {
    let (head, body) = match hocr.strip_prefix("<?xml") {
        Some(_) => match hocr.find('\n') {
            Some(nl) => hocr.split_at(nl + 1),
            None => (hocr, ""),
        },
        None => ("", hocr),
    };
    let nl = if head.is_empty() || head.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{head}{nl}{key}\n{body}")
}

/// Writes `text` to `path` through a temporary file, so that it is whole or absent.
fn keep(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_whole(path, "hocr.part", |w| Ok(w.write_all(text.as_bytes())?))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A PNG file at 300 DPI of `text` in Helvetica, 24 points, on a white strip: a page for
    /// Tesseract to read.
    pub(crate) fn text_png(text: &str) -> Vec<u8> {
        use crate::pdf::read::{Pixels, load_page};
        use crate::pdf::testing::{TestPage, pdf};
        use image::ImageEncoder;
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "st-ocr-text-{}-{}.pdf",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let width = 30.0 + 16.0 * text.len() as f64;
        let bytes = pdf(&[TestPage {
            size: (width, 60.0),
            rotate: 0,
            images: vec![],
            content: format!("BT /F1 24 Tf 15 22 Td ({text}) Tj ET"),
        }]);
        std::fs::write(&path, bytes).unwrap();
        let page = load_page(&path, 1).unwrap();
        let _ = std::fs::remove_file(&path);
        let (w, h, gray) = match page.pixels {
            Pixels::Gray(g) => (g.width(), g.height(), g.data().to_vec()),
            Pixels::Rgb(rgb) => (
                rgb.width(),
                rgb.height(),
                rgb.data().chunks(3).map(|p| p[1]).collect(),
            ),
        };
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&gray, w, h, image::ExtendedColorType::L8)
            .unwrap();
        png
    }

    /// A folder of its own for a test.
    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("st-ocr-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Vec<PointF> {
        [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
            .map(|(x, y)| PointF::new(x, y))
            .to_vec()
    }

    /// Tesseract gets the page with the ignored areas white and the rest as it is.
    #[test]
    fn ignored_areas_are_white_for_tesseract() {
        use crate::io::{OutputFormat, TiffCompression, save_image};
        use scantailor_imageproc::{BWColor, BinaryImage, Rect};
        let dir = folder("areas");
        let mut page = BinaryImage::new(60, 40);
        page.fill_rect(Rect::new(5, 5, 20, 10), BWColor::Black);
        page.fill_rect(Rect::new(35, 20, 20, 10), BWColor::Black);
        let file = dir.join("page.tif");
        let dpi = Dpi::square(300);
        let image = OutputImage::Bilevel(page);
        save_image(&image, &file, OutputFormat::Tiff, dpi, TiffCompression::G4).unwrap();
        let png = without_areas(&file, dpi, &[rect(0.0, 0.0, 30.0, 18.0)]).unwrap();
        let read = image::load_from_memory(&png).unwrap().to_luma8();
        assert_eq!(read.dimensions(), (60, 40));
        assert_eq!(read.get_pixel(10, 10).0, [255], "ignored");
        assert_eq!(read.get_pixel(40, 25).0, [0], "read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_text_is_of_the_same_languages_and_areas() {
        let dir = folder("keys");
        let file = dir.join("page.tif");
        std::fs::write(&file, b"a page").unwrap();
        let ocr = TesseractOcr {
            tesseract: Tesseract {
                program: "tesseract".into(),
                version: "5.4.0".into(),
            },
            languages: "eng".into(),
        };
        let key_of =
            |settings: &OcrSettings| ocr.cache_key(&file, Dpi::square(300), settings).unwrap();
        let key = |languages: Option<&str>, ignore: Vec<Vec<PointF>>| {
            key_of(&OcrSettings {
                languages: languages.map(String::from),
                ignore,
                ..Default::default()
            })
        };
        // As it was before pages had settings: what was kept is still taken.
        let plain = key(None, vec![]);
        assert!(plain.ends_with(" dpi=300x300 languages=eng engine=5.4.0 -->"));
        assert_eq!(key(Some("eng"), vec![]), plain);
        assert!(key(Some("por"), vec![]).contains(" languages=por "));
        let one = key(None, vec![rect(1.0, 2.0, 3.0, 4.0)]);
        assert!(one.ends_with(" ignore=1,2 4,2 4,6 1,6 -->"), "{one}");
        assert_ne!(one, key(None, vec![rect(1.0, 2.0, 3.0, 5.0)]));
        let apart = OcrSettings {
            rotation: Orientation::Left,
            areas: vec![OcrArea {
                polygon: rect(1.0, 2.0, 3.0, 4.0),
                rotation: Orientation::Right,
            }],
            skip_drawings: true,
            ..Default::default()
        };
        let apart = key_of(&apart);
        let end = " engine=5.4.0 rotation=270 areas=90:1,2 4,2 4,6 1,6 drawings=1 -->";
        assert!(apart.ends_with(end), "{apart}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With Tesseract installed, the words of an ignored area are not read, and the page is read
    /// again when the area goes. Without it, nothing is checked.
    #[test]
    fn ignored_areas_are_not_read_when_installed() {
        let Ok(ocr) = TesseractOcr::new("eng") else {
            eprintln!("Tesseract not found: not tried");
            return;
        };
        let dir = folder("ignored");
        let file = dir.join("page.png");
        std::fs::write(&file, text_png("HELLO WORLD")).unwrap();
        let (w, h) = image::image_dimensions(&file).unwrap();
        let dpi = Dpi::square(300);
        let all = ocr.recognize(&file, dpi, &OcrSettings::default()).unwrap();
        assert_eq!(all.page.text().trim(), "HELLO WORLD");
        let second = &all.page.lines[0].words[1];
        let x = second.bbox[0] - 8.0;
        let settings = OcrSettings {
            ignore: vec![rect(x, 0.0, w as f64 - x, h as f64)],
            ..Default::default()
        };
        let first = ocr.recognize(&file, dpi, &settings).unwrap();
        assert_eq!(first.page.text().trim(), "HELLO");
        assert!(!first.cached);
        assert!(ocr.recognize(&file, dpi, &settings).unwrap().cached);
        let again = ocr.recognize(&file, dpi, &OcrSettings::default()).unwrap();
        assert!(!again.cached);
        assert_eq!(again.page.text().trim(), "HELLO WORLD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn areas_are_cut_out() {
        let mut gray = GrayImage::from_raw(40, 30, vec![9; 40 * 30]);
        gray.set(12, 11, 77);
        let colors = gray.data().iter().flat_map(|&v| [v, 3, v]).collect();
        let rgb = RgbImage::from_raw(40, 30, colors);
        // A triangle, whose corner at the bottom right is not in it.
        let polygon = [(10.0, 10.0), (20.0, 10.0), (10.0, 20.0)];
        let polygon = polygon.map(|(x, y)| PointF::new(x, y));
        let (at, part) = cut(&Pixels::Gray(gray), &polygon, 4);
        // The last row and column of the triangle have less than half a pixel.
        assert_eq!(at, Rect::new(6, 6, 17, 17));
        let Pixels::Gray(part) = part else {
            panic!("expected gray")
        };
        assert_eq!(part.size(), (17, 17));
        assert_eq!((part.get(6, 5), part.get(4, 4)), (77, 9));
        assert_eq!((part.get(3, 4), part.get(13, 13)), (255, 255));
        let (_, part) = cut(&Pixels::Rgb(rgb), &polygon, 4);
        let Pixels::Rgb(part) = part else {
            panic!("expected color")
        };
        assert_eq!((part.get(6, 5), part.get(13, 13)), ([77, 3, 77], [255; 3]));
        // Nothing of the image.
        let outside = [(50.0, 50.0), (60.0, 50.0), (60.0, 60.0)].map(|(x, y)| PointF::new(x, y));
        let (_, none) = cut(&Pixels::Gray(GrayImage::new(40, 30)), &outside, 4);
        assert_eq!(none.size(), (1, 1));
    }

    /// Words where a drawing is stay when they are sure to be a label of it.
    #[test]
    fn noise_in_drawings_goes() {
        let line = |x: f64, y: f64, text: &str, confidence: f32| {
            let bbox = [x, y, x + 20.0, y + 10.0];
            OcrLine {
                bbox,
                words: vec![OcrWord {
                    bbox,
                    text: text.into(),
                    confidence: Some(confidence),
                }],
                ..Default::default()
            }
        };
        let mut page = OcrPage {
            width: 300.0,
            height: 300.0,
            lines: vec![
                line(10.0, 10.0, "a", 30.0),
                line(110.0, 110.0, "LOGIC", 91.0),
                line(110.0, 130.0, "II", 95.0),
                line(110.0, 150.0, "NUAE", 60.0),
                line(210.0, 110.0, "b", 20.0),
            ],
        };
        drop_noise(&mut page, &[Rect::new(100, 100, 50, 100)]);
        assert_eq!(page.text(), "a\nLOGIC\nb\n");
    }

    /// With Tesseract installed: text on its side is read with the turn of its page or of its
    /// area, each word where it is, and a drawing is left out.
    #[test]
    fn turned_text_and_drawings_when_installed() {
        let Ok(ocr) = TesseractOcr::new("eng") else {
            eprintln!("Tesseract not found: not tried");
            return;
        };
        let dir = folder("turned");
        let dpi = Dpi::square(300);
        let gray = |text: &str| {
            let png = image::load_from_memory(&text_png(text)).unwrap().to_luma8();
            GrayImage::from_raw(png.width(), png.height(), png.into_raw())
        };
        let paste = |page: &mut GrayImage, part: &GrayImage, x: u32, y: u32| {
            for py in 0..part.height() {
                for px in 0..part.width() {
                    page.set(x + px, y + py, part.get(px, py));
                }
            }
        };
        let save = |page: &GrayImage, name: &str| {
            let file = dir.join(name);
            let png = encode_png(&OutputImage::Gray(page.clone()), dpi).unwrap();
            std::fs::write(&file, png).unwrap();
            file
        };
        // A title, a label on its side under it, and hatching.
        let (title, label) = (gray("HELLO WORLD"), gray("MOTOR DRIVER"));
        let turned = Pixels::Gray(label.clone()).turned(3);
        let Pixels::Gray(turned) = turned else {
            panic!("expected gray")
        };
        let mut page = GrayImage::filled(1500, 1900, 255);
        paste(&mut page, &title, 200, 100);
        paste(&mut page, &turned, 200, 600);
        let area = rect(
            190.0,
            590.0,
            turned.width() as f64 + 20.0,
            turned.height() as f64 + 20.0,
        );
        let file = save(&page, "label.png");
        let apart = OcrSettings {
            areas: vec![OcrArea {
                polygon: area.clone(),
                rotation: Orientation::Right,
            }],
            ..Default::default()
        };
        let read = ocr.recognize(&file, dpi, &apart).unwrap();
        assert_eq!(read.page.text(), "HELLO WORLD\nMOTOR DRIVER\n");
        let line = &read.page.lines[1];
        assert_eq!(line.rotation, Orientation::Right);
        // Read from the bottom up: the first word is under the second.
        let (first, second) = (line.words[0].bbox, line.words[1].bbox);
        assert!(first[1] > second[3], "{first:?} {second:?}");
        let inside = |b: &[f64; 4]| {
            b[0] >= area[0].x && b[1] >= area[0].y && b[2] <= area[2].x && b[3] <= area[2].y
        };
        assert!(inside(&first) && inside(&second), "{first:?} {second:?}");
        let kept = ocr.recognize(&file, dpi, &apart).unwrap();
        assert!(kept.cached);
        assert_eq!(kept.page.text(), read.page.text());
        assert_eq!(kept.page.lines[1].words[0].bbox, first);

        // The whole page on its side.
        let Pixels::Gray(on_side) = Pixels::Gray(page.clone()).turned(3) else {
            panic!("expected gray")
        };
        let file = save(&on_side, "side.png");
        let settings = OcrSettings {
            rotation: Orientation::Right,
            ignore: vec![rect(590.0, 0.0, 900.0, 1500.0)],
            ..Default::default()
        };
        let read = ocr.recognize(&file, dpi, &settings).unwrap();
        assert_eq!(read.page.text().trim(), "HELLO WORLD");
        assert_eq!(read.page.lines[0].rotation, Orientation::Right);
        assert_eq!((read.page.width, read.page.height), (1900.0, 1500.0));

        // A drawing in the place of the label.
        let mut page = GrayImage::filled(1500, 1900, 255);
        paste(&mut page, &title, 200, 100);
        for k in 0..12 {
            for i in 0..900 {
                let down = (i + k * 80) % 900;
                for (x, y) in [(i, down), (i, 899 - down)] {
                    for d in 0..6 {
                        page.set(300 + x + d, 700 + y, 0);
                    }
                }
            }
        }
        let file = save(&page, "drawing.png");
        let settings = OcrSettings {
            skip_drawings: true,
            ..Default::default()
        };
        for cached in [false, true] {
            let read = ocr.recognize(&file, dpi, &settings).unwrap();
            assert_eq!((read.drawings, read.cached), (1, cached));
            assert_eq!(read.page.text().trim(), "HELLO WORLD");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_paths_and_keys() {
        assert_eq!(
            cache_path(Path::new("out/page 1.tif")),
            Path::new("out/ocr/page 1.tif.hocr")
        );
        let key = "<!-- scantailor-ocr source=1:2 -->";
        let kept = with_key(hocr::tests::SAMPLE, key);
        let lines: Vec<&str> = kept.lines().take(3).collect();
        assert_eq!(lines[0], r#"<?xml version="1.0" encoding="UTF-8"?>"#);
        assert_eq!(lines[1], key);
        assert_eq!(
            hocr::parse(&kept).unwrap(),
            hocr::parse(hocr::tests::SAMPLE).unwrap()
        );
        assert_eq!(with_key("<html/>", key), format!("{key}\n<html/>"));
        assert_eq!(with_key("<?xml?>", key), format!("<?xml?>\n{key}\n"));
    }
}

//! Recognition of the text of the written pages (OCR), for the text layer of a PDF
//! ([`crate::pdf::write`]): the PDF can then be searched and its text copied.
//!
//! The text is read by [Tesseract](https://github.com/tesseract-ocr/tesseract), a program
//! installed apart ([`tesseract`]), which writes it as hOCR ([`hocr`]). What it read is kept
//! next to the output file, in `ocr/<file name>.hocr`, and taken again while the file, the
//! languages, the areas ignored and the version of Tesseract stay the same. A page can have
//! its own languages, and areas that are not read ([`OcrSettings`]).

pub mod hocr;
pub mod tesseract;

use std::fs::File;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use scantailor_imageproc::PointF;

use crate::decode::{Pixels, decode};
use crate::io::{Dpi, OutputImage, encode_png, write_whole};
use crate::stages::output::{fill_zones_gray, fill_zones_rgb};
pub use hocr::{OcrLine, OcrPage, OcrWord};
pub use tesseract::Tesseract;

/// The text of a page, and where it comes from.
#[derive(Clone, Debug)]
pub struct Recognized {
    pub page: OcrPage,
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
            ignore_key(&settings.ignore)
        ))
    }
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
    let white: Vec<(Vec<PointF>, [u8; 3])> = ignore.iter().map(|p| (p.clone(), [255; 3])).collect();
    let image = match decode(BufReader::new(File::open(path)?), path)? {
        Pixels::Gray(mut g) => {
            fill_zones_gray(&mut g, &white);
            OutputImage::Gray(g)
        }
        Pixels::Rgb(mut c) => {
            fill_zones_rgb(&mut c, &white);
            OutputImage::Rgb(c)
        }
    };
    encode_png(&image, dpi)
}

/// The start of the comment of an hOCR file kept by [`TesseractOcr`].
const CACHE_MARK: &str = "<!-- scantailor-ocr";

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
            return Ok(Recognized { page, cached: true });
        }
        let image = if settings.ignore.is_empty() {
            std::fs::read(path).map_err(anyhow::Error::from)
        } else {
            without_areas(path, dpi, &settings.ignore)
        }
        .with_context(|| format!("cannot read {}", path.display()))?;
        let text = self
            .tesseract
            .hocr(&image, self.languages_of(settings), dpi)?;
        let page = hocr::parse(&text).context("cannot read what Tesseract wrote")?;
        if let Err(e) = keep(&cache, &with_key(&text, &key)) {
            log::warn!("cannot keep the text of {}: {e:#}", path.display());
        }
        Ok(Recognized {
            page,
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
        let key = |languages: Option<&str>, ignore: Vec<Vec<PointF>>| {
            let settings = OcrSettings {
                languages: languages.map(String::from),
                ignore,
            };
            ocr.cache_key(&file, Dpi::square(300), &settings).unwrap()
        };
        // As it was before pages had settings: what was kept is still taken.
        let plain = key(None, vec![]);
        assert!(plain.ends_with(" dpi=300x300 languages=eng engine=5.4.0 -->"));
        assert_eq!(key(Some("eng"), vec![]), plain);
        assert!(key(Some("por"), vec![]).contains(" languages=por "));
        let one = key(None, vec![rect(1.0, 2.0, 3.0, 4.0)]);
        assert!(one.ends_with(" ignore=1,2 4,2 4,6 1,6 -->"), "{one}");
        assert_ne!(one, key(None, vec![rect(1.0, 2.0, 3.0, 5.0)]));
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
            languages: None,
            ignore: vec![rect(x, 0.0, w as f64 - x, h as f64)],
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

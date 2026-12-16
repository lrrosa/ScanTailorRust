//! Recognition of the text of the written pages (OCR), for the text layer of a PDF
//! ([`crate::pdf::write`]): the PDF can then be searched and its text copied.
//!
//! The text is read by [Tesseract](https://github.com/tesseract-ocr/tesseract), a program
//! installed apart ([`tesseract`]), which writes it as hOCR ([`hocr`]). What it read is kept
//! next to the output file, in `ocr/<file name>.hocr`, and taken again while the file, the
//! languages and the version of Tesseract stay the same.

pub mod hocr;
pub mod tesseract;

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};

use crate::io::Dpi;
pub use hocr::{OcrLine, OcrPage, OcrWord};
pub use tesseract::Tesseract;

/// The text of a page, and where it comes from.
#[derive(Clone, Debug)]
pub struct Recognized {
    pub page: OcrPage,
    /// Read again from what an earlier recognition of the same file kept.
    pub cached: bool,
}

/// What reads the text of the output files.
pub trait Recognizer: Sync {
    /// The text of the image file `path`, whose resolution is `dpi`.
    fn recognize(&self, path: &Path, dpi: Dpi) -> Result<Recognized>;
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

    /// What tells whether the text kept for `path` is still its text.
    fn cache_key(&self, path: &Path, dpi: Dpi) -> Result<String> {
        let meta = std::fs::metadata(path)?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        Ok(format!(
            "{CACHE_MARK} source={}:{modified} dpi={}x{} languages={} engine={} -->",
            meta.len(),
            dpi.x,
            dpi.y,
            self.languages,
            self.tesseract.version
        ))
    }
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
    fn recognize(&self, path: &Path, dpi: Dpi) -> Result<Recognized> {
        let key = self.cache_key(path, dpi)?;
        let cache = cache_path(path);
        if let Ok(kept) = std::fs::read_to_string(&cache)
            && kept.lines().take(3).any(|l| l == key)
            && let Ok(page) = hocr::parse(&kept)
        {
            return Ok(Recognized { page, cached: true });
        }
        let image =
            std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        let text = self.tesseract.hocr(&image, &self.languages, dpi)?;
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
    let tmp = path.with_extension("hocr.part");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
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

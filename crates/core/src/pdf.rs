//! Export of the written output pages to one PDF file.
//!
//! Each page of the PDF is one output file, embedded as an image the size of the page at the
//! resolution of the file: black-and-white pages as CCITT Group 4 (`CCITTFaxDecode`), color and
//! grayscale pages as JPEG (`DCTDecode`) or lossless Flate. Nothing is painted again: a G4 TIFF
//! goes in as it is, and other files are only decoded and encoded once. The file is written
//! page by page, so a book of any length takes little memory.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use scantailor_imageproc::{BinaryImage, GrayImage};
use serde::{Deserialize, Serialize};

use crate::io::{self, Dpi, G4_MAX_WIDTH};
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

/// Settings of the PDF export. Black-and-white pages are always CCITT G4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PdfOptions {
    /// Color and grayscale pages.
    pub image_compression: PdfImageCompression,
    /// JPEG quality, 1 to 100.
    pub jpeg_quality: u8,
}

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            image_compression: PdfImageCompression::Jpeg,
            jpeg_quality: 85,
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
}

/// A page of a written PDF.
#[derive(Clone, Debug, Serialize)]
pub struct PdfPageRecord {
    pub page: PageId,
    pub file: PathBuf,
    /// `ccitt_g4`, `jpeg` or `flate`.
    pub encoding: &'static str,
    pub width: u32,
    pub height: u32,
    pub dpi: Dpi,
    /// Size of the image in the PDF, bytes.
    pub bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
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
}

/// What [`write_pdf`] was stopped by.
#[derive(Debug, thiserror::Error)]
#[error("the PDF export was cancelled")]
pub struct Cancelled;

/// Writes `sources` to the PDF file `path`, in their order, `jobs` pages encoded at a time.
/// Files that cannot be read are left out (in [`PdfReport::skipped`]); none at all is an
/// error. `progress(done, total)` is called before each group of pages: false stops the export
/// (with [`Cancelled`]). `fallback_dpi` sizes the pages of files without a resolution. The
/// file appears only once complete.
pub fn write_pdf(
    sources: &[PdfSource],
    path: &Path,
    options: &PdfOptions,
    fallback_dpi: Dpi,
    jobs: usize,
    progress: &mut dyn FnMut(usize, usize) -> bool,
) -> Result<PdfReport> {
    if sources.is_empty() {
        bail!("no page to put in the PDF");
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let tmp = path.with_extension("pdf.part");
    let result = (|| {
        let file =
            File::create(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?;
        let mut pdf = PdfWriter::new(BufWriter::new(file))?;
        let mut pages = Vec::new();
        let mut skipped = Vec::new();
        let mut kids = Vec::new();
        let mut done = 0;
        for chunk in sources.chunks(jobs.max(1)) {
            if !progress(done, sources.len()) {
                return Err(Cancelled.into());
            }
            let encoded: Vec<Result<PageImage>> = chunk
                .par_iter()
                .map(|s| {
                    encode_page(&s.file, options, fallback_dpi)
                        .with_context(|| format!("cannot read {}", s.file.display()))
                })
                .collect();
            for (s, image) in chunk.iter().zip(encoded) {
                match image {
                    Ok(image) => {
                        kids.push(pdf.page(&image)?);
                        pages.push(PdfPageRecord {
                            page: s.page,
                            file: s.file.clone(),
                            encoding: image.encoding.name(),
                            width: image.width,
                            height: image.height,
                            dpi: image.dpi,
                            bytes: image.data.len() as u64,
                            warning: s.warning.clone(),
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
        progress(done, sources.len());
        let bytes = pdf.finish(&kids)?;
        Ok(PdfReport {
            path: path.to_path_buf(),
            pages,
            skipped,
            bytes,
        })
    })();
    match result {
        Ok(report) => {
            std::fs::rename(&tmp, path)
                .with_context(|| format!("cannot write {}", path.display()))?;
            Ok(report)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// CCITT Group 4; `black_is_1` when 0 bits are white in the decoded image.
    G4 {
        black_is_1: bool,
    },
    Jpeg,
    /// Zlib with a PNG predictor in front of every row.
    Flate,
}

impl Encoding {
    fn name(self) -> &'static str {
        match self {
            Encoding::G4 { .. } => "ccitt_g4",
            Encoding::Jpeg => "jpeg",
            Encoding::Flate => "flate",
        }
    }
}

/// An output file, encoded for a PDF.
struct PageImage {
    width: u32,
    height: u32,
    dpi: Dpi,
    /// 1 (gray or black and white) or 3 (RGB).
    colors: u8,
    encoding: Encoding,
    data: Vec<u8>,
}

impl PageImage {
    fn xobject_dict(&self) -> String {
        let (w, h) = (self.width, self.height);
        let space = if self.colors == 3 {
            "/DeviceRGB"
        } else {
            "/DeviceGray"
        };
        let head =
            format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace {space}");
        match self.encoding {
            Encoding::G4 { black_is_1 } => format!(
                "{head} /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 \
                 /Columns {w} /Rows {h}{} >>",
                if black_is_1 { " /BlackIs1 true" } else { "" }
            ),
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
    let dpi = io::read_dpi(path)
        .ok()
        .flatten()
        .filter(Dpi::is_plausible)
        .unwrap_or(fallback_dpi);
    if let Some((data, (width, height), black_is_1)) = tiff_g4_strip(path) {
        return Ok(PageImage {
            width,
            height,
            dpi,
            colors: 1,
            encoding: Encoding::G4 { black_is_1 },
            data,
        });
    }
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    reader.no_limits();
    let img = reader.decode()?;
    let (width, height) = (img.width(), img.height());
    if width == 0 || height == 0 {
        bail!("empty image");
    }
    let (samples, colors) = match img {
        image::DynamicImage::ImageLuma8(g) => (g.into_raw(), 1),
        image::DynamicImage::ImageLuma16(_)
        | image::DynamicImage::ImageLumaA8(_)
        | image::DynamicImage::ImageLumaA16(_) => (img.to_luma8().into_raw(), 1),
        other => (other.to_rgb8().into_raw(), 3),
    };
    // Black-and-white files: only black and white in them.
    if colors == 1 && width <= G4_MAX_WIDTH && samples.iter().all(|&v| v == 0 || v == 255) {
        let gray = GrayImage::from_raw(width, height, samples);
        let data = io::encode_g4(&BinaryImage::from_gray(&gray, 128))?;
        return Ok(PageImage {
            width,
            height,
            dpi,
            colors,
            encoding: Encoding::G4 { black_is_1: false },
            data,
        });
    }
    let data = match options.image_compression {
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
                .write_image(&samples, width, height, color)?;
            buf
        }
        PdfImageCompression::Flate => {
            let filtered = paeth_rows(&samples, width as usize * colors as usize, colors as usize);
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(&filtered)?;
            enc.finish()?
        }
    };
    Ok(PageImage {
        width,
        height,
        dpi,
        colors,
        encoding: match options.image_compression {
            PdfImageCompression::Jpeg => Encoding::Jpeg,
            PdfImageCompression::Flate => Encoding::Flate,
        },
        data,
    })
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
    let offsets = dec.get_tag_u64_vec(Tag::StripOffsets).ok()?;
    let counts = dec.get_tag_u64_vec(Tag::StripByteCounts).ok()?;
    let ([offset], [count]) = (offsets.as_slice(), counts.as_slice()) else {
        return None;
    };
    let f = dec.inner();
    f.seek(SeekFrom::Start(*offset)).ok()?;
    let mut data = vec![0u8; usize::try_from(*count).ok()?];
    f.read_exact(&mut data).ok()?;
    Some((data, (width, height), black_is_1))
}

/// A number for a PDF: at most 4 decimals, no trailing zeros.
fn num(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

/// Object 1 is the catalog, 2 the page tree, 3 the document information; the pages follow.
const CATALOG: usize = 1;
const PAGES: usize = 2;
const INFO: usize = 3;

/// Writes the objects of a PDF one after the other, and the cross-reference table at the end.
struct PdfWriter<W: Write> {
    w: W,
    pos: u64,
    /// Offsets of the objects, by number (0 is the head of the free list).
    offsets: Vec<u64>,
}

impl<W: Write> PdfWriter<W> {
    fn new(w: W) -> Result<Self> {
        let mut pdf = Self {
            w,
            pos: 0,
            offsets: vec![0; INFO + 1],
        };
        // A comment with bytes above 127 tells transfer programs the file is binary.
        pdf.raw(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    fn raw(&mut self, bytes: &[u8]) -> Result<()> {
        self.w.write_all(bytes)?;
        self.pos += bytes.len() as u64;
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

    /// A page with `image` filling it; its object number.
    fn page(&mut self, image: &PageImage) -> Result<usize> {
        let (page, contents, xobject) = (self.alloc(), self.alloc(), self.alloc());
        self.stream(xobject, &image.xobject_dict(), &image.data)?;
        let w = num(image.width as f64 * 72.0 / image.dpi.x.max(1) as f64);
        let h = num(image.height as f64 * 72.0 / image.dpi.y.max(1) as f64);
        self.stream(
            contents,
            "",
            format!("q {w} 0 0 {h} 0 0 cm /Im0 Do Q").as_bytes(),
        )?;
        self.object(
            page,
            &format!(
                "/Type /Page /Parent {PAGES} 0 R /MediaBox [0 0 {w} {h}] /Resources << /XObject \
                 << /Im0 {xobject} 0 R >> >> /Contents {contents} 0 R"
            ),
        )?;
        Ok(page)
    }

    /// The page tree with `kids`, the catalog, the information and the cross-reference table;
    /// the size of the file.
    fn finish(mut self, kids: &[usize]) -> Result<u64> {
        let refs: Vec<String> = kids.iter().map(|k| format!("{k} 0 R")).collect();
        self.object(
            PAGES,
            &format!(
                "/Type /Pages /Kids [{}] /Count {}",
                refs.join(" "),
                kids.len()
            ),
        )?;
        self.object(CATALOG, &format!("/Type /Catalog /Pages {PAGES} 0 R"))?;
        self.object(INFO, "/Producer (ScanTailor Universal \\(Rust port\\))")?;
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
    use scantailor_imageproc::RgbImage;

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
            },
        );
        for compression in [PdfImageCompression::Jpeg, PdfImageCompression::Flate] {
            let out = dir.join(format!("book-{compression:?}.pdf"));
            let options = PdfOptions {
                image_compression: compression,
                jpeg_quality: 90,
            };
            let mut calls = Vec::new();
            let report = write_pdf(
                &sources,
                &out,
                &options,
                Dpi::square(600),
                2,
                &mut |done, total| {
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
            assert_eq!(encodings, vec!["ccitt_g4", "ccitt_g4", color, color]);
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
            &mut |d, _| d < 2,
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

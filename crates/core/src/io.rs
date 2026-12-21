//! Image file input/output with resolution metadata (`ImageLoader`, `ImageMetadataLoader`,
//! `TiffWriter` of the original). Every page of a multi-page TIFF, of a PDF or of a comic book
//! archive (cbz, cbr, cb7) is an input image.

use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use scantailor_imageproc::{BinaryImage, GrayImage, Rect, RgbImage};
use serde::{Deserialize, Serialize};

use crate::{archive, finereader};

/// Resolution in dots per inch (horizontal, vertical). Deserializes from `{"x": .., "y": ..}` or
/// from a single number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Dpi {
    pub x: u32,
    pub y: u32,
}

impl<'de> Deserialize<'de> for Dpi {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            untagged,
            expecting = "a resolution: a number of DPI or {\"x\": .., \"y\": ..}"
        )]
        enum Repr {
            Square(u32),
            Xy { x: u32, y: u32 },
        }
        Ok(match Repr::deserialize(d)? {
            Repr::Square(v) => Dpi::square(v),
            Repr::Xy { x, y } => Dpi::new(x, y),
        })
    }
}

impl Dpi {
    pub const fn new(x: u32, y: u32) -> Self {
        Self { x, y }
    }

    pub const fn square(v: u32) -> Self {
        Self { x: v, y: v }
    }

    /// The resolutions this program takes, on each axis. A resolution far below them makes
    /// images of an impossible size (one of 0 divides by zero), as one far above them makes
    /// images of a few pixels; options and project files outside them are refused, a file's
    /// metadata outside them is not used.
    pub const RANGE: std::ops::RangeInclusive<u32> = 20..=10_000;

    /// Whether both axes are within [`Dpi::RANGE`].
    pub fn is_plausible(&self) -> bool {
        Self::RANGE.contains(&self.x) && Self::RANGE.contains(&self.y)
    }

    /// The lowest resolution taken from a file's metadata (`DPI_TOO_SMALL` of the original's
    /// `ImageMetadata::dpiStatus()`). Cameras and screen programs write 72 or 96, and such a
    /// value would make the output many times larger than the scan.
    pub const MIN_FROM_FILE: u32 = 150;

    /// Whether a resolution found in a file's metadata is used: plausible, and at least
    /// [`Dpi::MIN_FROM_FILE`] on both axes.
    pub fn is_usable_from_file(&self) -> bool {
        self.is_plausible() && self.min() >= Self::MIN_FROM_FILE
    }

    /// Physical size of `width x height` pixels at this resolution, millimeters.
    pub fn size_mm(&self, width: u32, height: u32) -> (f64, f64) {
        (
            width as f64 * 25.4 / self.x.max(1) as f64,
            height as f64 * 25.4 / self.y.max(1) as f64,
        )
    }

    pub fn max(&self) -> u32 {
        self.x.max(self.y)
    }

    pub fn min(&self) -> u32 {
        self.x.min(self.y)
    }
}

/// `600`, or `600x300` when the axes differ.
impl fmt::Display for Dpi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.x == self.y {
            write!(f, "{}", self.x)
        } else {
            write!(f, "{}x{}", self.x, self.y)
        }
    }
}

/// An input image: an image file, or a page of a multi-page TIFF, of a PDF or of a comic book
/// archive.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InputImage {
    pub path: PathBuf,
    /// The page of a file of several, counted from 1; `None` for a file of one image.
    pub page: Option<u32>,
}

impl InputImage {
    pub fn new(path: impl Into<PathBuf>, page: Option<u32>) -> Self {
        Self {
            path: path.into(),
            page,
        }
    }

    pub fn load(&self) -> Result<SourceImage> {
        load_page(&self.path, self.page)
    }

    /// The file name, with the page in a file of several: `book.pdf #3`.
    pub fn file_name(&self) -> String {
        input_file_name(&self.path, self.page)
    }
}

impl From<PathBuf> for InputImage {
    fn from(path: PathBuf) -> Self {
        Self::new(path, None)
    }
}

impl From<&Path> for InputImage {
    fn from(path: &Path) -> Self {
        Self::new(path, None)
    }
}

/// The path, with the page in a file of several: `/scans/book.pdf #3`.
impl fmt::Display for InputImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", input_name(&self.path, self.page))
    }
}

/// How an input image is named in messages: its path, and its page in a file of several
/// (`/scans/book.pdf #3`).
pub fn input_name(path: &Path, page: Option<u32>) -> String {
    match page {
        Some(n) => format!("{} #{n}", path.display()),
        None => path.display().to_string(),
    }
}

/// The file name of an input image, and its page in a file of several (`book.pdf #3`).
pub fn input_file_name(path: &Path, page: Option<u32>) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    match page {
        Some(n) => format!("{name} #{n}"),
        None => name,
    }
}

/// A loaded source image: always a grayscale version, plus the color data if it has any.
#[derive(Clone, Debug)]
pub struct SourceImage {
    pub path: PathBuf,
    /// The page of a file of several ([`InputImage::page`]).
    pub page: Option<u32>,
    pub gray: GrayImage,
    pub color: Option<RgbImage>,
    /// Resolution from the file metadata, if present and usable ([`Dpi::is_usable_from_file`]).
    pub dpi_from_file: Option<Dpi>,
    /// Resolution in the file metadata that is not used because it is too low (or out of
    /// range) to be the resolution of a scan.
    pub ignored_file_dpi: Option<Dpi>,
}

impl SourceImage {
    pub fn width(&self) -> u32 {
        self.gray.width()
    }

    pub fn height(&self) -> u32 {
        self.gray.height()
    }
}

/// Extensions of the input files collected from a directory: images, PDF files and comic book
/// archives ([`crate::archive`]).
pub const INPUT_EXTENSIONS: &[&str] = &[
    "tif", "tiff", "png", "jpg", "jpeg", "bmp", "gif", "webp", "pnm", "pbm", "pgm", "ppm", "tga",
    "pdf", "cbz", "cbr", "cb7",
];

pub fn is_supported_input(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| INPUT_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
        .unwrap_or(false)
}

/// Loads an image file: the first page of a multi-page TIFF, of a PDF or of a comic book archive;
/// or the folder of a page of a FineReader project ([`crate::finereader`]).
pub fn load_image(path: &Path) -> Result<SourceImage> {
    load_page(path, None)
}

/// Loads page `page` (counted from 1) of a multi-page TIFF, of a PDF or of a comic book archive,
/// or an image file or the folder of a page of a FineReader project (`None`).
pub fn load_page(path: &Path, page: Option<u32>) -> Result<SourceImage> {
    let (gray, color, file_dpi) = match (input_kind(path)?, page) {
        (FileKind::Pdf, _) => {
            let p = crate::pdf::read::load_page(path, page.unwrap_or(1))?;
            let (gray, color) = match p.pixels {
                crate::pdf::read::Pixels::Gray(g) => (g, None),
                crate::pdf::read::Pixels::Rgb(c) => split_color(c),
            };
            (gray, color, Some(p.dpi))
        }
        (FileKind::Tiff, Some(n)) => {
            let pages = tiff_pages(path)?;
            let ifd = n
                .checked_sub(1)
                .and_then(|i| pages.ifds.get(i as usize))
                .copied()
                .ok_or_else(|| anyhow::anyhow!("{} has no page {n}", path.display()))?;
            let open = || first_ifd_at(path, &pages, ifd);
            let reader = image::ImageReader::with_format(open()?, image::ImageFormat::Tiff);
            let (gray, color) =
                decode(reader).with_context(|| format!("page {n} of {}", path.display()))?;
            (gray, color, tiff_dpi(open()?).ok().flatten())
        }
        (FileKind::Archive, _) => {
            let p = archive::read_page(path, page.unwrap_or(1))?;
            let context = || format!("{} in {}", p.name, path.display());
            let reader = image::ImageReader::new(std::io::Cursor::new(&p.data))
                .with_guessed_format()
                .with_context(context)?;
            let (gray, color) = decode(reader).with_context(context)?;
            let dpi = read_dpi_from(std::io::Cursor::new(&p.data)).ok().flatten();
            (gray, color, dpi)
        }
        (_, Some(n)) if n != 1 => bail!("{} has no page {n}", path.display()),
        (FileKind::FineReader, _) => {
            let p = finereader::load_page(path)?;
            (p.gray, p.color, p.dpi)
        }
        _ => {
            let reader = image::ImageReader::open(path)
                .with_context(|| format!("cannot open {}", path.display()))?
                .with_guessed_format()?;
            let (gray, color) = decode(reader)?;
            (gray, color, read_dpi(path).ok().flatten())
        }
    };
    let dpi_from_file = file_dpi.filter(Dpi::is_usable_from_file);
    // 0 and 1 mean "unknown" (`DPI_UNDEFINED`): nothing to report.
    let ignored_file_dpi = file_dpi.filter(|d| dpi_from_file.is_none() && d.min() > 1);
    Ok(SourceImage {
        path: path.to_path_buf(),
        page,
        gray,
        color,
        dpi_from_file,
        ignored_file_dpi,
    })
}

fn decode<R: BufRead + Seek>(
    mut reader: image::ImageReader<R>,
) -> Result<(GrayImage, Option<RgbImage>)> {
    // The decoders refuse images above 512 MiB by default, and scans can be larger: an A3 page
    // in color at 1200 DPI takes 835 MB. Universal lifts Qt 6's allocation limit the same way.
    reader.no_limits();
    let img = reader.decode().context("cannot decode the image")?;
    Ok(match img {
        image::DynamicImage::ImageLuma8(g) => {
            let (w, h) = g.dimensions();
            (GrayImage::from_raw(w, h, g.into_raw()), None)
        }
        image::DynamicImage::ImageLuma16(_)
        | image::DynamicImage::ImageLumaA8(_)
        | image::DynamicImage::ImageLumaA16(_) => {
            let g = img.to_luma8();
            let (w, h) = g.dimensions();
            (GrayImage::from_raw(w, h, g.into_raw()), None)
        }
        other => {
            let rgb = other.to_rgb8();
            let (w, h) = rgb.dimensions();
            split_color(RgbImage::from_raw(w, h, rgb.into_raw()))
        }
    })
}

/// The gray version of an image, and its colors if it has any.
fn split_color(rgb: RgbImage) -> (GrayImage, Option<RgbImage>) {
    let gray = rgb.to_gray();
    if rgb.is_grayscale() {
        (gray, None)
    } else {
        (gray, Some(rgb))
    }
}

/// The kind of an input file, from its first bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileKind {
    Tiff,
    Pdf,
    /// A ZIP, RAR or 7z archive ([`crate::archive`]).
    Archive,
    Other,
    /// The folder of a page of a FineReader project ([`input_kind`]).
    FineReader,
}

/// The kind of an input: the folder of a page of a FineReader project, or a file
/// ([`file_kind`]).
fn input_kind(path: &Path) -> Result<FileKind> {
    match path.is_dir() && finereader::is_page(path) {
        true => Ok(FileKind::FineReader),
        false => file_kind(path),
    }
}

fn file_kind(path: &Path) -> Result<FileKind> {
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut head = Vec::with_capacity(1024);
    f.take(1024).read_to_end(&mut head)?;
    Ok(
        if head.len() >= 4 && matches!(&head[..4], b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+") {
            FileKind::Tiff
        } else if archive::Format::detect(&head).is_some() {
            // Before PDF: an archive may hold a PDF stored near its start.
            FileKind::Archive
        } else if head.windows(5).any(|w| w == b"%PDF-") {
            // A PDF may start with other bytes, up to 1024 of them.
            FileKind::Pdf
        } else {
            FileKind::Other
        },
    )
}

/// The number of pages of a file: of a multi-page TIFF, of a PDF or of a comic book archive, else
/// 1.
pub fn page_count(path: &Path) -> Result<u32> {
    Ok(match input_kind(path)? {
        FileKind::Pdf => crate::pdf::read::page_count(path)?,
        FileKind::Archive => archive::page_count(path)?,
        FileKind::Tiff => tiff_pages(path)?.ifds.len() as u32,
        FileKind::Other | FileKind::FineReader => 1,
    })
}

/// The input images of a file: one per page of a multi-page TIFF, of a PDF or of a comic book
/// archive. A file whose pages cannot be counted, or that has none, is one image, which will not
/// load.
pub fn input_images(path: &Path) -> Vec<InputImage> {
    match page_count(path) {
        Ok(n) if n > 1 => (1..=n).map(|i| InputImage::new(path, Some(i))).collect(),
        Ok(_) => vec![InputImage::new(path, None)],
        Err(e) => {
            log::debug!("{}: {e:#}", path.display());
            vec![InputImage::new(path, None)]
        }
    }
}

/// The pages of a TIFF file.
#[derive(Debug)]
struct TiffPages {
    big_endian: bool,
    /// BigTIFF: 64-bit offsets.
    big: bool,
    /// The offsets of the image directories of the pages, leaving out the reduced-resolution
    /// copies (thumbnails, `NewSubfileType` 1).
    ifds: Vec<u64>,
}

/// More image directories than this are taken for a damaged file.
const MAX_TIFF_PAGES: usize = 100_000;

/// The size and time of a file when it was read.
type Stamp = (u64, Option<SystemTime>);

/// The pages of the TIFF files read last: the pages of a file are loaded one at a time, and
/// finding the last ones means reading all the directories before.
static TIFF_PAGES: Mutex<Vec<(PathBuf, Stamp, Arc<TiffPages>)>> = Mutex::new(Vec::new());

fn tiff_pages(path: &Path) -> Result<Arc<TiffPages>> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("cannot open {}", path.display()))?;
    let stamp = (meta.len(), meta.modified().ok());
    let mut cache = TIFF_PAGES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(i) = cache.iter().position(|c| c.0 == path && c.1 == stamp) {
        let c = cache.remove(i);
        let pages = c.2.clone();
        cache.insert(0, c);
        return Ok(pages);
    }
    let pages = Arc::new(read_tiff_pages(path)?);
    cache.insert(0, (path.to_path_buf(), stamp, pages.clone()));
    cache.truncate(4);
    Ok(pages)
}

fn read_tiff_pages(path: &Path) -> Result<TiffPages> {
    // Small reads at scattered places: a small buffer.
    let mut f = BufReader::with_capacity(
        512,
        File::open(path).with_context(|| format!("cannot open {}", path.display()))?,
    );
    let mut head = [0u8; 16];
    f.read_exact(&mut head[..8])
        .with_context(|| format!("{} is not a TIFF file", path.display()))?;
    let big_endian = match &head[..2] {
        b"II" => false,
        b"MM" => true,
        _ => bail!("{} is not a TIFF file", path.display()),
    };
    let u16_at = |b: &[u8]| {
        let a = [b[0], b[1]];
        if big_endian {
            u16::from_be_bytes(a)
        } else {
            u16::from_le_bytes(a)
        }
    };
    let u32_at = |b: &[u8]| {
        let a = [b[0], b[1], b[2], b[3]];
        if big_endian {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }
    };
    let u64_at = |b: &[u8]| {
        let a: [u8; 8] = b[..8].try_into().unwrap();
        if big_endian {
            u64::from_be_bytes(a)
        } else {
            u64::from_le_bytes(a)
        }
    };
    let big = match u16_at(&head[2..4]) {
        42 => false,
        43 => true,
        _ => bail!("{} is not a TIFF file", path.display()),
    };
    let mut next = if big {
        f.read_exact(&mut head[8..16])?;
        u64_at(&head[8..16])
    } else {
        u32_at(&head[4..8]) as u64
    };
    let (count_len, entry_len, offset_len) = if big { (8, 20, 8) } else { (2, 12, 4) };
    let mut ifds = Vec::new();
    let mut seen = HashSet::new();
    while next != 0 && seen.insert(next) && seen.len() <= MAX_TIFF_PAGES {
        let ifd = next;
        // A damaged chain ends the pages found so far.
        let entries = (|| -> std::io::Result<(Vec<u8>, u64)> {
            f.seek(SeekFrom::Start(ifd))?;
            let mut n = [0u8; 8];
            f.read_exact(&mut n[..count_len])?;
            let n = if big { u64_at(&n) } else { u16_at(&n) as u64 };
            let mut entries = vec![0u8; (n.min(4096) as usize) * entry_len];
            f.read_exact(&mut entries)?;
            if n > 4096 {
                // A damaged count may be any number: past the end of the file, it ends the chain.
                let skip = (n - 4096)
                    .checked_mul(entry_len as u64)
                    .and_then(|s| i64::try_from(s).ok())
                    .ok_or_else(|| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, "too many entries")
                    })?;
                f.seek(SeekFrom::Current(skip))?;
            }
            let mut off = [0u8; 8];
            f.read_exact(&mut off[..offset_len])?;
            let next = if big {
                u64_at(&off)
            } else {
                u32_at(&off) as u64
            };
            Ok((entries, next))
        })();
        let Ok((entries, after)) = entries else {
            if ifds.is_empty() {
                bail!("{} is not a TIFF file, or is damaged", path.display());
            }
            break;
        };
        // NewSubfileType (254), a LONG: bit 0 marks a reduced-resolution copy.
        let reduced = entries.chunks_exact(entry_len).any(|e| {
            let value = &e[if big { 12 } else { 8 }..];
            u16_at(e) == 254
                && match u16_at(&e[2..4]) {
                    3 => u16_at(value) & 1 != 0,
                    4 => u32_at(value) & 1 != 0,
                    // A LONG8, of BigTIFF only: its low bytes come last in a big-endian file.
                    16 if big => u64_at(value) & 1 != 0,
                    _ => false,
                }
        });
        if !reduced {
            ifds.push(ifd);
        }
        next = after;
    }
    Ok(TiffPages {
        big_endian,
        big,
        ifds,
    })
}

/// A TIFF file read as if the image directory at `ifd` were its first: the decoders read the
/// first page of a file, and this way the page they read is the one at `ifd`.
fn first_ifd_at(path: &Path, pages: &TiffPages, ifd: u64) -> Result<BufReader<FirstIfdAt<File>>> {
    let (at, patch) = match (pages.big, pages.big_endian) {
        (false, false) => (4, (ifd as u32).to_le_bytes().to_vec()),
        (false, true) => (4, (ifd as u32).to_be_bytes().to_vec()),
        (true, false) => (8, ifd.to_le_bytes().to_vec()),
        (true, true) => (8, ifd.to_be_bytes().to_vec()),
    };
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    Ok(BufReader::new(FirstIfdAt {
        inner: file,
        pos: 0,
        at,
        patch,
    }))
}

/// A reader that shows `patch` in place of the bytes at `at` (see [`first_ifd_at`]).
struct FirstIfdAt<R> {
    inner: R,
    pos: u64,
    at: u64,
    patch: Vec<u8>,
}

impl<R: Read> Read for FirstIfdAt<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        let (start, end) = (self.pos, self.pos + n as u64);
        let (lo, hi) = (
            start.max(self.at),
            end.min(self.at + self.patch.len() as u64),
        );
        if lo < hi {
            buf[(lo - start) as usize..(hi - start) as usize]
                .copy_from_slice(&self.patch[(lo - self.at) as usize..(hi - self.at) as usize]);
        }
        self.pos = end;
        Ok(n)
    }
}

impl<R: Seek> Seek for FirstIfdAt<R> {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.pos = self.inner.seek(to)?;
        Ok(self.pos)
    }
}

/// The size and the modification time of an input, which change when it is written again: those
/// of the file, or of the image files of a FineReader page.
pub fn input_signature(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    if path.is_dir() && finereader::is_page(path) {
        return finereader::signature(path);
    }
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()))
}

/// Reads the resolution stored in PNG (pHYs), TIFF (X/YResolution) or JPEG (JFIF) files.
pub fn read_dpi(path: &Path) -> Result<Option<Dpi>> {
    read_dpi_from(BufReader::new(File::open(path)?))
}

/// Reads the resolution stored in a PNG, TIFF or JPEG file ([`read_dpi`]).
pub fn read_dpi_from<R: BufRead + Seek>(mut f: R) -> Result<Option<Dpi>> {
    let mut magic = [0u8; 8];
    let n = f.read(&mut magic)?;
    f.rewind()?;
    if n >= 8 && magic == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        let decoder = png::Decoder::new(f);
        let reader = decoder.read_info()?;
        return Ok(reader.info().pixel_dims.and_then(|d| match d.unit {
            png::Unit::Meter => Some(Dpi::new(
                (d.xppu as f64 * 0.0254).round() as u32,
                (d.yppu as f64 * 0.0254).round() as u32,
            )),
            png::Unit::Unspecified => None,
        }));
    }
    if n >= 4 && matches!(&magic[..4], b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+") {
        // Classic TIFF and BigTIFF.
        return tiff_dpi(f);
    }
    if n >= 2 && magic[0] == 0xFF && magic[1] == 0xD8 {
        return read_jfif_dpi(&mut f);
    }
    Ok(None)
}

/// The resolution in the first image directory of a TIFF file.
fn tiff_dpi<R: Read + Seek>(f: R) -> Result<Option<Dpi>> {
    let mut dec = tiff::decoder::Decoder::new(f)?;
    let x = dec
        .get_tag(tiff::tags::Tag::XResolution)
        .ok()
        .and_then(tag_as_f64);
    let y = dec
        .get_tag(tiff::tags::Tag::YResolution)
        .ok()
        .and_then(tag_as_f64);
    let unit: u16 = dec
        .find_tag_unsigned(tiff::tags::Tag::ResolutionUnit)
        .ok()
        .flatten()
        .unwrap_or(2);
    let factor = match unit {
        2 => 1.0,  // inch
        3 => 2.54, // centimeter
        _ => return Ok(None),
    };
    Ok(match (x, y) {
        (Some(x), Some(y)) => Some(Dpi::new(
            (x * factor).round() as u32,
            (y * factor).round() as u32,
        )),
        (Some(x), None) => Some(Dpi::square((x * factor).round() as u32)),
        _ => None,
    })
}

/// A numeric TIFF tag value (resolutions are usually rationals).
fn tag_as_f64(v: tiff::decoder::ifd::Value) -> Option<f64> {
    use tiff::decoder::ifd::Value;
    match v {
        Value::Rational(n, d) => (d != 0).then(|| n as f64 / d as f64),
        Value::SRational(n, d) => (d != 0).then(|| n as f64 / d as f64),
        Value::Double(v) => Some(v),
        Value::Float(v) => Some(v as f64),
        Value::Short(v) => Some(v as f64),
        Value::Unsigned(v) => Some(v as f64),
        Value::List(l) => l.into_iter().next().and_then(tag_as_f64),
        _ => None,
    }
}

fn read_jfif_dpi<R: Read>(r: &mut R) -> Result<Option<Dpi>> {
    let mut head = vec![0u8; 64 * 1024];
    let n = r.read(&mut head)?;
    let head = &head[..n];
    let mut i = 2;
    while i + 4 <= head.len() {
        if head[i] != 0xFF {
            break;
        }
        let marker = head[i + 1];
        let len = u16::from_be_bytes([head[i + 2], head[i + 3]]) as usize;
        if marker == 0xE0 && i + 4 + 12 <= head.len() && &head[i + 4..i + 9] == b"JFIF\0" {
            let units = head[i + 11];
            let xd = u16::from_be_bytes([head[i + 12], head[i + 13]]) as f64;
            let yd = u16::from_be_bytes([head[i + 14], head[i + 15]]) as f64;
            return Ok(match units {
                1 => Some(Dpi::new(xd as u32, yd as u32)),
                2 => Some(Dpi::new(
                    (xd * 2.54).round() as u32,
                    (yd * 2.54).round() as u32,
                )),
                _ => None,
            });
        }
        if marker == 0xDA {
            break;
        }
        i += 2 + len;
    }
    Ok(None)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    #[default]
    Tiff,
    Png,
}

impl OutputFormat {
    pub fn extension(self) -> &'static str {
        match self {
            OutputFormat::Tiff => "tif",
            OutputFormat::Png => "png",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TiffCompression {
    #[default]
    Lzw,
    Deflate,
    Packbits,
    None,
    /// CCITT Group 4 (T.6) for black-and-white pages, the smallest lossless encoding of them;
    /// color and grayscale pages, which it cannot hold, are written with LZW.
    G4,
}

impl TiffCompression {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "lzw" => Some(Self::Lzw),
            "deflate" => Some(Self::Deflate),
            "packbits" => Some(Self::Packbits),
            "none" => Some(Self::None),
            "g4" | "ccitt" | "ccittg4" | "ccitt_g4" | "group4" | "fax4" | "t6" => Some(Self::G4),
            _ => None,
        }
    }

    /// The compression `img` is written with: G4 only holds black-and-white images up to
    /// 65535 pixels wide, the others get LZW.
    pub fn for_image(self, img: &OutputImage) -> TiffCompression {
        match (self, img) {
            (Self::G4, OutputImage::Bilevel(b)) if b.width() <= G4_MAX_WIDTH => Self::G4,
            (Self::G4, _) => Self::Lzw,
            (c, _) => c,
        }
    }
}

/// The widest image the CCITT encoder takes, pixels.
pub const G4_MAX_WIDTH: u32 = u16::MAX as u32;

/// Encodes a black-and-white image with CCITT Group 4 (ITU-T T.6, `K < 0` in PDF): the data of
/// a TIFF strip with `Compression` 4 and `FillOrder` 1, or of a PDF `CCITTFaxDecode` stream. The
/// first run of each line is white (TIFF `WhiteIsZero`, PDF `BlackIs1 false`), and the data ends
/// with an EOFB.
pub fn encode_g4(img: &BinaryImage) -> Result<Vec<u8>> {
    use fax::{Color, VecWriter, encoder::Encoder};
    let width = img.width();
    if width > G4_MAX_WIDTH {
        bail!("CCITT G4 cannot encode an image {width} pixels wide (65535 at most)");
    }
    let mut enc = Encoder::new(VecWriter::new());
    for y in 0..img.height() {
        let line = img.line(y);
        let pels = (0..width).map(|x| {
            if line[(x / 32) as usize] & (1u32 << (31 - x % 32)) != 0 {
                Color::Black
            } else {
                Color::White
            }
        });
        // VecWriter cannot fail.
        let Ok(()) = enc.encode_line(pels, width as u16);
    }
    let Ok(writer) = enc.finish();
    Ok(writer.finish())
}

/// A rendered output page.
#[derive(Clone, Debug)]
pub enum OutputImage {
    Bilevel(BinaryImage),
    Gray(GrayImage),
    Rgb(RgbImage),
}

impl OutputImage {
    pub fn size(&self) -> (u32, u32) {
        match self {
            OutputImage::Bilevel(b) => b.size(),
            OutputImage::Gray(g) => g.size(),
            OutputImage::Rgb(c) => c.size(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            OutputImage::Bilevel(_) => "bilevel",
            OutputImage::Gray(_) => "grayscale",
            OutputImage::Rgb(_) => "color",
        }
    }

    /// 8-bit gray view (for previews).
    pub fn to_gray(&self) -> GrayImage {
        match self {
            OutputImage::Bilevel(b) => b.to_gray(),
            OutputImage::Gray(g) => g.clone(),
            OutputImage::Rgb(c) => c.to_gray(),
        }
    }

    /// Copy of the part of the image inside `rect` (clipped to the image).
    pub fn crop(&self, rect: Rect) -> OutputImage {
        let (w, h) = self.size();
        let r = rect.intersect(&Rect::of_size(w, h));
        match self {
            OutputImage::Bilevel(b) => OutputImage::Bilevel(b.crop(r)),
            OutputImage::Gray(g) => OutputImage::Gray(g.crop(r, 255)),
            OutputImage::Rgb(c) => {
                let (x0, x1) = (r.x.max(0) as usize * 3, (r.x + r.w).max(0) as usize * 3);
                let row = w as usize * 3;
                let data = (r.y.max(0)..(r.y + r.h).max(0))
                    .flat_map(|y| &c.data()[y as usize * row + x0..y as usize * row + x1])
                    .copied()
                    .collect();
                OutputImage::Rgb(RgbImage::from_raw(
                    r.w.max(0) as u32,
                    r.h.max(0) as u32,
                    data,
                ))
            }
        }
    }
}

/// Packed big-endian rows of a binary image, 1 = black (TIFF `WhiteIsZero`).
fn bilevel_rows(img: &BinaryImage) -> Vec<u8> {
    let row_bytes = (img.width() as usize).div_ceil(8);
    let mut out = Vec::with_capacity(row_bytes * img.height() as usize);
    for y in 0..img.height() {
        let bytes: Vec<u8> = img.line(y).iter().flat_map(|w| w.to_be_bytes()).collect();
        out.extend_from_slice(&bytes[..row_bytes]);
    }
    out
}

fn packbits(data: &[u8], row_bytes: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for row in data.chunks(row_bytes.max(1)) {
        let mut i = 0;
        while i < row.len() {
            let mut run = 1;
            while i + run < row.len() && run < 128 && row[i + run] == row[i] {
                run += 1;
            }
            if run >= 2 {
                out.push((1i32 - run as i32) as i8 as u8);
                out.push(row[i]);
                i += run;
            } else {
                let start = i;
                let mut len = 0;
                while i < row.len() && len < 128 && !(i + 1 < row.len() && row[i + 1] == row[i]) {
                    i += 1;
                    len += 1;
                }
                if len == 0 {
                    i += 1;
                    len = 1;
                }
                out.push((len - 1) as u8);
                out.extend_from_slice(&row[start..start + len]);
            }
        }
    }
    out
}

/// Writes an image with resolution metadata. B&W images become 1-bit files.
pub fn save_image(
    img: &OutputImage,
    path: &Path,
    format: OutputFormat,
    dpi: Dpi,
    compression: TiffCompression,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Write to a temporary file first, then rename (like AtomicFileOverwriter).
    let tmp = path.with_extension(format!("{}.part", format.extension()));
    {
        let mut w = BufWriter::new(
            File::create(&tmp).with_context(|| format!("cannot create {}", tmp.display()))?,
        );
        match format {
            OutputFormat::Png => write_png(img, &mut w, dpi)?,
            OutputFormat::Tiff => write_tiff(img, &mut w, dpi, compression)?,
        }
        w.flush()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// Encodes an image as JPEG in memory (previews of color and grayscale pages).
pub fn encode_jpeg(img: &OutputImage, quality: u8) -> Result<Vec<u8>> {
    use image::ImageEncoder;
    let (w, h) = img.size();
    let mut buf = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality.clamp(1, 100));
    match img {
        OutputImage::Rgb(c) => enc.write_image(c.data(), w, h, image::ExtendedColorType::Rgb8)?,
        other => enc.write_image(other.to_gray().data(), w, h, image::ExtendedColorType::L8)?,
    }
    Ok(buf)
}

/// Encodes an image as PNG in memory (previews).
pub fn encode_png(img: &OutputImage, dpi: Dpi) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    write_png(img, &mut buf, dpi)?;
    Ok(buf)
}

fn write_png<W: Write>(img: &OutputImage, w: W, dpi: Dpi) -> Result<()> {
    let (width, height) = img.size();
    let mut enc = png::Encoder::new(w, width, height);
    enc.set_pixel_dims(Some(png::PixelDimensions {
        xppu: (dpi.x as f64 / 0.0254).round() as u32,
        yppu: (dpi.y as f64 / 0.0254).round() as u32,
        unit: png::Unit::Meter,
    }));
    let data: Vec<u8> = match img {
        OutputImage::Bilevel(b) => {
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::One);
            // PNG: 0 = black.
            bilevel_rows(b).into_iter().map(|v| !v).collect()
        }
        OutputImage::Gray(g) => {
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            g.data().to_vec()
        }
        OutputImage::Rgb(c) => {
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            c.data().to_vec()
        }
    };
    let mut writer = enc.write_header()?;
    writer.write_image_data(&data)?;
    writer.finish()?;
    Ok(())
}

fn write_tiff<W: Write + Seek>(
    img: &OutputImage,
    w: W,
    dpi: Dpi,
    compression: TiffCompression,
) -> Result<()> {
    use tiff::encoder::{Rational, TiffEncoder};
    use tiff::tags::Tag;
    let (width, height) = img.size();
    if width == 0 || height == 0 {
        bail!("cannot write an empty image");
    }
    let (raw, samples, bits, photometric): (Vec<u8>, u16, u16, u16) = match img {
        OutputImage::Bilevel(b) => (bilevel_rows(b), 1, 1, 0), // WhiteIsZero
        OutputImage::Gray(g) => (g.data().to_vec(), 1, 8, 1),  // BlackIsZero
        OutputImage::Rgb(c) => (c.data().to_vec(), 3, 8, 2),   // RGB
    };
    let row_bytes = (width as usize * samples as usize * bits as usize).div_ceil(8);
    let compression = compression.for_image(img);
    let (data, comp_tag) = match compression {
        TiffCompression::G4 => match img {
            OutputImage::Bilevel(b) => (encode_g4(b)?, 4u16),
            _ => unreachable!("G4 is only used for black-and-white images"),
        },
        TiffCompression::None => (raw, 1u16),
        TiffCompression::Packbits => (packbits(&raw, row_bytes), 32773),
        TiffCompression::Lzw => (
            weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                .encode(&raw)
                .map_err(|e| anyhow::anyhow!("LZW: {e:?}"))?,
            5,
        ),
        TiffCompression::Deflate => {
            let mut enc =
                flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            enc.write_all(&raw)?;
            (enc.finish()?, 8)
        }
    };
    let mut enc = TiffEncoder::new(w)?;
    let mut dir = enc.image_directory()?;
    let offset = dir.write_data(data.as_slice())?;
    dir.write_tag(Tag::ImageWidth, width)?;
    dir.write_tag(Tag::ImageLength, height)?;
    if samples == 3 {
        dir.write_tag(Tag::BitsPerSample, &[8u16, 8, 8][..])?;
    } else {
        dir.write_tag(Tag::BitsPerSample, bits)?;
    }
    dir.write_tag(Tag::Compression, comp_tag)?;
    dir.write_tag(Tag::PhotometricInterpretation, photometric)?;
    if compression == TiffCompression::G4 {
        // The most significant bit first, and no uncompressed mode (T6Options).
        dir.write_tag(Tag::FillOrder, 1u16)?;
        dir.write_tag(Tag::Unknown(293), 0u32)?;
    }
    dir.write_tag(Tag::StripOffsets, offset as u32)?;
    dir.write_tag(Tag::SamplesPerPixel, samples)?;
    dir.write_tag(Tag::RowsPerStrip, height)?;
    dir.write_tag(Tag::StripByteCounts, data.len() as u32)?;
    dir.write_tag(Tag::XResolution, Rational { n: dpi.x, d: 1 })?;
    dir.write_tag(Tag::YResolution, Rational { n: dpi.y, d: 1 })?;
    dir.write_tag(Tag::ResolutionUnit, 2u16)?;
    dir.write_tag(Tag::PlanarConfiguration, 1u16)?;
    dir.write_tag(Tag::Software, "ScanTailor Universal (Rust port)")?;
    dir.finish()?;
    Ok(())
}

/// Lists input images: files are taken as-is, directories are scanned (non-recursively) for
/// supported extensions, in natural (`SmartFilenameOrdering`) order; every page of a
/// multi-page TIFF, of a PDF or of a comic book archive is an image. A FineReader project (its
/// folder or its `_FRBatch.pac`) gives the folders of its pages, in the order of the document,
/// and the folder of one of its pages, that page.
pub fn collect_inputs(paths: &[PathBuf]) -> Result<Vec<InputImage>> {
    Ok(collect_files(paths)?
        .iter()
        .flat_map(|f| input_images(f))
        .collect())
}

/// The files of [`collect_inputs`], and the folders of the pages of FineReader projects.
fn collect_files(paths: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for p in paths {
        if let Some(dir) = finereader::project_dir(p) {
            out.extend(finereader::pages(&dir)?);
        } else if p.is_dir() && finereader::is_page(p) {
            out.push(p.clone());
        } else if p.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(p)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && is_supported_input(p))
                .collect();
            files.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
            out.extend(files);
        } else if p.is_file() {
            out.push(p.clone());
        } else {
            bail!("input not found: {}", p.display());
        }
    }
    Ok(out)
}

/// Natural ordering: digit runs compare numerically ("page2" < "page10").
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut na = String::new();
                while let Some(c) = ai.peek().copied().filter(char::is_ascii_digit) {
                    na.push(c);
                    ai.next();
                }
                let mut nb = String::new();
                while let Some(c) = bi.peek().copied().filter(char::is_ascii_digit) {
                    nb.push(c);
                    bi.next();
                }
                let (ta, tb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec!["p10.tif", "p2.tif", "P1.tif"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, vec!["P1.tif", "p2.tif", "p10.tif"]);
    }

    #[test]
    fn roundtrip_with_dpi() {
        let dir = std::env::temp_dir().join(format!("st-io-test-{}", std::process::id()));
        let mut b = BinaryImage::new(37, 20);
        b.set(3, 4, true);
        b.set(36, 19, true);
        for (fmt, comp) in [
            (OutputFormat::Png, TiffCompression::Lzw),
            (OutputFormat::Tiff, TiffCompression::Lzw),
            (OutputFormat::Tiff, TiffCompression::Packbits),
            (OutputFormat::Tiff, TiffCompression::Deflate),
            (OutputFormat::Tiff, TiffCompression::None),
            (OutputFormat::Tiff, TiffCompression::G4),
        ] {
            let p = dir.join(format!("b-{comp:?}.{}", fmt.extension()));
            save_image(
                &OutputImage::Bilevel(b.clone()),
                &p,
                fmt,
                Dpi::new(300, 600),
                comp,
            )
            .unwrap();
            let back = load_image(&p).unwrap();
            assert_eq!(back.dpi_from_file, Some(Dpi::new(300, 600)), "{p:?}");
            assert_eq!(BinaryImage::from_gray(&back.gray, 128), b, "{p:?}");
        }
        let mut g = GrayImage::new(5, 3);
        g.data_mut().copy_from_slice(&[
            0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 130, 140,
        ]);
        let p = dir.join("g.tif");
        save_image(
            &OutputImage::Gray(g.clone()),
            &p,
            OutputFormat::Tiff,
            Dpi::square(200),
            TiffCompression::Lzw,
        )
        .unwrap();
        assert_eq!(load_image(&p).unwrap().gray, g);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A black-and-white test image: text-like blocks, lines, noise, runs across word
    /// boundaries and black at both edges.
    pub(crate) fn busy_bilevel(width: u32, height: u32, seed: u64) -> BinaryImage {
        let mut b = BinaryImage::new(width, height);
        let mut state = seed | 1;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for y in 0..height {
            for x in 0..width {
                let glyph = (y % 23) < 11 && (x % 17) < 9 && (x / 17 + y / 23) % 5 != 0;
                let rule = y == height / 2 || x == width / 3;
                let edge = x == 0 || x + 1 == width;
                let noise = rand() % 97 == 0;
                b.set(x, y, glyph ^ rule ^ edge ^ noise);
            }
        }
        b
    }

    fn tiff_tag(path: &Path, tag: tiff::tags::Tag) -> Option<u32> {
        let mut dec = tiff::decoder::Decoder::new(BufReader::new(File::open(path).ok()?)).ok()?;
        dec.find_tag_unsigned(tag).ok().flatten()
    }

    /// G4 files decode back to the same pixels and carry the tags readers expect; images of any
    /// width, all white or all black, survive it.
    #[test]
    fn g4_roundtrip() {
        use tiff::tags::Tag;
        let dir = std::env::temp_dir().join(format!("st-io-g4-{}", std::process::id()));
        let mut images = vec![
            BinaryImage::new(1, 1),
            BinaryImage::filled(33, 5, scantailor_imageproc::BWColor::Black),
            BinaryImage::new(64, 3),
        ];
        for (i, (w, h)) in [(7, 9), (31, 40), (32, 32), (100, 77), (1237, 301)]
            .into_iter()
            .enumerate()
        {
            images.push(busy_bilevel(w, h, i as u64 + 1));
        }
        for (i, b) in images.into_iter().enumerate() {
            let p = dir.join(format!("g4-{i}.tif"));
            let img = OutputImage::Bilevel(b.clone());
            save_image(
                &img,
                &p,
                OutputFormat::Tiff,
                Dpi::square(400),
                TiffCompression::G4,
            )
            .unwrap();
            assert_eq!(tiff_tag(&p, Tag::Compression), Some(4), "{p:?}");
            assert_eq!(tiff_tag(&p, Tag::PhotometricInterpretation), Some(0));
            assert_eq!(tiff_tag(&p, Tag::FillOrder), Some(1));
            assert_eq!(tiff_tag(&p, Tag::BitsPerSample), Some(1));
            let back = load_image(&p).unwrap();
            assert_eq!(back.dpi_from_file, Some(Dpi::square(400)));
            assert_eq!(BinaryImage::from_gray(&back.gray, 128), b, "{p:?}");
            // The data in memory is the same as in the file.
            let lzw = dir.join(format!("lzw-{i}.tif"));
            save_image(
                &img,
                &lzw,
                OutputFormat::Tiff,
                Dpi::square(400),
                TiffCompression::Lzw,
            )
            .unwrap();
            assert_eq!(load_image(&lzw).unwrap().gray, back.gray);
        }
        // Grayscale and color pages are written with LZW.
        let g = OutputImage::Gray(GrayImage::new(20, 10));
        let p = dir.join("gray-g4.tif");
        save_image(
            &g,
            &p,
            OutputFormat::Tiff,
            Dpi::square(300),
            TiffCompression::G4,
        )
        .unwrap();
        assert_eq!(tiff_tag(&p, Tag::Compression), Some(5));
        assert_eq!(load_image(&p).unwrap().gray, g.to_gray());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn compression_names() {
        for s in ["g4", "G4", "ccitt", "group4"] {
            assert_eq!(TiffCompression::parse(s), Some(TiffCompression::G4));
        }
        assert_eq!(
            serde_json::to_string(&TiffCompression::G4).unwrap(),
            "\"g4\""
        );
    }

    /// A page of a test TIFF.
    struct TiffPage {
        width: u32,
        height: u32,
        samples: u16,
        bits: u16,
        photometric: u16,
        compression: u16,
        data: Vec<u8>,
        dpi: u32,
        thumbnail: bool,
    }

    fn write_tiff_pages<K: tiff::encoder::TiffKind>(
        mut enc: tiff::encoder::TiffEncoder<File, K>,
        pages: &[TiffPage],
    ) {
        use tiff::encoder::Rational;
        use tiff::tags::Tag;
        for p in pages {
            let mut dir = enc.image_directory().unwrap();
            let offset = dir.write_data(p.data.as_slice()).unwrap();
            if p.thumbnail {
                dir.write_tag(Tag::NewSubfileType, 1u32).unwrap();
            }
            dir.write_tag(Tag::ImageWidth, p.width).unwrap();
            dir.write_tag(Tag::ImageLength, p.height).unwrap();
            if p.samples == 3 {
                dir.write_tag(Tag::BitsPerSample, &[8u16, 8, 8][..])
                    .unwrap();
            } else {
                dir.write_tag(Tag::BitsPerSample, p.bits).unwrap();
            }
            dir.write_tag(Tag::Compression, p.compression).unwrap();
            dir.write_tag(Tag::PhotometricInterpretation, p.photometric)
                .unwrap();
            dir.write_tag(Tag::StripOffsets, offset as u32).unwrap();
            dir.write_tag(Tag::SamplesPerPixel, p.samples).unwrap();
            dir.write_tag(Tag::RowsPerStrip, p.height).unwrap();
            dir.write_tag(Tag::StripByteCounts, p.data.len() as u32)
                .unwrap();
            dir.write_tag(Tag::XResolution, Rational { n: p.dpi, d: 1 })
                .unwrap();
            dir.write_tag(Tag::YResolution, Rational { n: p.dpi, d: 1 })
                .unwrap();
            dir.write_tag(Tag::ResolutionUnit, 2u16).unwrap();
            dir.finish().unwrap();
        }
    }

    fn pattern(w: u32, h: u32) -> Vec<u8> {
        (0..w * h).map(|i| (i * 37 % 251) as u8).collect()
    }

    /// Black where `(x / 4 + y / 3)` is even, as CCITT G4 data.
    fn g4_checks(w: u32, h: u32) -> Vec<u8> {
        use fax::{Color, VecWriter, encoder::Encoder};
        let mut enc = Encoder::new(VecWriter::new());
        for y in 0..h {
            let line = (0..w).map(|x| {
                if (x / 4 + y / 3).is_multiple_of(2) {
                    Color::Black
                } else {
                    Color::White
                }
            });
            enc.encode_line(line, w as u16).unwrap();
        }
        enc.finish().unwrap().finish()
    }

    /// A gray page, a thumbnail of it, a CCITT G4 page and a color page.
    fn three_pages() -> Vec<TiffPage> {
        vec![
            TiffPage {
                width: 30,
                height: 20,
                samples: 1,
                bits: 8,
                photometric: 1,
                compression: 1,
                data: pattern(30, 20),
                dpi: 200,
                thumbnail: false,
            },
            TiffPage {
                width: 3,
                height: 2,
                samples: 1,
                bits: 8,
                photometric: 1,
                compression: 1,
                data: vec![9; 6],
                dpi: 20,
                thumbnail: true,
            },
            TiffPage {
                width: 40,
                height: 30,
                samples: 1,
                bits: 1,
                photometric: 0,
                compression: 4,
                data: g4_checks(40, 30),
                dpi: 300,
                thumbnail: false,
            },
            TiffPage {
                width: 10,
                height: 10,
                samples: 3,
                bits: 8,
                photometric: 2,
                compression: 1,
                data: (0..300).map(|i| (i * 11 % 256) as u8).collect(),
                dpi: 400,
                thumbnail: false,
            },
        ]
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("st-io-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every page of a multi-page TIFF (and of a BigTIFF) loads with its own resolution;
    /// reduced-resolution copies are not pages.
    #[test]
    fn multi_page_tiff() {
        let dir = temp_dir("tiff-pages");
        let classic = dir.join("pages.tif");
        let big = dir.join("pages-big.tif");
        write_tiff_pages(
            tiff::encoder::TiffEncoder::new(File::create(&classic).unwrap()).unwrap(),
            &three_pages(),
        );
        write_tiff_pages(
            tiff::encoder::TiffEncoder::new_big(File::create(&big).unwrap()).unwrap(),
            &three_pages(),
        );
        for path in [&classic, &big] {
            assert_eq!(page_count(path).unwrap(), 3, "{path:?}");
            let first = load_page(path, Some(1)).unwrap();
            assert_eq!(first.gray.data(), &pattern(30, 20)[..]);
            assert_eq!(first.dpi_from_file, Some(Dpi::square(200)));
            assert_eq!(first.page, Some(1));
            let whole = load_image(path).unwrap();
            assert_eq!(whole.gray, first.gray);
            assert_eq!(whole.dpi_from_file, first.dpi_from_file);

            let bilevel = load_page(path, Some(2)).unwrap();
            assert_eq!(bilevel.gray.size(), (40, 30));
            assert_eq!(bilevel.dpi_from_file, Some(Dpi::square(300)));
            assert!(bilevel.color.is_none());
            for y in 0..30u32 {
                for x in 0..40 {
                    let black = (x / 4 + y / 3).is_multiple_of(2);
                    let v = bilevel.gray.data()[(y * 40 + x) as usize];
                    assert_eq!(v, if black { 0 } else { 255 }, "({x}, {y}) of {path:?}");
                }
            }

            let color = load_page(path, Some(3)).unwrap();
            assert_eq!(color.dpi_from_file, Some(Dpi::square(400)));
            let rgb = color.color.expect("a color page");
            assert_eq!(rgb.data()[..6], [0, 11, 22, 33, 44, 55]);

            assert!(load_page(path, Some(4)).is_err());
        }
        // An image file has a page 1 only.
        let png = dir.join("one.png");
        save_image(
            &OutputImage::Gray(GrayImage::new(4, 4)),
            &png,
            OutputFormat::Png,
            Dpi::square(300),
            TiffCompression::Lzw,
        )
        .unwrap();
        assert_eq!(page_count(&png).unwrap(), 1);
        assert!(load_page(&png, Some(1)).is_ok());
        assert!(load_page(&png, Some(2)).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The pages of a scanned PDF are images with the resolution of the page; a resolution
    /// too low for a scan is reported but not used.
    #[test]
    fn pdf_pages() {
        use crate::pdf::testing::*;
        let dir = temp_dir("pdf-pages");
        let page = |dpi: u32| {
            let (w, h) = (60, 80);
            let size = (w as f64 * 72.0 / dpi as f64, h as f64 * 72.0 / dpi as f64);
            TestPage {
                size,
                rotate: 0,
                images: vec![TestImage {
                    width: w,
                    height: h,
                    color_space: "/DeviceRGB",
                    bits: 8,
                    filter: None,
                    decode_parms: None,
                    extra: "",
                    data: (0..w * h * 3).map(|i| (i % 7 * 30) as u8).collect(),
                }],
                content: full_page(size),
            }
        };
        let path = dir.join("book.pdf");
        std::fs::write(&path, pdf(&[page(300), page(100)])).unwrap();
        assert_eq!(page_count(&path).unwrap(), 2);
        let first = load_page(&path, Some(1)).unwrap();
        assert_eq!(first.gray.size(), (60, 80));
        assert!(first.color.is_some());
        assert_eq!(first.dpi_from_file, Some(Dpi::square(300)));
        assert_eq!(load_image(&path).unwrap().gray, first.gray);
        let second = load_page(&path, Some(2)).unwrap();
        assert_eq!(second.dpi_from_file, None);
        assert_eq!(second.ignored_file_dpi, Some(Dpi::square(100)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Collecting the inputs of a directory makes an image of every page of its files.
    #[test]
    fn collected_files_are_split_into_pages() {
        use crate::pdf::testing::*;
        let dir = temp_dir("collect");
        write_tiff_pages(
            tiff::encoder::TiffEncoder::new(File::create(dir.join("a.tif")).unwrap()).unwrap(),
            &three_pages(),
        );
        let page = || {
            let size = (72.0, 72.0);
            TestPage {
                size,
                rotate: 0,
                images: vec![TestImage {
                    width: 300,
                    height: 300,
                    color_space: "/DeviceGray",
                    bits: 8,
                    filter: None,
                    decode_parms: None,
                    extra: "",
                    data: vec![200; 300 * 300],
                }],
                content: full_page(size),
            }
        };
        std::fs::write(dir.join("b.pdf"), pdf(&[page(), page()])).unwrap();
        std::fs::write(dir.join("d.PDF"), pdf(&[page()])).unwrap();
        save_image(
            &OutputImage::Gray(GrayImage::new(4, 4)),
            &dir.join("c.png"),
            OutputFormat::Png,
            Dpi::square(300),
            TiffCompression::Lzw,
        )
        .unwrap();
        std::fs::write(dir.join("e.txt"), "not an image").unwrap();
        let found = collect_inputs(std::slice::from_ref(&dir)).unwrap();
        let names: Vec<String> = found.iter().map(InputImage::file_name).collect();
        assert_eq!(
            names,
            [
                "a.tif #1", "a.tif #2", "a.tif #3", "b.pdf #1", "b.pdf #2", "c.png", "d.PDF"
            ]
        );
        assert_eq!(found[4], InputImage::new(dir.join("b.pdf"), Some(2)));
        // A file named alone is split too.
        assert_eq!(collect_inputs(&[dir.join("b.pdf")]).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A resolution below 150 DPI in a file is not taken; 150 is.
    #[test]
    fn low_resolution_in_file_is_ignored() {
        let dir = std::env::temp_dir().join(format!("st-io-lowdpi-{}", std::process::id()));
        let g = OutputImage::Gray(GrayImage::new(40, 30));
        for (dpi, used) in [
            (72, false),
            (96, false),
            (149, false),
            (150, true),
            (300, true),
        ] {
            for fmt in [OutputFormat::Png, OutputFormat::Tiff] {
                let p = dir.join(format!("g{dpi}.{}", fmt.extension()));
                save_image(&g, &p, fmt, Dpi::square(dpi), TiffCompression::Lzw).unwrap();
                let back = load_image(&p).unwrap();
                let d = Some(Dpi::square(dpi));
                if used {
                    assert_eq!(
                        (back.dpi_from_file, back.ignored_file_dpi),
                        (d, None),
                        "{p:?}"
                    );
                } else {
                    assert_eq!(
                        (back.dpi_from_file, back.ignored_file_dpi),
                        (None, d),
                        "{p:?}"
                    );
                }
            }
        }
        // One low axis is enough to ignore the resolution.
        let p = dir.join("g300x100.tif");
        save_image(
            &g,
            &p,
            OutputFormat::Tiff,
            Dpi::new(300, 100),
            TiffCompression::Lzw,
        )
        .unwrap();
        assert_eq!(load_image(&p).unwrap().dpi_from_file, None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

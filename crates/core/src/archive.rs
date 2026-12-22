//! Comic book archives: cbz, cbr and cb7 files, ZIP, RAR and 7z archives of page images, every
//! image of which is an input image.
//!
//! The format comes from the first bytes, not from the extension: many `.cbr` files are ZIP
//! archives, and a few `.cbz` are RAR. The pages are the image files of the archive, at any depth
//! of folders, in the natural order of their paths (`page2` before `page10`), whatever the order
//! the archive keeps them in. The `__MACOSX` folder of archives made on macOS, with its `._`
//! copies of the images, is left out, and so are the files that are not images (`ComicInfo.xml`,
//! text files).
//!
//! The three formats are read in Rust (zip, rars, sevenz-rust2). In a solid archive (RAR or 7z)
//! a file can only be decoded with the ones before it, so the pages of the archive read last are
//! decoded all at once and kept in memory, as long as they take at most [`SOLID_CACHE_BYTES`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use anyhow::{Context, Result, anyhow, bail};

use crate::io::natural_cmp;
use crate::memory;

/// The format of an archive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    Rar,
    SevenZip,
}

impl Format {
    /// The format of an archive from its first bytes; `None` for any other file.
    pub fn detect(head: &[u8]) -> Option<Format> {
        if head.starts_with(b"PK\x03\x04") || head.starts_with(b"PK\x05\x06") {
            Some(Format::Zip)
        } else if head.starts_with(b"Rar!\x1a\x07") {
            Some(Format::Rar)
        } else if head.starts_with(b"7z\xbc\xaf\x27\x1c") {
            Some(Format::SevenZip)
        } else {
            None
        }
    }

    fn name(self) -> &'static str {
        match self {
            Format::Zip => "ZIP",
            Format::Rar => "RAR",
            Format::SevenZip => "7z",
        }
    }
}

/// Extensions of the files of an archive that are pages.
pub const PAGE_EXTENSIONS: &[&str] = &[
    "tif", "tiff", "png", "jpg", "jpeg", "jpe", "jfif", "bmp", "gif", "webp", "pnm", "pbm", "pgm",
    "ppm", "tga",
];

/// Whether the file of an archive at `name` (folders separated by `/`) is a page: an image,
/// outside the `__MACOSX` folder and not one of its `._` files.
pub fn is_page(name: &str) -> bool {
    let mut parts = name.split('/').filter(|p| !p.is_empty());
    let Some(file) = parts.next_back() else {
        return false;
    };
    if parts.any(|p| p.eq_ignore_ascii_case("__MACOSX")) || file.starts_with("._") {
        return false;
    }
    Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| PAGE_EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// The order of the pages: their paths compared folder by folder, each name in natural order.
pub fn page_order(a: &str, b: &str) -> Ordering {
    let parts = |s: &str| {
        s.split('/')
            .filter(|p| !p.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let (a, b) = (parts(a), parts(b));
    a.iter()
        .zip(&b)
        .map(|(x, y)| natural_cmp(x, y))
        .find(|o| o.is_ne())
        .unwrap_or_else(|| a.len().cmp(&b.len()))
}

/// A page of an archive.
#[derive(Clone, Debug)]
struct Member {
    /// Its path in the archive, folders separated by `/`.
    name: String,
    /// Its name as the archive stores it (7z files are read by name).
    stored_name: String,
    /// Its place in the archive's own list of files.
    index: usize,
    /// Its size, unpacked.
    size: u64,
}

/// The pages of an archive.
#[derive(Debug)]
struct Listing {
    format: Format,
    /// Whether a file of the archive is decoded with the ones before it.
    solid: bool,
    /// In the order of the book.
    pages: Vec<Member>,
}

/// A page read from an archive.
pub struct Page {
    /// Its path in the archive.
    pub name: String,
    /// The bytes of its image file.
    pub data: Vec<u8>,
}

/// The size and time of a file when it was read.
type Stamp = (u64, Option<SystemTime>);

fn stamp(path: &Path) -> Result<Stamp> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("cannot open {}", path.display()))?;
    Ok((meta.len(), meta.modified().ok()))
}

/// The pages of the archives read last: listing the files of a RAR archive means reading its
/// headers spread over the whole file.
static LISTINGS: Mutex<Vec<(PathBuf, Stamp, Arc<Listing>)>> = Mutex::new(Vec::new());

fn listing(path: &Path) -> Result<Arc<Listing>> {
    let stamp = stamp(path)?;
    {
        let mut cache = LISTINGS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = cache.iter().position(|c| c.0 == path && c.1 == stamp) {
            let c = cache.remove(i);
            let listing = c.2.clone();
            cache.insert(0, c);
            return Ok(listing);
        }
    }
    let listing = Arc::new(read_listing(path).with_context(|| path.display().to_string())?);
    let mut cache = LISTINGS.lock().unwrap_or_else(PoisonError::into_inner);
    cache.retain(|c| c.0 != path);
    cache.insert(0, (path.to_path_buf(), stamp, listing.clone()));
    cache.truncate(8);
    Ok(listing)
}

fn format_of(path: &Path) -> Result<Format> {
    let mut head = [0u8; 8];
    let mut f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let n = f.read(&mut head)?;
    Format::detect(&head[..n]).ok_or_else(|| anyhow!("not a ZIP, RAR or 7z archive"))
}

fn read_listing(path: &Path) -> Result<Listing> {
    let format = format_of(path)?;
    // (name as stored, index, size, encrypted)
    let (files, solid): (Vec<(String, usize, u64, bool)>, bool) = match format {
        Format::Zip => {
            let mut zip = open_zip(path)?;
            let mut files = Vec::with_capacity(zip.len());
            for i in 0..zip.len() {
                let f = zip.by_index_raw(i).map_err(zip_error)?;
                if !f.is_dir() {
                    files.push((
                        f.name().map_err(zip_error)?.into_owned(),
                        i,
                        f.size(),
                        f.encrypted(),
                    ));
                }
            }
            (files, false)
        }
        Format::Rar => {
            let rar = open_rar(path)?;
            let encoding = rar.detect_legacy_name_encoding();
            let files = rar
                .members()
                .enumerate()
                .filter(|(_, m)| m.meta.has_payload())
                .map(|(i, m)| {
                    let name = match m.decoded_name(encoding) {
                        Ok(n) => String::from_utf8_lossy(&n).into_owned(),
                        Err(_) => m.meta.name_lossy(),
                    };
                    (name, i, m.meta.unpacked_size, m.meta.is_encrypted)
                })
                .collect();
            (files, rar.is_solid())
        }
        Format::SevenZip => {
            let reader = open_7z(path)?;
            let archive = reader.archive();
            let files = archive
                .files
                .iter()
                .enumerate()
                .filter(|(_, f)| !f.is_directory && f.has_stream)
                .map(|(i, f)| (f.name.clone(), i, f.size, false))
                .collect();
            (files, archive.is_solid)
        }
    };
    let mut pages: Vec<Member> = Vec::new();
    for (stored_name, index, size, encrypted) in files {
        let name = stored_name.replace('\\', "/");
        if !is_page(&name) {
            continue;
        }
        if encrypted {
            bail!(
                "the {} archive is protected by a password, which this program cannot open",
                format.name()
            );
        }
        pages.push(Member {
            name,
            stored_name,
            index,
            size,
        });
    }
    pages.sort_by(|a, b| page_order(&a.name, &b.name));
    Ok(Listing {
        format,
        solid,
        pages,
    })
}

/// What an archive is ([`info`]).
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub format: Format,
    /// Whether a file is decoded with the ones before it.
    pub solid: bool,
    /// The number of pages.
    pub pages: u32,
}

/// The format of an archive, whether it is solid, and its number of pages.
pub fn info(path: &Path) -> Result<Info> {
    let l = listing(path)?;
    Ok(Info {
        format: l.format,
        solid: l.solid,
        pages: l.pages.len() as u32,
    })
}

/// The number of pages of an archive.
pub fn page_count(path: &Path) -> Result<u32> {
    Ok(listing(path)?.pages.len() as u32)
}

/// The paths in the archive of its pages, in the order of the book.
pub fn page_names(path: &Path) -> Result<Vec<String>> {
    Ok(listing(path)?
        .pages
        .iter()
        .map(|m| m.name.clone())
        .collect())
}

/// Page `page` (counted from 1) of an archive: the bytes of its image file.
pub fn read_page(path: &Path, page: u32) -> Result<Page> {
    let listing = listing(path)?;
    let n = listing.pages.len();
    if n == 0 {
        bail!("{} holds no images", path.display());
    }
    let member = page
        .checked_sub(1)
        .and_then(|i| listing.pages.get(i as usize))
        .ok_or_else(|| anyhow!("{} has no page {page} (it has {n})", path.display()))?;
    let data = memory::check_size(member.size)
        .and_then(|()| match listing.solid {
            true => read_solid(path, &listing, page as usize - 1),
            false => read_member(path, listing.format, member),
        })
        .with_context(|| format!("page {page} of {} ({})", path.display(), member.name))?;
    Ok(Page {
        name: member.name.clone(),
        data,
    })
}

/// Bytes the pages of a solid archive may take to be kept in memory.
pub const SOLID_CACHE_BYTES: u64 = 1 << 30;

/// The pages of the solid archive read last, decoded.
struct SolidPages {
    path: PathBuf,
    stamp: Stamp,
    /// `None` when they could not all be decoded: a damaged file stops the decoding of those
    /// after it, and the pages are then read one at a time, those before it still.
    pages: Option<Arc<Vec<Vec<u8>>>>,
}

static SOLID: Mutex<Option<SolidPages>> = Mutex::new(None);

/// Page `i` (from 0) of a solid archive: all its pages are decoded at once and kept, unless
/// they take more than [`SOLID_CACHE_BYTES`].
fn read_solid(path: &Path, listing: &Listing, i: usize) -> Result<Vec<u8>> {
    let sizes = listing.pages.iter().map(|m| m.size);
    let total = sizes.fold(0u64, |total, size| total.saturating_add(size));
    if total > SOLID_CACHE_BYTES || !memory::is_available(total) {
        return read_member(path, listing.format, &listing.pages[i]);
    }
    let stamp = stamp(path)?;
    // Held while decoding, so that the pages loaded at the same time decode the archive once.
    let mut cache = SOLID.lock().unwrap_or_else(PoisonError::into_inner);
    if !cache
        .as_ref()
        .is_some_and(|c| c.path == path && c.stamp == stamp)
    {
        let pages = match read_all(path, listing) {
            Ok(pages) => Some(Arc::new(pages)),
            Err(e) => {
                log::warn!("{}: {e:#}; reading its pages one at a time", path.display());
                None
            }
        };
        *cache = Some(SolidPages {
            path: path.to_path_buf(),
            stamp,
            pages,
        });
    }
    match cache.as_ref().and_then(|c| c.pages.clone()) {
        Some(pages) => Ok(pages[i].clone()),
        None => {
            drop(cache);
            read_member(path, listing.format, &listing.pages[i])
        }
    }
}

/// Every page of an archive, decoded in one pass.
fn read_all(path: &Path, listing: &Listing) -> Result<Vec<Vec<u8>>> {
    match listing.format {
        Format::Rar => {
            let rar = open_rar(path)?;
            let indices: Vec<usize> = listing.pages.iter().map(|m| m.index).collect();
            rar.read_members_at(&indices, None)
                .map_err(rar_error)?
                .into_iter()
                .zip(&listing.pages)
                .map(|(d, m)| d.ok_or_else(|| anyhow!("{} is not in the archive", m.name)))
                .collect()
        }
        Format::SevenZip => {
            let mut reader = open_7z(path)?;
            // The files of the archive, as the decoder hands them over, by address.
            let addresses: Vec<usize> = reader
                .archive()
                .files
                .iter()
                .map(|f| f as *const _ as usize)
                .collect();
            let mut page_of = HashMap::new();
            for (p, m) in listing.pages.iter().enumerate() {
                page_of.insert(addresses[m.index], p);
            }
            let mut pages = vec![None; listing.pages.len()];
            reader
                .for_each_entries(|entry, r| {
                    let mut data = Vec::new();
                    match page_of.get(&(entry as *const _ as usize)) {
                        Some(&p) => {
                            data.reserve(entry.size as usize);
                            r.read_to_end(&mut data)?;
                            pages[p] = Some(data);
                        }
                        None => {
                            std::io::copy(r, &mut std::io::sink())?;
                        }
                    }
                    Ok(true)
                })
                .map_err(sevenz_error)?;
            pages
                .into_iter()
                .zip(&listing.pages)
                .map(|(d, m)| d.ok_or_else(|| anyhow!("{} is not in the archive", m.name)))
                .collect()
        }
        Format::Zip => listing
            .pages
            .iter()
            .map(|m| read_member(path, Format::Zip, m))
            .collect(),
    }
}

/// One file of an archive.
fn read_member(path: &Path, format: Format, member: &Member) -> Result<Vec<u8>> {
    match format {
        Format::Zip => {
            let mut zip = open_zip(path)?;
            let mut f = zip.by_index(member.index).map_err(zip_error)?;
            let mut data = Vec::with_capacity(member.size as usize);
            f.read_to_end(&mut data)?;
            Ok(data)
        }
        Format::Rar => open_rar(path)?
            .read_member_at(member.index, None)
            .map_err(rar_error)?
            .ok_or_else(|| anyhow!("{} is not in the archive", member.name)),
        Format::SevenZip => open_7z(path)?
            .read_file(&member.stored_name)
            .map_err(sevenz_error),
    }
}

fn open_zip(path: &Path) -> Result<zip::ZipArchive<BufReader<File>>> {
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    zip::ZipArchive::new(BufReader::new(f)).map_err(zip_error)
}

fn open_rar(path: &Path) -> Result<rars::Archive> {
    rars::ArchiveReader::read_path(path).map_err(rar_error)
}

fn open_7z(path: &Path) -> Result<sevenz_rust2::ArchiveReader<BufReader<File>>> {
    let f = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    sevenz_rust2::ArchiveReader::new(BufReader::new(f), sevenz_rust2::Password::empty())
        .map_err(sevenz_error)
}

const PASSWORD: &str = "the archive is protected by a password, which this program cannot open";

fn zip_error(e: zip::result::ZipError) -> anyhow::Error {
    match e {
        zip::result::ZipError::UnsupportedArchive(m)
            if m == zip::result::ZipError::PASSWORD_REQUIRED =>
        {
            anyhow!(PASSWORD)
        }
        e => anyhow!("ZIP: {e}"),
    }
}

fn rar_error(e: rars::Error) -> anyhow::Error {
    match e.kind() {
        rars::ErrorKind::PasswordRequired | rars::ErrorKind::BadPassword => anyhow!(PASSWORD),
        _ => anyhow!("RAR: {e}"),
    }
}

fn sevenz_error(e: sevenz_rust2::Error) -> anyhow::Error {
    match e {
        sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_) => {
            anyhow!(PASSWORD)
        }
        e => anyhow!("7z: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use scantailor_imageproc::GrayImage;

    use super::*;
    use crate::io::{Dpi, OutputImage, collect_inputs, encode_png, load_page};

    /// A gray PNG at 300 DPI, `width` pixels wide: the widths tell the pages apart.
    fn png(width: u32) -> Vec<u8> {
        encode_png(
            &OutputImage::Gray(GrayImage::filled(width, 20, 200)),
            Dpi::square(300),
        )
        .unwrap()
    }

    /// The files of a book, as an archive may keep them: out of order, in a folder, with the
    /// leftovers of macOS and a file that is not an image. In order, the pages are 11, 12, 13 and
    /// 14 pixels wide.
    fn book() -> Vec<(&'static str, Vec<u8>)> {
        vec![
            ("book/page 10.png", png(14)),
            ("book/page 2.png", png(12)),
            (
                "__MACOSX/book/._page 2.png",
                b"\0\x05\x16\x07\0\x02\0\0Mac OS X".to_vec(),
            ),
            ("book/page 1.png", png(11)),
            ("ComicInfo.xml", b"<ComicInfo/>".to_vec()),
            ("book/page 3.png", png(13)),
        ]
    }

    const NAMES: [&str; 4] = [
        "book/page 1.png",
        "book/page 2.png",
        "book/page 3.png",
        "book/page 10.png",
    ];

    fn zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        w.add_directory("book/", options).unwrap();
        for (name, data) in files {
            w.start_file(*name, options).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn rar(files: &[(&str, Vec<u8>)], version: rars::ArchiveVersion, solid: bool) -> Vec<u8> {
        let mut b = rars::Builder::new(version).solid(solid);
        for (name, data) in files {
            b.add_bytes(name.as_bytes().to_vec(), data.clone(), None, None)
                .unwrap();
        }
        b.to_bytes().unwrap()
    }

    fn sevenz(files: &[(&str, Vec<u8>)], solid: bool) -> Vec<u8> {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let mut w = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
        if solid {
            let entries = files.iter().map(|f| ArchiveEntry::new_file(f.0)).collect();
            let readers = files
                .iter()
                .map(|f| Cursor::new(f.1.clone()).into())
                .collect();
            w.push_archive_entries(entries, readers).unwrap();
        } else {
            for (name, data) in files {
                w.push_archive_entry(ArchiveEntry::new_file(name), Some(Cursor::new(data)))
                    .unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("st-archive-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pages_are_images_outside_macos_folders() {
        assert!(is_page("page 1.JPG"));
        assert!(is_page("scans/2/p.tiff"));
        assert!(!is_page("__MACOSX/scans/._p.jpg"));
        assert!(!is_page("scans/__macosx/p.jpg"));
        assert!(!is_page("scans/._p.jpg"));
        assert!(!is_page("ComicInfo.xml"));
        assert!(!is_page("scans/"));
        assert!(!is_page("jpg"));
    }

    #[test]
    fn pages_go_in_natural_order_folder_by_folder() {
        let mut v = vec![
            "b/1.jpg",
            "a b/1.jpg",
            "a/10.jpg",
            "a/2.jpg",
            "A/1.jpg",
            "page 999a.jpg",
            "page 000b.jpg",
            "page 001.jpg",
            "page 000a.jpg",
        ];
        v.sort_by(|a, b| page_order(a, b));
        assert_eq!(
            v,
            [
                "A/1.jpg",
                "a/2.jpg",
                "a/10.jpg",
                "a b/1.jpg",
                "b/1.jpg",
                "page 000a.jpg",
                "page 000b.jpg",
                "page 001.jpg",
                "page 999a.jpg",
            ]
        );
    }

    #[test]
    fn formats_come_from_the_first_bytes() {
        assert_eq!(Format::detect(&zip(&book())), Some(Format::Zip));
        let rar5 = rar(&book(), rars::ArchiveVersion::Rar50, false);
        assert_eq!(Format::detect(&rar5), Some(Format::Rar));
        let rar4 = rar(&book(), rars::ArchiveVersion::Rar29, false);
        assert_eq!(Format::detect(&rar4), Some(Format::Rar));
        assert_eq!(
            Format::detect(&sevenz(&book(), true)),
            Some(Format::SevenZip)
        );
        assert_eq!(Format::detect(b"%PDF-1.4"), None);
    }

    #[test]
    fn every_page_of_every_kind_of_archive_loads_in_order() {
        use rars::ArchiveVersion::{Rar29, Rar50};
        let dir = temp_dir("kinds");
        let files = book();
        let archives = [
            ("zip.cbz", zip(&files), Format::Zip, false),
            // Many .cbr files are ZIP archives.
            ("zip.cbr", zip(&files), Format::Zip, false),
            ("rar4.cbr", rar(&files, Rar29, false), Format::Rar, false),
            (
                "rar4-solid.cbr",
                rar(&files, Rar29, true),
                Format::Rar,
                true,
            ),
            ("rar5.cbr", rar(&files, Rar50, false), Format::Rar, false),
            (
                "rar5-solid.cbr",
                rar(&files, Rar50, true),
                Format::Rar,
                true,
            ),
            ("7z.cb7", sevenz(&files, false), Format::SevenZip, false),
            ("7z-solid.cb7", sevenz(&files, true), Format::SevenZip, true),
        ];
        for (name, bytes, format, solid) in archives {
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            let i = info(&path).unwrap();
            assert_eq!((i.format, i.solid, i.pages), (format, solid, 4), "{name}");
            assert_eq!(page_names(&path).unwrap(), NAMES, "{name}");
            let inputs = collect_inputs(std::slice::from_ref(&path)).unwrap();
            let pages: Vec<Option<u32>> = inputs.iter().map(|i| i.page).collect();
            assert_eq!(pages, [Some(1), Some(2), Some(3), Some(4)], "{name}");
            // Out of order, as the pages of a project may be loaded.
            for n in [3, 1, 4, 2] {
                let p = load_page(&path, Some(n)).unwrap();
                assert_eq!((p.width(), p.height()), (10 + n, 20), "{name} #{n}");
                assert_eq!(p.dpi_from_file, Some(Dpi::square(300)), "{name} #{n}");
                assert!(p.color.is_none());
            }
            let e = load_page(&path, Some(5)).unwrap_err();
            assert!(format!("{e:#}").contains("no page 5 (it has 4)"), "{e:#}");
        }
        // A directory gives the archives among its files.
        assert_eq!(
            collect_inputs(std::slice::from_ref(&dir)).unwrap().len(),
            4 * 8
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A TGA is known by its name in the archive: it has no mark of its own.
    #[test]
    fn pages_known_by_their_name() {
        let dir = temp_dir("tga");
        let mut tga = Cursor::new(Vec::new());
        image::GrayImage::from_pixel(7, 5, image::Luma([90]))
            .write_to(&mut tga, image::ImageFormat::Tga)
            .unwrap();
        let path = dir.join("tga.cbz");
        let files = [("1.png", png(30)), ("2.tga", tga.into_inner())];
        std::fs::write(&path, zip(&files)).unwrap();
        let page = load_page(&path, Some(2)).unwrap();
        assert_eq!((page.width(), page.height()), (7, 5));
        assert!(page.gray.data().iter().all(|&v| v == 90));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_archive_of_one_image_is_one_image() {
        let dir = temp_dir("single");
        let path = dir.join("cover.cbz");
        std::fs::write(&path, zip(&[("cover.png", png(30))])).unwrap();
        let inputs = collect_inputs(std::slice::from_ref(&path)).unwrap();
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].page, None);
        assert_eq!(inputs[0].load().unwrap().width(), 30);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn archives_without_images_or_with_damaged_ones_say_so() {
        let dir = temp_dir("bad");
        let empty = dir.join("empty.cbz");
        std::fs::write(&empty, zip(&[("notes.txt", b"no pages".to_vec())])).unwrap();
        let e = load_page(&empty, None).unwrap_err();
        assert!(format!("{e:#}").contains("holds no images"), "{e:#}");

        let damaged = dir.join("damaged.cbz");
        std::fs::write(&damaged, zip(&[("p1.jpg", b"not a JPEG".to_vec())])).unwrap();
        let e = format!("{:#}", load_page(&damaged, None).unwrap_err());
        assert!(e.contains("p1.jpg in") && e.contains("damaged.cbz"), "{e}");

        let cut = dir.join("cut.cbr");
        let mut bytes = rar(&book(), rars::ArchiveVersion::Rar29, false);
        bytes.truncate(bytes.len() / 2);
        std::fs::write(&cut, bytes).unwrap();
        assert!(load_page(&cut, Some(4)).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A PNG of noise, which does not compress, `width` x 20 pixels.
    fn noise_png(width: u32, seed: u32) -> Vec<u8> {
        let mut x = seed.wrapping_mul(2_654_435_761) | 1;
        let data = (0..width * 20)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        encode_png(
            &OutputImage::Gray(GrayImage::from_raw(width, 20, data)),
            Dpi::square(300),
        )
        .unwrap()
    }

    /// In a solid archive with a damaged file, the pages decoded before it still load.
    #[test]
    fn pages_before_the_damage_of_a_solid_archive_load() {
        use rars::ArchiveVersion::{Rar29, Rar50};
        let dir = temp_dir("solid-damage");
        // The last file, "page 4.png", is the damaged one. The files are larger than what the
        // decoders read ahead.
        let files: Vec<(&str, Vec<u8>)> = vec![
            ("page 1.png", noise_png(5001, 1)),
            ("page 2.png", noise_png(5002, 2)),
            ("page 3.png", noise_png(5003, 3)),
            ("page 4.png", noise_png(5004, 4)),
        ];
        let seven = sevenz(&files, true);
        // Where the packed data of the files ends, before the header (itself packed).
        let a =
            sevenz_rust2::Archive::read(&mut Cursor::new(&seven), &sevenz_rust2::Password::empty())
                .unwrap();
        let packed_end = 32 + (a.pack_pos() + a.pack_sizes()[0]) as usize;
        let archives = [
            // A RAR archive ends with the end-of-archive block, a few bytes.
            ("rar4.cbr", rar(&files, Rar29, true), None),
            ("rar5.cbr", rar(&files, Rar50, true), None),
            ("7z.cb7", seven, Some(packed_end)),
        ];
        for (name, mut bytes, end) in archives {
            let at = end.unwrap_or(bytes.len()) - 40;
            bytes[at] ^= 0x55;
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            let loaded: Vec<bool> = (1..=4).map(|n| load_page(&path, Some(n)).is_ok()).collect();
            assert_eq!(loaded, [true, true, true, false], "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn password_protected_archives_are_refused() {
        let dir = temp_dir("password");
        let path = dir.join("locked.cbr");
        let mut b = rars::Builder::new(rars::ArchiveVersion::Rar50).password(Some(b"x".to_vec()));
        b.add_bytes(b"p1.png".to_vec(), png(10), None, None)
            .unwrap();
        std::fs::write(&path, b.to_bytes().unwrap()).unwrap();
        let e = format!("{:#}", load_page(&path, None).unwrap_err());
        assert!(e.contains("password"), "{e}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

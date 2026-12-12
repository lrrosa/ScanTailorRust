//! The pages of ABBYY FineReader projects, read in place (versions 12 and 14; the projects are
//! never written).
//!
//! A project is a folder with `_FRBatch.pac`, which holds the order of the pages among much else,
//! and a folder per page, `0001`, `0002`..., numbered in the order the pages were added: page
//! folder `n` has the id `n - 1` in the batch file. The image of a page is in its `Image` folder:
//!
//! - `grayComponent.frdat`, the luminance: an 8-bit BMP with an inverted gray palette (version
//!   12) or a TIFF (version 14, compressed with Deflate);
//! - `cbComponent.frdat` and `crComponent.frdat`, for color pages: the chrominance, at half the
//!   resolution, inverted (255 is the most negative value);
//! - `bwPage.frdat`, a bilevel TIFF (CCITT Group 4) made from the gray, the only image of some
//!   pages;
//! - `parameters.frdat`, with the size and the resolution of the image.
//!
//! These were worked out from the files of the two versions; nothing of ABBYY describes them.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use scantailor_imageproc::{GrayImage, RgbImage};

use crate::io::Dpi;

/// The file of a FineReader project with the order of its pages.
pub const BATCH_FILE: &str = "_FRBatch.pac";

const IMAGE_DIR: &str = "Image";
const GRAY: &str = "grayComponent.frdat";
const CB: &str = "cbComponent.frdat";
const CR: &str = "crComponent.frdat";
const BW: &str = "bwPage.frdat";
const PARAMETERS: &str = "parameters.frdat";

/// Whether `path` is the batch file of a project, by its name.
pub fn is_batch_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(BATCH_FILE))
}

/// The folder of the FineReader project that `path` names: the folder itself or its batch file.
pub fn project_dir(path: &Path) -> Option<PathBuf> {
    let dir = if path.is_dir() {
        path
    } else if is_batch_file(path) {
        path.parent()?
    } else {
        return None;
    };
    dir.join(BATCH_FILE).is_file().then(|| dir.to_path_buf())
}

/// The folder of the FineReader project that `path` is part of: the project ([`project_dir`]) or
/// one of its pages.
pub fn project_of(path: &Path) -> Option<PathBuf> {
    project_dir(path).or_else(|| {
        let parent = path.parent()?;
        (page_id(path).is_some() && is_page(path))
            .then(|| project_dir(parent))
            .flatten()
    })
}

/// Whether `path` is the folder of a page of a FineReader project: it has an image.
pub fn is_page(path: &Path) -> bool {
    let img = path.join(IMAGE_DIR);
    img.join(GRAY).is_file() || img.join(BW).is_file()
}

/// The id of a page folder in the batch file: its number less one.
fn page_id(dir: &Path) -> Option<u32> {
    let name = dir.file_name()?.to_str()?;
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    name.parse::<u32>().ok()?.checked_sub(1)
}

/// The page folders of the project in `dir`, by id.
fn page_folders(dir: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let mut pages: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .with_context(|| format!("cannot read {}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| Some((page_id(&p)?, p)))
        .filter(|(_, p)| is_page(p))
        .collect();
    pages.sort_by_key(|(id, _)| *id);
    Ok(pages)
}

/// The order of the pages `ids` from the batch file: the ids in the order of the document.
///
/// The file holds the number of pages, then for each page its id and its position from 1, in
/// the order of a hash table, all 32-bit little endian. Where the rest of the file has it varies
/// with the version and the project, so the table is the first run of bytes of that form with
/// exactly the pages of the folder; or, failing that, the first with all of them and others,
/// pages whose folders are gone or have no image.
fn order_from_batch(batch: &[u8], ids: &[u32]) -> Option<Vec<u32>> {
    if ids.is_empty() {
        return Some(Vec::new());
    }
    let wanted: HashSet<u32> = ids.iter().copied().collect();
    let at = |o: usize| u32::from_le_bytes([batch[o], batch[o + 1], batch[o + 2], batch[o + 3]]);
    // The ids by position of the table of `n` pages at `off`, if it is one with all of `ids`.
    let table = |off: usize, n: usize| -> Option<Vec<u32>> {
        let mut by_position = vec![None; n];
        let mut seen = HashSet::with_capacity(n);
        let mut others = 0;
        for k in 0..n {
            let id = at(off + 4 + 8 * k);
            let position = at(off + 8 + 8 * k) as usize;
            if !(1..=n).contains(&position) || by_position[position - 1].is_some() {
                return None;
            }
            if !seen.insert(id) {
                return None;
            }
            if !wanted.contains(&id) {
                others += 1;
                if others > n - wanted.len() {
                    return None;
                }
            }
            by_position[position - 1] = Some(id);
        }
        Some(
            by_position
                .into_iter()
                .flatten()
                .filter(|id| wanted.contains(id))
                .collect(),
        )
    };
    let fits = |off: usize, n: usize| off + 4 + 8 * n <= batch.len();
    let offsets = 0..batch.len().saturating_sub(3);
    offsets
        .clone()
        .filter(|&off| at(off) as usize == ids.len() && fits(off, ids.len()))
        .find_map(|off| table(off, ids.len()))
        .or_else(|| {
            offsets
                .map(|off| (off, at(off) as usize))
                .filter(|&(off, n)| n > ids.len() && fits(off, n))
                .find_map(|(off, n)| table(off, n))
        })
}

/// The page folders of `dir`, a project folder, in the order of the document. When the batch
/// file has no order for these pages, they are in the order of their folders.
pub fn pages(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut folders = page_folders(dir)?;
    let batch = dir.join(BATCH_FILE);
    let batch =
        std::fs::read(&batch).with_context(|| format!("cannot read {}", batch.display()))?;
    let ids: Vec<u32> = folders.iter().map(|(id, _)| *id).collect();
    match order_from_batch(&batch, &ids) {
        Some(order) => {
            let position: HashMap<u32, usize> =
                order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
            folders.sort_by_key(|(id, _)| position[id]);
        }
        None => log::warn!(
            "{}: the order of the pages is not in {BATCH_FILE}; they are in the order of their \
             folders",
            dir.display()
        ),
    }
    Ok(folders.into_iter().map(|(_, p)| p).collect())
}

/// The numbers of the pages among `paths` in their FineReader projects (their positions from 1),
/// `None` for the paths that are not such pages. Each project is read once.
pub fn page_numbers(paths: &[PathBuf]) -> Vec<Option<usize>> {
    let mut projects: HashMap<PathBuf, HashMap<PathBuf, usize>> = HashMap::new();
    paths
        .iter()
        .map(|p| {
            let dir = p.parent().filter(|d| d.join(BATCH_FILE).is_file())?;
            if !is_page(p) {
                return None;
            }
            let numbers = projects.entry(dir.to_path_buf()).or_insert_with(|| {
                pages(dir)
                    .map(|v| v.into_iter().enumerate().map(|(i, p)| (p, i + 1)).collect())
                    .unwrap_or_default()
            });
            numbers.get(p).copied()
        })
        .collect()
}

/// The size and the latest modification of the image files of the page in `dir`: they change
/// when FineReader writes the image again.
pub fn signature(dir: &Path) -> Option<(u64, Option<SystemTime>)> {
    let mut len = 0;
    let mut time: Option<SystemTime> = None;
    for e in std::fs::read_dir(dir.join(IMAGE_DIR)).ok()?.flatten() {
        let Ok(m) = e.metadata() else { continue };
        len += m.len();
        if let Ok(t) = m.modified() {
            time = Some(time.map_or(t, |old| old.max(t)));
        }
    }
    Some((len, time))
}

/// The image of a page.
pub struct PageImage {
    pub gray: GrayImage,
    pub color: Option<RgbImage>,
    /// The resolution that FineReader records for the image.
    pub dpi: Option<Dpi>,
}

/// Loads the image of the page in `dir`.
pub fn load_page(dir: &Path) -> Result<PageImage> {
    let img = dir.join(IMAGE_DIR);
    let (gray, color) = if img.join(GRAY).is_file() {
        let y = decode_gray(&img.join(GRAY))?;
        let color = if img.join(CB).is_file() && img.join(CR).is_file() {
            let cb = decode_gray(&img.join(CB))?;
            let cr = decode_gray(&img.join(CR))?;
            Some(ycbcr_to_rgb(&y, &cb, &cr)?)
        } else {
            None
        };
        match color {
            Some(rgb) if !rgb.is_grayscale() => (rgb.to_gray(), Some(rgb)),
            _ => (y, None),
        }
    } else if img.join(BW).is_file() {
        (decode_gray(&img.join(BW))?, None)
    } else {
        bail!("{} has no image of the page", img.display());
    };
    let dpi = parameters(&img.join(PARAMETERS))
        .filter(|(size, _)| *size == gray.size())
        .map(|(_, dpi)| dpi);
    Ok(PageImage { gray, color, dpi })
}

/// A component (BMP or TIFF, whatever its extension) as gray levels, with its palette or its
/// photometric interpretation applied.
fn decode_gray(path: &Path) -> Result<GrayImage> {
    let file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut reader = image::ImageReader::new(BufReader::new(file)).with_guessed_format()?;
    reader.no_limits();
    let img = reader
        .decode()
        .with_context(|| format!("cannot decode {}", path.display()))?;
    let g = img.into_luma8();
    let (w, h) = g.dimensions();
    Ok(GrayImage::from_raw(w, h, g.into_raw()))
}

/// The size and the resolution in `parameters.frdat`: after a byte and a 32-bit value, the
/// width, the height and the horizontal and vertical resolutions, 32-bit little endian.
fn parameters(path: &Path) -> Option<((u32, u32), Dpi)> {
    let b = std::fs::read(path).ok()?;
    let at = |o: usize| Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?));
    let dpi = Dpi::new(at(13)?, at(17)?);
    dpi.is_plausible().then_some(((at(5)?, at(9)?), dpi))
}

/// The color image from the luminance and the chrominance (half the size, or any size: it is
/// scaled to the luminance), with the conversion of JPEG (ITU-R BT.601, full range). The stored
/// chrominance is inverted: a gray level `v` is the value `255 - v`.
fn ycbcr_to_rgb(y: &GrayImage, cb: &GrayImage, cr: &GrayImage) -> Result<RgbImage> {
    if cb.size() != cr.size() || cb.width() == 0 || cb.height() == 0 {
        bail!(
            "the chrominance components differ in size: {:?} and {:?}",
            cb.size(),
            cr.size()
        );
    }
    let (w, h) = y.size();
    // Bilinear interpolation, the centers of the pixels aligned; weights out of 256.
    let taps = |n: u32, m: u32| -> Vec<(usize, usize, i32)> {
        (0..n)
            .map(|i| {
                let c = ((i as f64 + 0.5) * m as f64 / n as f64 - 0.5).clamp(0.0, (m - 1) as f64);
                let i0 = c.floor() as usize;
                let i1 = (i0 + 1).min(m as usize - 1);
                (i0, i1, ((c - i0 as f64) * 256.0).round() as i32)
            })
            .collect()
    };
    let xs = taps(w, cb.width());
    let ys = taps(h, cb.height());
    let mut data = vec![0u8; w as usize * h as usize * 3];
    data.par_chunks_mut(w as usize * 3)
        .enumerate()
        .for_each(|(row, out)| {
            let (y0, y1, fy) = ys[row];
            let (cb0, cb1) = (cb.row(y0 as u32), cb.row(y1 as u32));
            let (cr0, cr1) = (cr.row(y0 as u32), cr.row(y1 as u32));
            let lum = y.row(row as u32);
            let sample = |a: &[u8], b: &[u8], x0: usize, x1: usize, fx: i32| -> i32 {
                let top = a[x0] as i32 * (256 - fx) + a[x1] as i32 * fx;
                let bottom = b[x0] as i32 * (256 - fx) + b[x1] as i32 * fx;
                (top * (256 - fy) + bottom * fy + (1 << 15)) >> 16
            };
            for (x, px) in out.as_chunks_mut::<3>().0.iter_mut().enumerate() {
                let (x0, x1, fx) = xs[x];
                // 255 - v - 128.
                let u = 127 - sample(cb0, cb1, x0, x1, fx);
                let v = 127 - sample(cr0, cr1, x0, x1, fx);
                let l = lum[x] as i32;
                // 1.402, 0.344136, 0.714136 and 1.772 out of 65536.
                let r = l + ((91881 * v + (1 << 15)) >> 16);
                let g = l - ((22554 * u + 46802 * v + (1 << 15)) >> 16);
                let b = l + ((116130 * u + (1 << 15)) >> 16);
                px[0] = r.clamp(0, 255) as u8;
                px[1] = g.clamp(0, 255) as u8;
                px[2] = b.clamp(0, 255) as u8;
            }
        });
    Ok(RgbImage::from_raw(w, h, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::{OutputFormat, OutputImage, TiffCompression, collect_inputs, save_image};
    use crate::params::ProcessingOptions;
    use crate::project::Project;
    use scantailor_imageproc::BinaryImage;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let p = std::env::temp_dir().join(format!("st-fr-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            TempDir(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// An 8-bit BMP as FineReader 12 writes its components: top-down rows, a palette where
    /// index `i` is the gray `255 - i`. `levels` are the gray levels shown.
    fn bmp(w: u32, h: u32, levels: &[u8]) -> Vec<u8> {
        let stride = (w as usize).div_ceil(4) * 4;
        let offset = 14 + 40 + 1024;
        let size = offset + stride * h as usize;
        let mut b = Vec::with_capacity(size);
        b.extend_from_slice(b"BM");
        b.extend_from_slice(&(size as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(offset as u32).to_le_bytes());
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&(w as i32).to_le_bytes());
        b.extend_from_slice(&(-(h as i32)).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&((stride * h as usize) as u32).to_le_bytes());
        b.extend_from_slice(&11811u32.to_le_bytes());
        b.extend_from_slice(&11811u32.to_le_bytes());
        b.extend_from_slice(&256u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for i in 0..=255u8 {
            let v = 255 - i;
            b.extend_from_slice(&[v, v, v, 0]);
        }
        for row in levels.chunks(w as usize) {
            b.extend(row.iter().map(|v| 255 - v));
            b.resize(b.len() + stride - w as usize, 0);
        }
        b
    }

    fn parameters_file(w: u32, h: u32, dpi: u32) -> Vec<u8> {
        let mut b = vec![3, 0x1e, 0, 0, 0];
        for v in [w, h, dpi, dpi, 1, 0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b
    }

    fn tiff(path: &Path, img: OutputImage, dpi: u32) {
        save_image(
            &img,
            path,
            OutputFormat::Tiff,
            Dpi::square(dpi),
            TiffCompression::Deflate,
        )
        .unwrap();
    }

    /// A batch file with the table of the pages `(id, position)` among other bytes, after a
    /// run that looks like the start of one.
    fn batch(table: &[(u32, u32)]) -> Vec<u8> {
        let mut b = b"FR5BU".to_vec();
        b.extend_from_slice(&[0x11; 7]);
        // A count of 3, then a pair that is not a page.
        for v in [3u32, 99, 1, 2] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&(table.len() as u32).to_le_bytes());
        for (id, position) in table {
            b.extend_from_slice(&id.to_le_bytes());
            b.extend_from_slice(&position.to_le_bytes());
        }
        b.extend_from_slice(&[0x22; 9]);
        b
    }

    /// A project of three pages, added in the order gray (version 12), color (version 14),
    /// bilevel, and ordered bilevel, gray, color.
    fn project(dir: &Path) {
        let page = |n: &str| {
            let p = dir.join(n).join(IMAGE_DIR);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let gray = page("0001");
        let levels: Vec<u8> = (0..15).map(|i| i * 17).collect();
        std::fs::write(gray.join(GRAY), bmp(5, 3, &levels)).unwrap();
        std::fs::write(gray.join(PARAMETERS), parameters_file(5, 3, 300)).unwrap();

        // Pure red, (255, 0, 0): Y 76, Cb 85, Cr 255 in JPEG's YCbCr, stored inverted.
        let color = page("0002");
        tiff(
            &color.join(GRAY),
            OutputImage::Gray(GrayImage::filled(6, 4, 76)),
            600,
        );
        tiff(
            &color.join(CB),
            OutputImage::Gray(GrayImage::filled(3, 2, 255 - 85)),
            300,
        );
        tiff(
            &color.join(CR),
            OutputImage::Gray(GrayImage::filled(3, 2, 0)),
            300,
        );
        std::fs::write(color.join(PARAMETERS), parameters_file(6, 4, 600)).unwrap();

        let bw = page("0003");
        let mut b = BinaryImage::new(8, 2);
        b.set(1, 1, true);
        tiff(&bw.join(BW), OutputImage::Bilevel(b), 400);
        std::fs::write(bw.join(PARAMETERS), parameters_file(8, 2, 400)).unwrap();

        // A folder that is not a page.
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::write(dir.join(BATCH_FILE), batch(&[(1, 3), (2, 1), (0, 2)])).unwrap();
    }

    #[test]
    fn pages_are_in_the_order_of_the_document() {
        let t = TempDir::new("order");
        project(&t.0);
        let names = |v: Vec<PathBuf>| -> Vec<String> {
            v.iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        let inputs = |paths: &[PathBuf]| -> Vec<PathBuf> {
            let inputs = collect_inputs(paths).unwrap();
            assert!(inputs.iter().all(|i| i.page.is_none()));
            inputs.into_iter().map(|i| i.path).collect()
        };
        let expected = ["0003", "0001", "0002"];
        assert_eq!(names(pages(&t.0).unwrap()), expected);
        assert_eq!(names(inputs(std::slice::from_ref(&t.0))), expected);
        assert_eq!(names(inputs(&[t.0.join(BATCH_FILE)])), expected);
        assert_eq!(names(inputs(&[t.0.join("0002")])), ["0002"]);
        assert_eq!(project_of(&t.0.join("0002")), Some(t.0.clone()));
        assert_eq!(project_of(&t.0.join("data")), None);

        // The images are named by their numbers in the document.
        let inputs = collect_inputs(std::slice::from_ref(&t.0)).unwrap();
        let p = Project::new(&inputs, &t.0.join("out"), ProcessingOptions::default());
        let named: Vec<_> = p.images.iter().map(|i| i.file_name()).collect();
        assert_eq!(named, ["0001", "0002", "0003"]);
        assert_eq!(
            p.output_files().path(crate::project::PageId {
                image: 1,
                sub: crate::stages::split::SubPage::Single
            }),
            t.0.join("out").join("0002.tif")
        );
        // Saved as version 3, with the labels.
        let file = t.0.join("book.json");
        p.save(&file).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("\"version\": 3"), "{text}");
        assert!(text.contains("\"label\": \"0001\""), "{text}");
        let q = Project::load(&file).unwrap();
        assert_eq!(q.images, p.images);
        // A ScanTailor project cannot be loaded from it.
        let e = Project::load(&t.0.join(BATCH_FILE)).unwrap_err();
        assert!(format!("{e:#}").contains("FineReader"), "{e:#}");

        // A table with a page that is gone.
        std::fs::write(
            t.0.join(BATCH_FILE),
            batch(&[(1, 3), (2, 1), (7, 2), (0, 4)]),
        )
        .unwrap();
        assert_eq!(names(pages(&t.0).unwrap()), ["0003", "0002", "0001"]);

        // Without the table, the pages are in the order of their folders.
        std::fs::write(t.0.join(BATCH_FILE), b"FR5BL").unwrap();
        assert_eq!(names(pages(&t.0).unwrap()), ["0001", "0002", "0003"]);
    }

    #[test]
    fn page_images_are_decoded() {
        let t = TempDir::new("decode");
        project(&t.0);
        let gray = crate::io::load_image(&t.0.join("0001")).unwrap();
        let levels: Vec<u8> = (0..15).map(|i| i * 17).collect();
        assert_eq!(gray.gray.data(), &levels[..]);
        assert!(gray.color.is_none());
        assert_eq!(gray.dpi_from_file, Some(Dpi::square(300)));

        let color = crate::io::load_image(&t.0.join("0002")).unwrap();
        let rgb = color.color.expect("a color page");
        assert_eq!(rgb.size(), (6, 4));
        for p in rgb.data().as_chunks::<3>().0 {
            assert!(p[0] >= 253 && p[1] <= 2 && p[2] <= 2, "{p:?}");
        }
        assert_eq!(color.gray, rgb.to_gray());
        assert_eq!(color.dpi_from_file, Some(Dpi::square(600)));

        let bw = crate::io::load_image(&t.0.join("0003")).unwrap();
        assert_eq!(bw.gray.size(), (8, 2));
        assert_eq!(bw.gray.get(1, 1), 0);
        assert!(bw.gray.data().iter().filter(|&&v| v == 255).count() == 15);
        assert_eq!(bw.dpi_from_file, Some(Dpi::square(400)));

        assert!(signature(&t.0.join("0002")).is_some_and(|(len, _)| len > 0));
    }
}

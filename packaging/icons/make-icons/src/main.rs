//! Renders the application icon, `packaging/icons/scantailor-rust.svg`, into the files that the
//! programs and the packages use, next to the SVG. `scantailor-rust-small.svg`, the same icon
//! drawn for the pixels of 16 px, gives the images of 16 to 24 px of Windows and Linux.
//!
//! - `scantailor-rust.ico`: Windows (`scantailor-gui.exe` and the installer), 16 to 256 px;
//! - `scantailor-rust.icns`: macOS (the application bundle), 16 to 1024 px;
//! - `png/scantailor-rust-<size>.png`: 16 to 512 px, of which `scantailor-gui` shows one as the
//!   icon of its window; `png/scantailor-rust-macos-512.png` is the one it shows on macOS.
//!
//! Run it after changing the SVG, and commit what it writes:
//!
//! ```text
//! cargo run --release --manifest-path packaging/icons/make-icons/Cargo.toml
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;

/// The sizes in the Windows icon: those of the scales of Windows (100 % to 250 %) and the large
/// icon of Explorer.
const ICO_SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];

/// The images of the macOS icon: their type and size.
const ICNS_IMAGES: [(&[u8; 4], u32); 10] = [
    (b"icp4", 16),
    (b"ic11", 32), // 16 pt at 2x
    (b"icp5", 32),
    (b"ic12", 64), // 32 pt at 2x
    (b"ic07", 128),
    (b"ic13", 256), // 128 pt at 2x
    (b"ic08", 256),
    (b"ic14", 512), // 256 pt at 2x
    (b"ic09", 512),
    (b"ic10", 1024), // 512 pt at 2x
];

const PNG_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

/// The size of the SVG and of its tile, in its units.
const SVG_SIZE: f32 = 256.0;
const SVG_TILE: f32 = 240.0;

/// The largest size made from the small SVG.
const SMALL_MAX: u32 = 24;

/// The part of the canvas that the tile of a macOS icon takes: 824 of 1024 px in Apple's grid.
const MACOS_TILE: f32 = 824.0 / 1024.0;

fn main() -> Result<()> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let tree = load(&dir.join("scantailor-rust.svg"), SVG_SIZE)?;
    let small = load(&dir.join("scantailor-rust-small.svg"), 16.0)?;

    // Windows, Linux: the tile fills the image. macOS: it has the margins of the other icons
    // (and no image small enough for the small SVG).
    let full = |size| render(if size <= SMALL_MAX { &small } else { &tree }, size, 1.0);
    let macos = |size| render(&tree, size, MACOS_TILE * SVG_SIZE / SVG_TILE);

    let ico = ico(&ICO_SIZES.map(|size| (size, full(size))))?;
    write(&dir.join("scantailor-rust.ico"), &ico)?;

    let icns = icns(&ICNS_IMAGES.map(|(kind, size)| (kind, macos(size))))?;
    write(&dir.join("scantailor-rust.icns"), &icns)?;

    let png_dir = dir.join("png");
    fs::create_dir_all(&png_dir)?;
    for size in PNG_SIZES {
        let name = format!("scantailor-rust-{size}.png");
        write(&png_dir.join(name), &png(size, &full(size))?)?;
    }
    write(
        &png_dir.join("scantailor-rust-macos-512.png"),
        &png(512, &macos(512))?,
    )?;
    Ok(())
}

/// Reads an SVG of `size` units square.
fn load(path: &Path, size: f32) -> Result<usvg::Tree> {
    let svg = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let tree = usvg::Tree::from_data(&svg, &usvg::Options::default())
        .with_context(|| format!("parsing {}", path.display()))?;
    anyhow::ensure!(
        tree.size().width() == size && tree.size().height() == size,
        "{} must be {size} units square",
        path.display()
    );
    Ok(tree)
}

/// Renders the SVG in a square of `size` px, scaled to `scale` of it and centered; returns the
/// pixels in RGBA, not premultiplied.
fn render(tree: &usvg::Tree, size: u32, scale: f32) -> Vec<u8> {
    let mut pixmap = Pixmap::new(size, size).expect("an icon size is never 0");
    let s = size as f32 * scale / tree.size().width();
    let offset = size as f32 * (1.0 - scale) / 2.0;
    resvg::render(
        tree,
        Transform::from_row(s, 0.0, 0.0, s, offset, offset),
        &mut pixmap.as_mut(),
    );
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

fn png(size: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, size, size);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::High);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()?;
    Ok(out)
}

/// A Windows icon: the 256 px image in PNG, the smaller ones as bitmaps, which every program
/// that reads icons understands.
fn ico(images: &[(u32, Vec<u8>)]) -> Result<Vec<u8>> {
    let data: Vec<Vec<u8>> = images
        .iter()
        .map(|(size, rgba)| {
            if *size >= 256 {
                png(*size, rgba)
            } else {
                Ok(dib(*size, rgba))
            }
        })
        .collect::<Result<_>>()?;

    let mut out = Vec::new();
    // ICONDIR: reserved, type 1 (icon), count.
    out.extend(0u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend((images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for ((size, _), data) in images.iter().zip(&data) {
        // ICONDIRENTRY: width and height (0 for 256), colors, reserved, planes, bits per
        // pixel, size and offset of the image.
        let side = if *size >= 256 { 0 } else { *size as u8 };
        out.extend([side, side, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
        offset += data.len();
    }
    for data in data {
        out.extend(data);
    }
    Ok(out)
}

/// An image of a Windows icon as a bitmap: a BITMAPINFOHEADER, the pixels in BGRA from the
/// bottom row up, then the 1-bit mask of the transparent pixels.
fn dib(size: u32, rgba: &[u8]) -> Vec<u8> {
    let side = size as usize;
    let mask_stride = side.div_ceil(32) * 4;
    let image_size = side * side * 4 + mask_stride * side;
    let mut out = Vec::with_capacity(40 + image_size);
    out.extend(40u32.to_le_bytes());
    out.extend((size as i32).to_le_bytes());
    out.extend((2 * size as i32).to_le_bytes()); // the pixels and the mask
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // BI_RGB
    out.extend((image_size as u32).to_le_bytes());
    out.extend([0u8; 16]); // resolution and colors
    for row in rgba.chunks_exact(side * 4).rev() {
        for p in row.as_chunks::<4>().0 {
            out.extend([p[2], p[1], p[0], p[3]]);
        }
    }
    for row in rgba.chunks_exact(side * 4).rev() {
        let mut mask = vec![0u8; mask_stride];
        for (x, p) in row.as_chunks::<4>().0.iter().enumerate() {
            if p[3] == 0 {
                mask[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend(mask);
    }
    out
}

/// A macOS icon: its images in PNG, each in an element of its type.
fn icns(images: &[(&[u8; 4], Vec<u8>)]) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    for (kind, rgba) in images {
        let size = ((rgba.len() / 4) as f64).sqrt() as u32;
        let data = png(size, rgba)?;
        body.extend(*kind);
        body.extend((8 + data.len() as u32).to_be_bytes());
        body.extend(data);
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend(b"icns");
    out.extend((8 + body.len() as u32).to_be_bytes());
    out.extend(body);
    Ok(out)
}

fn write(path: &Path, data: &[u8]) -> Result<()> {
    fs::write(path, data).with_context(|| format!("writing {}", path.display()))?;
    println!("{} ({} bytes)", path.display(), data.len());
    Ok(())
}

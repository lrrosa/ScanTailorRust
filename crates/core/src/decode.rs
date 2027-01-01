//! The pixels of image files. Every image goes through here, those of folders, archives and
//! FineReader projects and the pages written, when they are read for a PDF: its size is checked
//! before it is decoded ([`crate::memory`]), and what is transparent in it is on white paper.

use std::io::{BufRead, Seek};
use std::path::Path;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use scantailor_imageproc::{GrayImage, RgbImage};

use crate::memory;
use crate::tiff_in::TiffFile;

/// The pixels of an image, 8 bits per channel.
#[derive(Debug)]
pub enum Pixels {
    Gray(GrayImage),
    /// The colors may all be gray.
    Rgb(RgbImage),
}

impl Pixels {
    pub(crate) fn size(&self) -> (u32, u32) {
        match self {
            Pixels::Gray(g) => g.size(),
            Pixels::Rgb(c) => c.size(),
        }
    }

    /// The gray version of the image, and its colors if it has any.
    pub(crate) fn split(self) -> (GrayImage, Option<RgbImage>) {
        match self {
            Pixels::Gray(g) => (g, None),
            Pixels::Rgb(c) if c.is_grayscale() => (c.to_gray(), None),
            Pixels::Rgb(c) => (c.to_gray(), Some(c)),
        }
    }
}

const CANNOT_DECODE: &str = "cannot decode the image";

/// Decodes an image file (the first page of a TIFF): its format is that of its first bytes, or
/// else that of the extension of `name` (a TGA has no mark of its own).
pub(crate) fn decode<R: BufRead + Seek>(mut file: R, name: &Path) -> Result<Pixels> {
    let mut magic = [0u8; 4];
    let is_tiff = file.read_exact(&mut magic).is_ok() && crate::tiff_in::is_tiff(&magic);
    file.rewind()?;
    if is_tiff {
        return TiffFile::new(file)?.first_page()?.decode();
    }
    let mut reader = ImageReader::new(file);
    if let Ok(format) = ImageFormat::from_path(name) {
        reader.set_format(format);
    }
    let mut reader = reader.with_guessed_format()?;
    // The decoders refuse images above 512 MiB by default, and scans can be larger: an A3 page
    // in color at 1200 DPI takes 835 MB. Universal lifts Qt 6's allocation limit the same way.
    let mut limits = image::Limits::no_limits();
    limits.max_alloc = Some(memory::MAX_IMAGE_BYTES);
    reader.limits(limits);
    decode_with(reader.into_decoder().context(CANNOT_DECODE)?, false)
}

/// Decodes the image of a decoder. `premultiplied`: its colors are already multiplied by its
/// opacity.
pub(crate) fn decode_with(decoder: impl ImageDecoder, premultiplied: bool) -> Result<Pixels> {
    let (width, height) = decoder.dimensions();
    let color = decoder.color_type();
    // The pixels as they are decoded, and 8-bit copies of them: gray, or gray and colors.
    let bytes = u64::from(color.bytes_per_pixel());
    let copies = if color.has_color() { 4 } else { 1 };
    memory::check_image(width.into(), height.into(), bytes, bytes + copies)?;
    let image = DynamicImage::from_decoder(decoder).context(CANNOT_DECODE)?;
    Ok(match image {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLuma16(_) => {
            gray(width, height, image.into_luma8().into_raw())
        }
        DynamicImage::ImageLumaA8(_) | DynamicImage::ImageLumaA16(_) => {
            let data = image.into_luma_alpha8().into_raw();
            gray(width, height, on_paper::<2>(data, premultiplied))
        }
        DynamicImage::ImageRgba8(_)
        | DynamicImage::ImageRgba16(_)
        | DynamicImage::ImageRgba32F(_) => {
            let data = image.into_rgba8().into_raw();
            rgb(width, height, on_paper::<4>(data, premultiplied))
        }
        _ => rgb(width, height, image.into_rgb8().into_raw()),
    })
}

pub(crate) fn gray(width: u32, height: u32, data: Vec<u8>) -> Pixels {
    Pixels::Gray(GrayImage::from_raw(width, height, data))
}

pub(crate) fn rgb(width: u32, height: u32, data: Vec<u8>) -> Pixels {
    Pixels::Rgb(RgbImage::from_raw(width, height, data))
}

/// The colors of pixels of `N` channels, the last their opacity, on white paper. Without it, a
/// drawing on a transparent background would be on black, the color such pixels usually have.
///
/// An image with no opacity anywhere is not an invisible one: its writer left the channel unused
/// (the fourth byte of the pixels of Windows).
pub(crate) fn on_paper<const N: usize>(mut data: Vec<u8>, premultiplied: bool) -> Vec<u8> {
    let opacity = |px: &[u8; N]| px[N - 1];
    let unused = data.as_chunks::<N>().0.iter().all(|px| opacity(px) == 0);
    let pixels = data.len() / N;
    for i in 0..pixels {
        let from = i * N;
        let a = if unused {
            255
        } else {
            data[from + N - 1] as u32
        };
        for c in 0..N - 1 {
            let v = data[from + c] as u32;
            let v = if premultiplied {
                v
            } else {
                (v * a + 127) / 255
            };
            data[i * (N - 1) + c] = (v + 255 - a).min(255) as u8;
        }
    }
    data.truncate(pixels * (N - 1));
    data
}

/// The color of a luminance `y` (0 to 255) and the chrominances `cb` and `cr` less 128, with the
/// conversion of JPEG (ITU-R BT.601, full range).
#[inline]
pub(crate) fn from_ycbcr(y: i32, cb: i32, cr: i32) -> [u8; 3] {
    // 1.402, 0.344136, 0.714136 and 1.772 out of 65536.
    let r = y + ((91881 * cr + (1 << 15)) >> 16);
    let g = y - ((22554 * cb + 46802 * cr + (1 << 15)) >> 16);
    let b = y + ((116130 * cb + (1 << 15)) >> 16);
    [r, g, b].map(|v| v.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageBuffer, Pixel};

    use super::*;

    /// The pixels of a PNG file of `data`, an image 3 pixels wide.
    fn png<P>(data: Vec<P::Subpixel>) -> Pixels
    where
        P: Pixel + image::PixelWithColorType,
        [P::Subpixel]: image::EncodableLayout,
        ImageBuffer<P, Vec<P::Subpixel>>: Into<DynamicImage>,
    {
        let height = data.len() as u32 / 3 / P::CHANNEL_COUNT as u32;
        let img = ImageBuffer::<P, _>::from_raw(3, height, data).unwrap();
        let mut file = Cursor::new(Vec::new());
        img.write_to(&mut file, ImageFormat::Png).unwrap();
        decode(Cursor::new(file.into_inner()), Path::new("a.png")).unwrap()
    }

    fn samples(pixels: Pixels) -> (usize, Vec<u8>) {
        match pixels {
            Pixels::Gray(g) => (1, g.into_raw()),
            Pixels::Rgb(c) => (3, c.into_raw()),
        }
    }

    /// Black ink on a transparent background, whose pixels are black too, is black on white.
    #[test]
    fn what_is_transparent_is_on_white_paper() {
        let ink = [0, 0, 0, 255];
        let nothing = [0, 0, 0, 0];
        let half = [200, 100, 0, 128];
        let image = png::<image::Rgba<u8>>([ink, nothing, half].concat());
        let expected = vec![0, 0, 0, 255, 255, 255, 227, 177, 127];
        assert_eq!(samples(image), (3, expected.clone()));
        let of_16 = |v: &[u8]| v.iter().map(|&v| v as u16 * 257).collect::<Vec<_>>();
        let image = png::<image::Rgba<u16>>(of_16(&[ink, nothing, half].concat()));
        assert_eq!(samples(image), (3, expected));
        let gray = [0, 255, 0, 0, 100, 128];
        assert_eq!(
            samples(png::<image::LumaA<u8>>(gray.to_vec())),
            (1, vec![0, 255, 177])
        );
        assert_eq!(
            samples(png::<image::LumaA<u16>>(of_16(&gray))),
            (1, vec![0, 255, 177])
        );
    }

    /// Images without transparency are as they are, and a channel that is 0 all over is not one.
    #[test]
    fn opaque_images_do_not_change() {
        let colors = [10, 20, 30, 200, 100, 0, 255, 254, 253];
        assert_eq!(
            samples(png::<image::Rgb<u8>>(colors.to_vec())),
            (3, colors.to_vec())
        );
        for opacity in [255, 0] {
            let data = colors
                .chunks(3)
                .flat_map(|c| [c[0], c[1], c[2], opacity])
                .collect();
            assert_eq!(samples(png::<image::Rgba<u8>>(data)), (3, colors.to_vec()));
        }
        let gray = vec![0, 128 * 257, 65_535];
        assert_eq!(
            samples(png::<image::Luma<u16>>(gray)),
            (1, vec![0, 128, 255])
        );
        // Colors already multiplied by their opacity.
        let ink = vec![50, 25, 0, 128, 0, 0, 0, 0];
        assert_eq!(on_paper::<4>(ink, true), [177, 152, 127, 255, 255, 255]);
    }

    /// A BMP of 58 bytes that asks for 92 GB (its height is negative: its rows go down, and the
    /// decoder has no limit for them), and files that are no image: an error, and not the end of
    /// the program.
    #[test]
    fn images_too_large_for_their_file() {
        let mut bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        for v in [203, -151_584_919, 24 << 16 | 1, 0, 0, 0, 0, 0, 0] {
            bmp.extend(i32::to_le_bytes(v));
        }
        bmp.extend([1, 2, 3, 0]);
        let error = |file: Vec<u8>, name: &str| {
            let e = decode(Cursor::new(file), Path::new(name)).unwrap_err();
            format!("{e:#}")
        };
        let e = error(bmp, "a.bmp");
        assert!(
            e.contains("203x151584919 pixels is too large (92.3 GB)"),
            "{e}"
        );
        assert!(error(b"hello".to_vec(), "a.txt").contains("cannot decode the image"));
        assert!(!error(Vec::new(), "a.png").is_empty());
    }

    /// A TGA has no mark at its start: its name says what it is, and what a file with a mark is
    /// comes from the mark.
    #[test]
    fn the_name_tells_the_format_when_the_file_does_not() {
        let mut tga = Cursor::new(Vec::new());
        let img = image::GrayImage::from_raw(2, 2, vec![1, 2, 3, 4]).unwrap();
        img.write_to(&mut tga, ImageFormat::Tga).unwrap();
        let tga = tga.into_inner();
        let named = |name: &str| decode(Cursor::new(tga.clone()), Path::new(name));
        assert_eq!(samples(named("Page 1.TGA").unwrap()), (1, vec![1, 2, 3, 4]));
        assert!(named("page").is_err());
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, ImageFormat::Png).unwrap();
        let png = decode(Cursor::new(png.into_inner()), Path::new("a.jpg")).unwrap();
        assert_eq!(samples(png), (1, vec![1, 2, 3, 4]));
    }
}

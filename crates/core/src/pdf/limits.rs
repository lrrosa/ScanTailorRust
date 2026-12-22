//! The memory that the images of a PDF take. The decoders of `hayro` ask for it before they look
//! at the data, from what the file says the size of the image is, and a damaged file may say
//! anything: the size is checked before they start ([`crate::memory`]).

use anyhow::Result;
use hayro::hayro_syntax::object::dict::keys::*;
use hayro::hayro_syntax::object::{Dict, Name, Object, Stream};

use crate::memory;

/// Checks that there is memory to decode an image and its mask.
pub(super) fn check_image(image: &Stream<'_>) -> Result<()> {
    check_pixels(image)?;
    for key in [SMASK, MASK] {
        // A mask may also be a range of colors.
        if let Some(mask) = image.dict().get::<Stream<'_>>(key) {
            check_pixels(&mask)?;
        }
    }
    Ok(())
}

fn check_pixels(image: &Stream<'_>) -> Result<()> {
    let dict = image.dict();
    let side = |short: &[u8], long: &[u8]| -> u64 {
        let side = dict.get::<u32>(short).or_else(|| dict.get::<u32>(long));
        side.unwrap_or(0).into()
    };
    let (width, height) = (side(W, WIDTH), side(H, HEIGHT));
    let colors = Colors::of(dict);
    // The samples decoded, a copy of them with the range of the image (`Decode`), and the
    // pixels, gray or in color, of 8 bits each.
    let working = 2 * colors.stored + colors.shown;
    memory::check_image(width, height, colors.stored.max(colors.shown), working)?;

    // What is decoded has the size that the data gives, whatever that of the image is.
    for (i, filter) in filters(dict).iter().enumerate() {
        match &filter[..] {
            b"CCITTFaxDecode" | b"CCF" => {
                let columns = params(dict, i).and_then(|p| p.get::<u32>(COLUMNS));
                memory::check_image(columns.unwrap_or(1728).into(), height, 1, 3)?;
            }
            b"JBIG2Decode" if i == 0 => {
                if let Some((w, h)) = jbig2_size(&image.raw_data()) {
                    // The height of a page received in stripes comes with the last one.
                    let h = if h == u32::MAX { height } else { h.into() };
                    memory::check_image(w.into(), h, 1, 3)?;
                }
            }
            b"JPXDecode" if i == 0 => {
                if let Some([w, h, components]) = jpeg2000_size(&image.raw_data()) {
                    // A number of 32 bits per component while they are decoded, and two more.
                    let working = (components.saturating_add(2)).saturating_mul(4);
                    memory::check_image(w, h, components.max(1), working)?;
                }
            }
            // The others give what there is in the data; a JPEG is not larger than its image.
            _ => {}
        }
    }
    Ok(())
}

/// The numbers of samples of a pixel.
struct Colors {
    /// Those in the file.
    stored: u64,
    /// Those of the pixels: gray, or red, green and blue.
    shown: u64,
}

impl Colors {
    fn of(image: &Dict<'_>) -> Self {
        let is_mask = image
            .get::<bool>(IM)
            .or_else(|| image.get::<bool>(IMAGE_MASK))
            .unwrap_or(false);
        let space = image
            .get::<Object<'_>>(CS)
            .or_else(|| image.get::<Object<'_>>(COLORSPACE));
        let stored = match space {
            _ if is_mask => 1,
            // The data of a JPEG 2000 says which: it is checked with its own size.
            None => 1,
            Some(space) => {
                let mut parts = match &space {
                    Object::Array(a) => a.iter::<Object<'_>>().collect(),
                    _ => vec![space.clone()],
                }
                .into_iter();
                let name = parts.next().and_then(Object::into_name);
                match name.as_deref() {
                    Some(b"DeviceGray" | b"G" | b"CalGray") => 1,
                    // Turned into the colors of their palette or their ink.
                    Some(b"Indexed" | b"I" | b"Separation") => {
                        return Self {
                            stored: 1,
                            shown: 3,
                        };
                    }
                    Some(b"DeviceRGB" | b"RGB" | b"CalRGB" | b"Lab") => 3,
                    Some(b"ICCBased") => parts
                        .next()
                        .and_then(Object::into_stream)
                        .and_then(|profile| profile.dict().get::<u32>(N))
                        .map_or(4, |n| n.clamp(1, 4).into()),
                    // CMYK, a set of inks, or a name of the resources of the page.
                    _ => 4,
                }
            }
        };
        Self {
            stored,
            shown: if stored == 1 { 1 } else { 3 },
        }
    }
}

/// The names of the filters of a stream, in the order in which they decode it.
fn filters<'a>(dict: &Dict<'a>) -> Vec<Name<'a>> {
    let filters = dict
        .get::<Object<'_>>(F)
        .or_else(|| dict.get::<Object<'_>>(FILTER));
    match filters {
        Some(Object::Name(name)) => vec![name],
        Some(Object::Array(names)) => names.iter::<Name<'_>>().collect(),
        _ => Vec::new(),
    }
}

/// The parameters of filter `i` of a stream.
fn params<'a>(dict: &Dict<'a>, i: usize) -> Option<Dict<'a>> {
    let params = dict
        .get::<Object<'_>>(DP)
        .or_else(|| dict.get::<Object<'_>>(DECODE_PARMS))?;
    match params {
        Object::Dict(d) => Some(d),
        Object::Array(a) => a.iter::<Object<'_>>().nth(i)?.into_dict(),
        _ => None,
    }
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// The size in the page information (segment 48) of JBIG2 data; a height of `u32::MAX` is not
/// known before the end.
fn jbig2_size(data: &[u8]) -> Option<(u32, u32)> {
    const PAGE_INFORMATION: u8 = 48;
    let mut at = 0usize;
    loop {
        let number = be32(data, at)?;
        let flags = *data.get(at + 4)?;
        // How many segments it refers to: 3 bits, or 29 after three ones, followed by a bit for
        // each of them and one for itself.
        let (references, mut p) = match *data.get(at + 5)? >> 5 {
            7 => {
                let n = (be32(data, at + 5)? & 0x1fff_ffff) as usize;
                (n, at + 9 + (n + 1).div_ceil(8))
            }
            n => (n as usize, at + 6),
        };
        let reference = match number {
            0..=256 => 1,
            257..=65536 => 2,
            _ => 4,
        };
        // The segments, and the page it is of.
        p += references * reference + if flags & 0x40 != 0 { 4 } else { 1 };
        let len = be32(data, p)?;
        p += 4;
        if flags & 0x3f == PAGE_INFORMATION {
            return Some((be32(data, p)?, be32(data, p + 4)?));
        }
        if len == u32::MAX {
            // It ends where a mark in its data says: such a segment is never before the page.
            return None;
        }
        at = p + len as usize;
    }
}

/// The width, the height and the number of components of JPEG 2000 data: those of the `SIZ`
/// marker, the first of the codestream.
fn jpeg2000_size(data: &[u8]) -> Option<[u64; 3]> {
    const START: [u8; 4] = [0xff, 0x4f, 0xff, 0x51];
    let at = data.windows(4).position(|w| w == START)?;
    let field = |i: usize| be32(data, at + i);
    let (right, bottom) = (field(8)?, field(12)?);
    let (left, top) = (field(16)?, field(20)?);
    let components = u16::from_be_bytes(data.get(at + 40..at + 42)?.try_into().ok()?);
    Some([
        right.saturating_sub(left).into(),
        bottom.saturating_sub(top).into(),
        components.into(),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page information of JBIG2, alone and after a dictionary of symbols that refers to
    /// other segments.
    #[test]
    fn size_of_jbig2_data() {
        let page = |number: u32, w: u32, h: u32| {
            let mut s = number.to_be_bytes().to_vec();
            s.extend([48, 0, 1]);
            s.extend(19u32.to_be_bytes());
            s.extend(w.to_be_bytes());
            s.extend(h.to_be_bytes());
            s.extend([0; 11]);
            s
        };
        assert_eq!(jbig2_size(&page(0, 2480, 3508)), Some((2480, 3508)));
        // Segment 300 refers to two others (2 bytes each), and is of page 1 (4 bytes).
        let mut data = 300u32.to_be_bytes().to_vec();
        data.extend([0x40, 2 << 5, 0, 1, 0, 2, 0, 0, 0, 1]);
        data.extend(3u32.to_be_bytes());
        data.extend([9, 9, 9]);
        // Segment 301 refers to nine, whose count takes the long form.
        data.extend(301u32.to_be_bytes());
        data.push(0);
        data.extend((7u32 << 29 | 9).to_be_bytes());
        data.extend([0, 0]);
        data.extend([0; 18]);
        data.push(1);
        data.extend(0u32.to_be_bytes());
        data.extend(page(302, 99_999_999, u32::MAX));
        assert_eq!(jbig2_size(&data), Some((99_999_999, u32::MAX)));
        // Cut anywhere, it has no size, and is no crash.
        for n in 0..data.len() - 11 {
            assert_eq!(jbig2_size(&data[..n]), None, "{n} bytes");
        }
        assert_eq!(jbig2_size(&[0xff; 64]), None);
    }

    #[test]
    fn size_of_jpeg_2000_data() {
        let mut data = b"\0\0\0\x0cjP  \r\n\x87\n".to_vec();
        data.extend([0xff, 0x4f, 0xff, 0x51, 0, 47, 0, 0]);
        for v in [1100u32, 2200, 100, 200, 1100, 2200, 0, 0] {
            data.extend(v.to_be_bytes());
        }
        data.extend(3u16.to_be_bytes());
        assert_eq!(jpeg2000_size(&data), Some([1000, 2000, 3]));
        assert_eq!(jpeg2000_size(&data[..data.len() - 1]), None);
        assert_eq!(jpeg2000_size(b"no codestream"), None);
    }

    #[test]
    fn parameters_of_the_filters() {
        use hayro::hayro_syntax::object::FromBytes;
        let dict = |s: &'static str| Dict::from_bytes(s.as_bytes()).unwrap();
        let columns = |d: &Dict<'_>, i| params(d, i).and_then(|p| p.get::<u32>(COLUMNS));
        let names = |d: &Dict<'_>| -> Vec<String> {
            let names = filters(d);
            names
                .iter()
                .map(|n| String::from_utf8_lossy(n).into())
                .collect()
        };
        let one = dict("<< /Filter /CCITTFaxDecode /DecodeParms << /Columns 99 >> >>");
        assert_eq!(names(&one), ["CCITTFaxDecode"]);
        assert_eq!(columns(&one, 0), Some(99));
        let two = dict("<< /F [/A85 /CCF] /DP [null << /Columns 77 >>] >>");
        assert_eq!(names(&two), ["A85", "CCF"]);
        assert_eq!((columns(&two, 0), columns(&two, 1)), (None, Some(77)));
        let none = dict("<< /Width 5 >>");
        assert_eq!((names(&none).len(), columns(&none, 0)), (0, None));
    }

    #[test]
    fn samples_of_each_color_space() {
        use hayro::hayro_syntax::object::FromBytes;
        let colors = |s: &'static str| {
            let c = Colors::of(&Dict::from_bytes(s.as_bytes()).unwrap());
            (c.stored, c.shown)
        };
        assert_eq!(colors("<< /ColorSpace /DeviceGray >>"), (1, 1));
        assert_eq!(colors("<< /CS /RGB >>"), (3, 3));
        assert_eq!(colors("<< /ColorSpace /DeviceCMYK >>"), (4, 3));
        assert_eq!(
            colors("<< /ImageMask true /ColorSpace /DeviceRGB >>"),
            (1, 1)
        );
        assert_eq!(
            colors("<< /ColorSpace [/Indexed /DeviceRGB 1 <000000ffffff>] >>"),
            (1, 3)
        );
        assert_eq!(colors("<< /ColorSpace [/CalGray << >>] >>"), (1, 1));
        assert_eq!(colors("<< >>"), (1, 1));
    }
}

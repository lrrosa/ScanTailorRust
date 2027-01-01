//! The text layer of a PDF page: the words read by OCR ([`crate::ocr`]), invisible over the
//! image of the page (text render mode 3), each where it shows on the image, so that the PDF
//! can be searched, and its text selected and copied.
//!
//! The text is set in a font whose glyphs are all empty and half an em wide, as Tesseract's
//! own PDFs do ("GlyphLessFont"): a `Type0` font with 2-byte codes (`Identity-H`) that are
//! the UTF-16 code units of the text, which its `ToUnicode` map gives back. Each word is
//! stretched (`Tz`) to the width of its box, along the baseline of its line, and followed by
//! a space stretched to the next word. A line that lies on its side on the page lies so in the
//! PDF too.

use std::fmt::Write as _;

use crate::io::Dpi;
use crate::ocr::{OcrLine, OcrPage};
use crate::params::Orientation;

use super::write::num;

/// The name of the font in the resources of the pages.
pub(crate) const FONT: &str = "FOcr";

/// The advance of every glyph, in thousandths of an em.
const ADVANCE: f64 = 500.0;

/// The content stream that writes the text of `page`, invisible, over an image of
/// `width` x `height` pixels at `dpi` that fills the page; empty when there is no text.
pub(crate) fn text_layer(page: &OcrPage, width: u32, height: u32, dpi: Dpi) -> String {
    // From pixels of the image that was read to points of the page.
    let scale = |image: u32, read: f64, res: u32| {
        let read = if read > 0.0 { read } else { image as f64 };
        image as f64 / read * 72.0 / res.max(1) as f64
    };
    let points = |pixels: u32, res: u32| pixels as f64 * 72.0 / res.max(1) as f64;
    let sheet = Sheet {
        kx: scale(width, page.width, dpi.x),
        ky: scale(height, page.height, dpi.y),
        width: points(width, dpi.x),
        height: points(height, dpi.y),
        read: (page.width, page.height),
    };
    let mut s = String::new();
    for line in &page.lines {
        write_line(&mut s, line, &sheet);
    }
    if s.is_empty() {
        return s;
    }
    format!("BT\n3 Tr\n{s}ET\n")
}

/// How much a line may rise or fall across its width and still be written level, points.
const LEVEL_RISE: f64 = 2.0;

/// The page the text goes on.
struct Sheet {
    /// Points per pixel of the image that was read.
    kx: f64,
    ky: f64,
    /// Its size in points.
    width: f64,
    height: f64,
    /// The size of the image that was read, pixels.
    read: (f64, f64),
}

impl Sheet {
    /// Where a point of the page turned by `rotation` clockwise, `x` points from its left and
    /// `y` from its top, is on the page: points from the left and from the bottom.
    fn place(&self, rotation: Orientation, x: f64, y: f64) -> (f64, f64) {
        match rotation {
            Orientation::None => (x, self.height - y),
            Orientation::Right => (y, x),
            Orientation::UpsideDown => (self.width - x, y),
            Orientation::Left => (self.width - y, self.height - x),
        }
    }
}

fn write_line(s: &mut String, line: &OcrLine, sheet: &Sheet) {
    let rotation = line.rotation;
    let turned;
    // The line as it is on the page turned to make it upright.
    let (line, kx, ky) = match rotation {
        Orientation::None => (line, sheet.kx, sheet.ky),
        _ => {
            turned = line.upright(sheet.read);
            match rotation {
                Orientation::UpsideDown => (&turned, sheet.kx, sheet.ky),
                _ => (&turned, sheet.ky, sheet.kx),
            }
        }
    };
    let size = line.size.max(0.0) * ky;
    if line.words.is_empty() || size.is_nan() || size <= 0.01 {
        return;
    }
    // A line that rises less than this is level, at its middle, as Tesseract's own PDFs have
    // it: on a deskewed page the slope is noise, and words a little higher or lower than the
    // others would come out as lines of their own in some readers.
    let rise = (line.slope * (line.bbox[2] - line.bbox[0]) * ky).abs();
    let (slope, x0, y0) = if rise < LEVEL_RISE {
        let middle = (line.bbox[0] + line.bbox[2]) / 2.0;
        (
            0.0,
            middle,
            line.bbox[3] + line.offset + line.slope * (middle - line.bbox[0]),
        )
    } else {
        (line.slope, line.bbox[0], line.bbox[3] + line.offset)
    };
    // The direction of the baseline on the page (y upwards).
    let (dx, dy) = match rotation {
        Orientation::None => (kx, -slope * ky),
        Orientation::Right => (slope * ky, kx),
        Orientation::UpsideDown => (-kx, slope * ky),
        Orientation::Left => (-slope * ky, -kx),
    };
    let len = dx.hypot(dy);
    if len.is_nan() || len <= 0.0 {
        return;
    }
    let (cos, sin) = (dx / len, dy / len);
    // Points along the baseline per pixel of x.
    let along = len;
    let glyph = size * ADVANCE / 1000.0;
    let _ = writeln!(s, "/{FONT} {} Tf", num(size));
    for (i, w) in line.words.iter().enumerate() {
        let code = utf16_hex(&w.text);
        if code.is_empty() {
            continue;
        }
        let glyphs = code.len() / 4;
        let x = w.bbox[0];
        let y = y0 + slope * (x - x0);
        let (px, py) = sheet.place(rotation, x * kx, y * ky);
        let width = (w.bbox[2] - w.bbox[0]).max(0.0) * along;
        let tz = 100.0 * width / (glyphs as f64 * glyph);
        if !(tz > 0.0 && tz.is_finite()) {
            continue;
        }
        let _ = write!(
            s,
            "{} {} {} {} {} {} Tm\n{} Tz\n<{code}> Tj\n",
            num(cos),
            num(sin),
            num(-sin),
            num(cos),
            num(px),
            num(py),
            num(tz)
        );
        // A space to the next word, so that the words come out apart.
        if let Some(next) = line.words.get(i + 1) {
            let gap = (next.bbox[0] - w.bbox[2]) * along;
            let tz = 100.0 * gap.max(glyph * 0.01) / glyph;
            let _ = write!(s, "{} Tz\n<0020> Tj\n", num(tz));
        }
    }
}

/// The text as hexadecimal UTF-16 code units, the codes of the font; characters outside the
/// basic plane as U+FFFD, control characters left out.
fn utf16_hex(text: &str) -> String {
    let mut s = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        let u = if (c as u32) < 0x1_0000 {
            c as u32
        } else {
            0xFFFD
        };
        let _ = write!(s, "{u:04X}");
    }
    s
}

/// The `ToUnicode` map of the font: each code is the UTF-16 code unit it stands for.
pub(crate) fn to_unicode_cmap() -> String {
    // Ranges within one high byte, at most 100 per block; not the surrogates.
    let ranges: Vec<String> = (0u32..=0xFF)
        .filter(|hi| !(0xD8..=0xDF).contains(hi))
        .map(|hi| format!("<{hi:02X}00> <{hi:02X}FF> <{hi:02X}00>"))
        .collect();
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << \
         /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS \
         def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    for block in ranges.chunks(100) {
        let _ = writeln!(s, "{} beginbfrange", block.len());
        for r in block {
            s.push_str(r);
            s.push('\n');
        }
        s.push_str("endbfrange\n");
    }
    s.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    s
}

/// The `CIDToGIDMap`: every code to glyph 1, the empty glyph of [`glyphless_font`].
pub(crate) fn cid_to_gid_map() -> Vec<u8> {
    [0u8, 1].repeat(0x1_0000)
}

/// The font name, in the font program and the PDF.
pub(crate) const FONT_NAME: &str = "GlyphLessFont";

/// A TrueType font of two empty glyphs (`.notdef` and one for every character), half an em
/// wide, 1000 units to the em, ascent 800 and descent 200.
pub(crate) fn glyphless_font() -> Vec<u8> {
    fn be16(v: &mut Vec<u8>, x: i32) {
        v.extend_from_slice(&(x as u16).to_be_bytes());
    }
    fn be32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_be_bytes());
    }
    let glyphs = 2;

    let mut head = Vec::new();
    be32(&mut head, 0x0001_0000); // version
    be32(&mut head, 0x0001_0000); // fontRevision
    be32(&mut head, 0); // checkSumAdjustment, set below
    be32(&mut head, 0x5F0F_3CF5); // magicNumber
    be16(&mut head, 0b1011); // flags: baseline at y=0, lsb at x=0, integer scaling
    be16(&mut head, 1000); // unitsPerEm
    head.extend_from_slice(&[0; 16]); // created, modified
    for v in [0, -200, ADVANCE as i32, 800] {
        be16(&mut head, v); // xMin yMin xMax yMax
    }
    be16(&mut head, 0); // macStyle
    be16(&mut head, 3); // lowestRecPPEM
    be16(&mut head, 2); // fontDirectionHint
    be16(&mut head, 0); // indexToLocFormat: short
    be16(&mut head, 0); // glyphDataFormat

    let mut hhea = Vec::new();
    be32(&mut hhea, 0x0001_0000);
    for v in [800, -200, 0] {
        be16(&mut hhea, v); // ascender descender lineGap
    }
    be16(&mut hhea, ADVANCE as i32); // advanceWidthMax
    for v in [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0] {
        // minLeftSideBearing minRightSideBearing xMaxExtent caretSlopeRise caretSlopeRun
        // caretOffset, four reserved, metricDataFormat
        be16(&mut hhea, v);
    }
    be16(&mut hhea, glyphs); // numberOfHMetrics

    let mut maxp = Vec::new();
    be32(&mut maxp, 0x0001_0000);
    be16(&mut maxp, glyphs);
    for v in [0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        // maxPoints maxContours maxCompositePoints maxCompositeContours maxZones
        // maxTwilightPoints maxStorage maxFunctionDefs maxInstructionDefs maxStackElements
        // maxSizeOfInstructions maxComponentElements maxComponentDepth
        be16(&mut maxp, v);
    }

    let mut hmtx = Vec::new();
    for _ in 0..glyphs {
        be16(&mut hmtx, ADVANCE as i32);
        be16(&mut hmtx, 0);
    }
    // Every glyph is empty: no outline data.
    let mut loca = Vec::new();
    for _ in 0..=glyphs {
        be16(&mut loca, 0);
    }
    let glyf = Vec::new();

    // A Windows Unicode cmap that maps no character (its one segment is the closing one).
    let mut cmap = Vec::new();
    be16(&mut cmap, 0); // version
    be16(&mut cmap, 1); // numTables
    be16(&mut cmap, 3); // platform: Windows
    be16(&mut cmap, 1); // encoding: Unicode BMP
    be32(&mut cmap, 12); // offset
    for v in [4, 24, 0, 2, 2, 0, 0, 0xFFFF, 0, 0xFFFF, 1, 0] {
        // format length language segCountX2 searchRange entrySelector rangeShift endCode
        // reservedPad startCode idDelta idRangeOffset
        be16(&mut cmap, v);
    }

    let mut name = Vec::new();
    let utf16: Vec<u8> = FONT_NAME
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let ids = [1, 2, 3, 4, 6];
    be16(&mut name, 0); // format
    be16(&mut name, ids.len() as i32);
    be16(&mut name, 6 + 12 * ids.len() as i32); // stringOffset
    let regular: Vec<u8> = "Regular"
        .encode_utf16()
        .flat_map(|u| u.to_be_bytes())
        .collect();
    let mut strings = utf16.clone();
    strings.extend_from_slice(&regular);
    for id in ids {
        let (offset, len) = if id == 2 {
            (utf16.len(), regular.len())
        } else {
            (0, utf16.len())
        };
        for v in [3, 1, 0x409, id, len as i32, offset as i32] {
            be16(&mut name, v);
        }
    }
    name.extend_from_slice(&strings);

    let mut os2 = Vec::new();
    be16(&mut os2, 4); // version
    be16(&mut os2, ADVANCE as i32); // xAvgCharWidth
    be16(&mut os2, 400); // usWeightClass
    be16(&mut os2, 5); // usWidthClass
    be16(&mut os2, 0); // fsType: installable, can be embedded
    for v in [650, 600, 0, 75, 650, 600, 0, 350, 50, 250] {
        // ySubscriptXSize YSize XOffset YOffset, ySuperscript the same, yStrikeoutSize Position
        be16(&mut os2, v);
    }
    be16(&mut os2, 0); // sFamilyClass
    os2.extend_from_slice(&[0; 10]); // panose
    os2.extend_from_slice(&[0; 16]); // ulUnicodeRange1-4
    os2.extend_from_slice(b"NONE"); // achVendID
    be16(&mut os2, 0x40); // fsSelection: regular
    be16(&mut os2, 0x20); // usFirstCharIndex
    be16(&mut os2, 0xFFFF); // usLastCharIndex
    for v in [800, -200, 0, 800, 200] {
        // sTypoAscender sTypoDescender sTypoLineGap usWinAscent usWinDescent
        be16(&mut os2, v);
    }
    os2.extend_from_slice(&[0; 8]); // ulCodePageRange1-2
    for v in [500, 700, 0, 0x20, 1] {
        // sxHeight sCapHeight usDefaultChar usBreakChar usMaxContext
        be16(&mut os2, v);
    }

    let mut post = Vec::new();
    be32(&mut post, 0x0003_0000); // version 3: no glyph names
    be32(&mut post, 0); // italicAngle
    be16(&mut post, -100); // underlinePosition
    be16(&mut post, 50); // underlineThickness
    be32(&mut post, 1); // isFixedPitch
    post.extend_from_slice(&[0; 16]); // memory usage

    let tables: [(&[u8; 4], Vec<u8>); 10] = [
        (b"OS/2", os2),
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
        (b"name", name),
        (b"post", post),
    ];
    fn checksum(data: &[u8]) -> u32 {
        data.chunks(4)
            .map(|c| {
                let mut b = [0u8; 4];
                b[..c.len()].copy_from_slice(c);
                u32::from_be_bytes(b)
            })
            .fold(0u32, u32::wrapping_add)
    }
    let n = tables.len() as i32;
    let mut font = Vec::new();
    be32(&mut font, 0x0001_0000); // sfntVersion: TrueType
    be16(&mut font, n);
    let entry_selector = (n as f64).log2().floor() as i32;
    let search_range = 16 << entry_selector;
    be16(&mut font, search_range);
    be16(&mut font, entry_selector);
    be16(&mut font, n * 16 - search_range);
    let mut offset = 12 + 16 * tables.len();
    let mut head_at = 0;
    for (tag, data) in &tables {
        font.extend_from_slice(*tag);
        be32(&mut font, checksum(data));
        be32(&mut font, offset as u32);
        be32(&mut font, data.len() as u32);
        if *tag == b"head" {
            head_at = offset;
        }
        offset += data.len().div_ceil(4) * 4;
    }
    for (_, data) in &tables {
        font.extend_from_slice(data);
        font.resize(font.len().div_ceil(4) * 4, 0);
    }
    let adjustment = 0xB1B0_AFBAu32.wrapping_sub(checksum(&font));
    font[head_at + 8..head_at + 12].copy_from_slice(&adjustment.to_be_bytes());
    font
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocr::OcrWord;

    fn word(bbox: [f64; 4], text: &str) -> OcrWord {
        OcrWord {
            bbox,
            text: text.into(),
            confidence: None,
        }
    }

    #[test]
    fn words_on_the_page() {
        let page = OcrPage {
            width: 600.0,
            height: 300.0,
            lines: vec![OcrLine {
                bbox: [100.0, 100.0, 400.0, 160.0],
                slope: 0.0,
                offset: -10.0,
                size: 50.0,
                words: vec![
                    word([100.0, 100.0, 200.0, 150.0], "Olá"),
                    word([250.0, 100.0, 400.0, 160.0], "x\u{1F600}"),
                ],
                ..Default::default()
            }],
        };
        // 600 x 300 pixels at 300 DPI: 144 x 72 points, 0.24 points per pixel.
        let s = text_layer(&page, 600, 300, Dpi::square(300));
        // Size 50 px = 12 pt; a glyph 6 pt. "Olá" is 100 px = 24 pt for 3 glyphs: Tz 133.33.
        // The baseline at y = 160 - 10 = 150 px = 72 - 36 pt.
        let want = "BT\n3 Tr\n/FOcr 12 Tf\n1 0 0 1 24 36 Tm\n133.3333 Tz\n<004F006C00E1> Tj\n\
                    200 Tz\n<0020> Tj\n1 0 0 1 60 36 Tm\n300 Tz\n<0078FFFD> Tj\nET\n";
        assert_eq!(s, want);
        // The page read at half the size: the same text where the image shows it.
        let half = OcrPage {
            width: 300.0,
            height: 150.0,
            lines: vec![OcrLine {
                bbox: [50.0, 50.0, 200.0, 80.0],
                slope: 0.0,
                offset: -5.0,
                size: 25.0,
                words: vec![
                    word([50.0, 50.0, 100.0, 75.0], "Olá"),
                    word([125.0, 50.0, 200.0, 80.0], "x\u{1F600}"),
                ],
                ..Default::default()
            }],
        };
        assert_eq!(text_layer(&half, 600, 300, Dpi::square(300)), want);
        // No words, no text.
        assert_eq!(
            text_layer(&OcrPage::default(), 600, 300, Dpi::square(300)),
            ""
        );
    }

    #[test]
    fn slanted_lines() {
        let page = OcrPage {
            width: 1000.0,
            height: 1000.0,
            lines: vec![OcrLine {
                bbox: [0.0, 0.0, 1000.0, 100.0],
                slope: -0.01,
                offset: 0.0,
                size: 40.0,
                words: vec![word([500.0, 0.0, 600.0, 100.0], "a")],
                ..Default::default()
            }],
        };
        let s = text_layer(&page, 1000, 1000, Dpi::square(72));
        // Rising to the right: y = 100 - 0.01 * 500 = 95 px, 905 pt from the bottom.
        assert!(
            s.contains("1 0.01 -0.01 1 500 905 Tm\n500.025 Tz\n<0061> Tj"),
            "{s}"
        );
    }

    /// Lines that lie on their side: their text goes up, down or upside down on the page, each
    /// word from its first letter on.
    #[test]
    fn turned_lines() {
        let line = |rotation: Orientation, bbox: [f64; 4], words: [[f64; 4]; 2]| {
            let page = OcrPage {
                width: 600.0,
                height: 300.0,
                lines: vec![OcrLine {
                    bbox,
                    rotation,
                    slope: 0.0,
                    offset: -10.0,
                    size: 50.0,
                    words: vec![word(words[0], "ab"), word(words[1], "c")],
                }],
            };
            let s = text_layer(&page, 600, 300, Dpi::square(300));
            let places: Vec<String> = s
                .lines()
                .filter(|l| l.ends_with(" Tm"))
                .map(String::from)
                .collect();
            assert!(s.contains("\n/FOcr 12 Tf\n"), "{s}");
            // 60 pixels are 14.4 points: two glyphs of 6 points each.
            assert!(s.contains(" Tm\n120 Tz\n<00610062> Tj\n"), "{s}");
            places
        };
        // 0.24 points a pixel, on a page of 144 x 72 points; the baseline is 10 pixels from the
        // side of the box where the feet of the letters are.
        // Up the page: from y = 280 to 100, the feet to the right, at x = 90.
        let up = line(
            Orientation::Right,
            [40.0, 100.0, 100.0, 280.0],
            [[40.0, 220.0, 100.0, 280.0], [40.0, 100.0, 100.0, 160.0]],
        );
        assert_eq!(up, ["0 1 -1 0 21.6 4.8 Tm", "0 1 -1 0 21.6 33.6 Tm"]);
        // Down the page: the feet to the left, at x = 50.
        let down = line(
            Orientation::Left,
            [40.0, 100.0, 100.0, 280.0],
            [[40.0, 100.0, 100.0, 160.0], [40.0, 220.0, 100.0, 280.0]],
        );
        assert_eq!(down, ["0 -1 1 0 12 48 Tm", "0 -1 1 0 12 19.2 Tm"]);
        // Upside down: from x = 280 to 100, the feet up, at y = 50.
        let over = line(
            Orientation::UpsideDown,
            [100.0, 40.0, 280.0, 100.0],
            [[220.0, 40.0, 280.0, 100.0], [100.0, 40.0, 160.0, 100.0]],
        );
        assert_eq!(over, ["-1 0 0 -1 67.2 60 Tm", "-1 0 0 -1 38.4 60 Tm"]);
    }

    /// A line that rises less than two points is level, at the height of its middle.
    #[test]
    fn nearly_level_lines() {
        let page = OcrPage {
            width: 1000.0,
            height: 1000.0,
            lines: vec![OcrLine {
                bbox: [0.0, 0.0, 1000.0, 100.0],
                slope: 0.0015,
                offset: 0.0,
                size: 40.0,
                words: vec![
                    word([100.0, 0.0, 200.0, 100.0], "a"),
                    word([800.0, 0.0, 900.0, 100.0], "b"),
                ],
                ..Default::default()
            }],
        };
        let s = text_layer(&page, 1000, 1000, Dpi::square(72));
        // 1.5 points over the line; at its middle y = 100 + 0.0015 * 500 = 100.75 px.
        assert!(s.contains("1 0 0 1 100 899.25 Tm\n"), "{s}");
        assert!(s.contains("1 0 0 1 800 899.25 Tm\n"), "{s}");
    }

    #[test]
    fn cmap_covers_the_basic_plane() {
        let c = to_unicode_cmap();
        assert!(c.contains("<0000> <00FF> <0000>\n"));
        assert!(c.contains("<FF00> <FFFF> <FF00>\n"));
        assert!(!c.contains("<D800>"));
        assert_eq!(c.matches(" beginbfrange").count(), 3);
        assert_eq!(c.matches("\n<").count(), 248 + 1);
        assert_eq!(cid_to_gid_map().len(), 0x2_0000);
    }

    /// The font program is a TrueType font that a font reader takes, with its checksums.
    #[test]
    fn font_program() {
        let f = glyphless_font();
        assert_eq!(f.len() % 4, 0);
        let sum = f
            .chunks(4)
            .map(|c| u32::from_be_bytes(c.try_into().unwrap()))
            .fold(0u32, u32::wrapping_add);
        assert_eq!(sum, 0xB1B0_AFBA);
        let font = skrifa::FontRef::new(&f).unwrap();
        use skrifa::MetadataProvider;
        use skrifa::raw::TableProvider;
        assert_eq!(font.head().unwrap().units_per_em(), 1000);
        assert_eq!(font.maxp().unwrap().num_glyphs(), 2);
        let metrics = font.glyph_metrics(
            skrifa::instance::Size::unscaled(),
            skrifa::instance::LocationRef::default(),
        );
        assert_eq!(metrics.advance_width(skrifa::GlyphId::new(1)), Some(500.0));
        let m = font.metrics(
            skrifa::instance::Size::unscaled(),
            skrifa::instance::LocationRef::default(),
        );
        assert_eq!((m.ascent, m.descent), (800.0, -200.0));
        let names: Vec<String> = font
            .localized_strings(skrifa::string::StringId::FAMILY_NAME)
            .map(|s| s.to_string())
            .collect();
        assert_eq!(names, [FONT_NAME]);
    }
}

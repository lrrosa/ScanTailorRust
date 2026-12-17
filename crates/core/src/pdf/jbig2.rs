//! Lossless JBIG2 (ITU-T T.88) for the black-and-white pages of a PDF.
//!
//! A page is one generic region, coded with the MQ arithmetic coder and the 16 pixels of
//! template 0 at their nominal places, with typical prediction (TPGDON): a row like the one
//! above it costs one decision. That is what `jbig2enc -p` writes without `-s`, and what every
//! reader of `/JBIG2Decode` understands. No symbol is matched, so nothing is lost: the page
//! decodes to its pixels. Text pages come out about a third smaller than with CCITT G4.
//!
//! The data is the segments of one page, as embedded in a PDF: no file header and no
//! end-of-page or end-of-file segment (PDF 32000-1, 7.4.7). In JBIG2 1 is black, and the filter
//! gives 0 for black, as `/DeviceGray` wants: the image needs no `/Decode`.

use scantailor_imageproc::BinaryImage;

/// The data of a PDF image of `img` with `/Filter /JBIG2Decode`.
pub fn encode(img: &BinaryImage) -> Vec<u8> {
    let (w, h) = (img.width(), img.height());
    let mut out = Vec::new();

    // Page information (7.4.8): the size, no resolution, "eventually lossless", white by
    // default, regions combined with OR, not striped.
    let mut info = Vec::with_capacity(19);
    info.extend_from_slice(&w.to_be_bytes());
    info.extend_from_slice(&h.to_be_bytes());
    info.extend_from_slice(&[0; 8]);
    info.push(1);
    info.extend_from_slice(&[0; 2]);
    segment(&mut out, 0, PAGE_INFORMATION, &info);

    // Immediate generic region (7.4.6): the whole page at (0, 0), combined with OR.
    let mut region = Vec::new();
    region.extend_from_slice(&w.to_be_bytes());
    region.extend_from_slice(&h.to_be_bytes());
    region.extend_from_slice(&[0; 9]);
    // Arithmetic coding, template 0, TPGDON.
    region.push(0x08);
    // The adaptive pixels at their nominal places: A1 (3, -1), A2 (-3, -1), A3 (2, -2),
    // A4 (-2, -2).
    for v in [3i8, -1, -3, -1, 2, -2, -2, -2] {
        region.push(v as u8);
    }
    region.extend(generic_region(img));
    segment(&mut out, 1, IMMEDIATE_GENERIC_REGION, &region);
    out
}

const PAGE_INFORMATION: u8 = 48;
const IMMEDIATE_GENERIC_REGION: u8 = 38;

/// Appends a segment of page 1 that refers to no other one.
fn segment(out: &mut Vec<u8>, number: u32, kind: u8, data: &[u8]) {
    out.extend_from_slice(&number.to_be_bytes());
    // The type; the page association takes one byte.
    out.push(kind);
    // No referred-to segment.
    out.push(0);
    out.push(1);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

/// The context of the "same as the row above" decision of typical prediction (6.2.5.7), which
/// shares the statistics of the pixels.
const SLTP_CONTEXT: usize = 0x9B25;

/// The arithmetic-coded pixels of `img` (6.2.5): template 0, nominal adaptive pixels, TPGDON.
fn generic_region(img: &BinaryImage) -> Vec<u8> {
    let (w, h) = (img.width(), img.height());
    let words = img.words_per_line();
    let mut mq = MqEncoder::new(w as usize * h as usize / 64);
    let mut stats = vec![0u8; 1 << 16];
    // The rows y - 2, y - 1 and y, with a word of white past the end: the pixels to the right
    // of the page are white, as the decoder takes them.
    let mut rows = [
        vec![0u32; words + 1],
        vec![0u32; words + 1],
        vec![0u32; words + 1],
    ];
    let tail = img.last_word_mask();
    let mut ltp = false;
    for y in 0..h {
        rows.rotate_left(1);
        {
            let row = &mut rows[2];
            row[..words].copy_from_slice(img.line(y));
            if let Some(last) = row[..words].last_mut() {
                *last &= tail;
            }
        }
        let [up2, up1, row] = &rows;

        // Typical prediction: is the row the one above it (white above the first)?
        let same = row == up1;
        mq.encode(&mut stats[SLTP_CONTEXT], (same != ltp) as u32);
        ltp = same;
        if same {
            continue;
        }

        // The context of the pixel at x: bits 0-3 the 4 pixels to its left on its row (x - 1
        // in bit 0), bits 4-10 the row above from x + 3 to x - 3, bits 11-15 the row two above
        // from x + 2 to x - 2. Each window moves one pixel to the right a step.
        let mut left = 0u32;
        let mut above = (pixel(up1, 0) << 2) | (pixel(up1, 1) << 1) | pixel(up1, 2);
        let mut above2 = (pixel(up2, 0) << 1) | pixel(up2, 1);
        for x in 0..w as usize {
            above = ((above << 1) | pixel(up1, x + 3)) & 0x7F;
            above2 = ((above2 << 1) | pixel(up2, x + 2)) & 0x1F;
            let cx = (above2 << 11) | (above << 4) | (left & 0xF);
            let d = pixel(row, x);
            mq.encode(&mut stats[cx as usize], d);
            left = (left << 1) | d;
        }
    }
    mq.finish()
}

/// The pixel at `x` of a row, 1 for black.
#[inline(always)]
fn pixel(row: &[u32], x: usize) -> u32 {
    (row[x >> 5] >> (31 - (x & 31))) & 1
}

/// The probability estimates of the MQ coder (Table E.1): Qe, the next state after a more
/// probable symbol, after a less probable one, and whether that one swaps the more probable
/// symbol.
const QE: [(u32, u8, u8, u8); 47] = [
    (0x5601, 1, 1, 1),
    (0x3401, 2, 6, 0),
    (0x1801, 3, 9, 0),
    (0x0AC1, 4, 12, 0),
    (0x0521, 5, 29, 0),
    (0x0221, 38, 33, 0),
    (0x5601, 7, 6, 1),
    (0x5401, 8, 14, 0),
    (0x4801, 9, 14, 0),
    (0x3801, 10, 14, 0),
    (0x3001, 11, 17, 0),
    (0x2401, 12, 18, 0),
    (0x1C01, 13, 20, 0),
    (0x1601, 29, 21, 0),
    (0x5601, 15, 14, 1),
    (0x5401, 16, 14, 0),
    (0x5101, 17, 15, 0),
    (0x4801, 18, 16, 0),
    (0x3801, 19, 17, 0),
    (0x3401, 20, 18, 0),
    (0x3001, 21, 19, 0),
    (0x2801, 22, 19, 0),
    (0x2401, 23, 20, 0),
    (0x2201, 24, 21, 0),
    (0x1C01, 25, 22, 0),
    (0x1801, 26, 23, 0),
    (0x1601, 27, 24, 0),
    (0x1401, 28, 25, 0),
    (0x1201, 29, 26, 0),
    (0x1101, 30, 27, 0),
    (0x0AC1, 31, 28, 0),
    (0x09C1, 32, 29, 0),
    (0x08A1, 33, 30, 0),
    (0x0521, 34, 31, 0),
    (0x0441, 35, 32, 0),
    (0x02A1, 36, 33, 0),
    (0x0221, 37, 34, 0),
    (0x0141, 38, 35, 0),
    (0x0111, 39, 36, 0),
    (0x0085, 40, 37, 0),
    (0x0049, 41, 38, 0),
    (0x0025, 42, 39, 0),
    (0x0015, 43, 40, 0),
    (0x0009, 44, 41, 0),
    (0x0005, 45, 42, 0),
    (0x0001, 45, 43, 0),
    (0x5601, 46, 46, 0),
];

/// The MQ arithmetic encoder of Annex E.2. A context is one byte: its state times 2, plus its
/// more probable symbol.
struct MqEncoder {
    a: u32,
    c: u32,
    ct: u32,
    /// The bytes written, after a first one that is not part of the data (the byte before the
    /// start, which a carry never reaches); the last one may still take a carry.
    out: Vec<u8>,
}

impl MqEncoder {
    fn new(capacity: usize) -> Self {
        let mut out = Vec::with_capacity(capacity + 16);
        out.push(0);
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            out,
        }
    }

    #[inline(always)]
    fn encode(&mut self, cx: &mut u8, d: u32) {
        let state = (*cx >> 1) as usize;
        let mps = (*cx & 1) as u32;
        let (qe, nmps, nlps, switch) = QE[state];
        self.a -= qe;
        if d == mps {
            if self.a & 0x8000 != 0 {
                self.c += qe;
                return;
            }
            if self.a < qe {
                self.a = qe;
            } else {
                self.c += qe;
            }
            *cx = (nmps << 1) | mps as u8;
        } else {
            if self.a < qe {
                self.c += qe;
            } else {
                self.a = qe;
            }
            *cx = (nlps << 1) | (mps as u8 ^ switch);
        }
        self.renormalize();
    }

    #[inline(always)]
    fn renormalize(&mut self) {
        loop {
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.ct == 0 {
                self.byte_out();
            }
            if self.a & 0x8000 != 0 {
                break;
            }
        }
    }

    fn byte_out(&mut self) {
        let last = self.out.len() - 1;
        if self.out[last] == 0xFF {
            self.stuffed_byte();
        } else if self.c < 0x800_0000 {
            self.full_byte();
        } else {
            // A carry into the last byte.
            self.out[last] += 1;
            if self.out[last] == 0xFF {
                self.c &= 0x7FF_FFFF;
                self.stuffed_byte();
            } else {
                self.full_byte();
            }
        }
    }

    /// A byte after 0xFF: 7 bits, the top one left for a carry.
    fn stuffed_byte(&mut self) {
        self.out.push((self.c >> 20) as u8);
        self.c &= 0xF_FFFF;
        self.ct = 7;
    }

    fn full_byte(&mut self) {
        self.out.push((self.c >> 19) as u8);
        self.c &= 0x7_FFFF;
        self.ct = 8;
    }

    /// The coded data, ended with the marker 0xFF 0xAC (E.2.9).
    fn finish(mut self) -> Vec<u8> {
        let top = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= top {
            self.c -= 0x8000;
        }
        self.c <<= self.ct;
        self.byte_out();
        self.c <<= self.ct;
        self.byte_out();
        if self.out.last() != Some(&0xFF) {
            self.out.push(0xFF);
        }
        self.out.push(0xAC);
        self.out.remove(0);
        self.out
    }
}

/// The image of CCITT G4 data `data` (as in a TIFF strip, `FillOrder` 1) of a `width` x
/// `height` image; with `black_is_1`, the runs the code calls white are black. `None` if the
/// data does not decode.
pub fn decode_g4(data: &[u8], width: u32, height: u32, black_is_1: bool) -> Option<BinaryImage> {
    let w = u16::try_from(width).ok()?;
    let h = u16::try_from(height).ok()?;
    let mut img = BinaryImage::new(width, height);
    let mut y = 0;
    fax::decoder::decode_g4(data.iter().copied(), w, Some(h), |changes| {
        if y < height {
            let line = img.line_mut(y);
            // The code starts each row white and changes color at each position of `changes`.
            let mut black = black_is_1;
            let mut from = 0u32;
            for at in changes.iter().map(|&c| c as u32).chain([width]) {
                let at = at.min(width);
                if black && at > from {
                    set_span(line, from, at);
                }
                from = at;
                black = !black;
            }
        }
        y += 1;
    })?;
    (y >= height).then_some(img)
}

/// Sets the bits from `from` to `to` (excluded) of a row.
fn set_span(line: &mut [u32], from: u32, to: u32) {
    let (mut x, to) = (from as usize, to as usize);
    while x < to {
        let bit = x & 31;
        let n = (32 - bit).min(to - x);
        let mask = if n == 32 {
            u32::MAX
        } else {
            ((1u32 << n) - 1) << (32 - bit - n)
        };
        line[x >> 5] |= mask;
        x += n;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The image `data` decodes to, as hayro reads it: its pixels, 0 for black.
    fn decode(data: &[u8]) -> (u32, u32, Vec<u8>) {
        let settings = hayro_jbig2::DecodeSettings {
            strict: true,
            ..Default::default()
        };
        let page = hayro_jbig2::Page::new_embedded(data, None, &settings).expect("segments");
        let bitmap = page.decode().expect("page");
        (bitmap.width(), bitmap.height(), bitmap.data_u8().unwrap())
    }

    fn pixels(img: &BinaryImage) -> Vec<u8> {
        let (w, h) = img.size();
        (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .map(|(x, y)| if img.get(x, y) { 0 } else { 255 })
            .collect()
    }

    /// A page of text-like marks, rules, a dithered area and blank rows.
    fn page(w: u32, h: u32) -> BinaryImage {
        let mut img = BinaryImage::new(w, h);
        let mut seed = 0x1234_5678u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let black = match y {
                    // Blank rows (typical prediction).
                    0..=4 => false,
                    // "Letters": short strokes on a grid.
                    5..=40 => (x / 3 + y / 5) % 4 == 0 && (x % 23) < 15,
                    // A rule.
                    41..=43 => x > 4 && x + 4 < w,
                    // Noise.
                    44..=60 => seed >> 28 < 5,
                    // A dither.
                    _ => (x + y) % 2 == 0 && y % 7 != 0,
                };
                img.set(x, y, black);
            }
        }
        img
    }

    /// Pages of any width (on a word or not) decode to their pixels.
    #[test]
    fn round_trip() {
        for (w, h) in [
            (1, 1),
            (5, 3),
            (31, 70),
            (32, 70),
            (33, 70),
            (97, 81),
            (300, 90),
        ] {
            let img = page(w, h);
            let data = encode(&img);
            let (dw, dh, px) = decode(&data);
            assert_eq!((dw, dh), (w, h));
            assert_eq!(px, pixels(&img), "{w}x{h}");
        }
        // All black, all white.
        for black in [false, true] {
            let mut img = BinaryImage::new(70, 40);
            if black {
                img.fill_rect(img.rect(), scantailor_imageproc::BWColor::Black);
            }
            let (_, _, px) = decode(&encode(&img));
            assert_eq!(px, pixels(&img));
        }
    }

    /// Bits past the width in the last word of a row are not part of the page.
    #[test]
    fn padding_is_ignored() {
        let img = page(45, 30);
        let mut dirty = img.clone();
        for y in 0..30 {
            let line = dirty.line_mut(y);
            line[1] |= !img.last_word_mask();
        }
        assert_eq!(encode(&dirty), encode(&img));
    }

    /// Text compresses better than with CCITT G4.
    #[test]
    fn smaller_than_g4() {
        let img = page(1200, 1600);
        let jbig2 = encode(&img).len();
        let g4 = crate::io::encode_g4(&img).unwrap().len();
        assert!(jbig2 < g4, "{jbig2} >= {g4}");
    }

    #[test]
    fn g4_decodes() {
        let img = page(97, 81);
        let g4 = crate::io::encode_g4(&img).unwrap();
        let back = decode_g4(&g4, 97, 81, false).unwrap();
        assert_eq!(pixels(&back), pixels(&img));
        // `BlackIs1`: the other way around.
        let inverted = decode_g4(&g4, 97, 81, true).unwrap();
        let expected: Vec<u8> = pixels(&img).iter().map(|v| 255 - v).collect();
        assert_eq!(pixels(&inverted), expected);
    }
}

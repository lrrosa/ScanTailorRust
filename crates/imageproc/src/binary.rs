//! 1-bit images. Port of `imageproc/BinaryImage` and the raster operations used with it.
//!
//! Pixels are packed MSB-first into `u32` words, a set bit means BLACK, exactly like the
//! original. Bits past the image width in the last word of each line are always kept zero,
//! so whole-word operations (popcount, AND/OR) never see garbage.

use crate::geom::Rect;
use crate::gray::GrayImage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BWColor {
    White,
    Black,
}

impl BWColor {
    pub fn is_black(self) -> bool {
        self == BWColor::Black
    }

    pub fn inverted(self) -> BWColor {
        match self {
            BWColor::White => BWColor::Black,
            BWColor::Black => BWColor::White,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Connectivity {
    Conn4,
    Conn8,
}

#[derive(Clone, PartialEq, Eq)]
pub struct BinaryImage {
    width: u32,
    height: u32,
    wpl: usize,
    data: Vec<u32>,
}

impl std::fmt::Debug for BinaryImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BinaryImage({}x{})", self.width, self.height)
    }
}

const MSB: u32 = 1 << 31;

impl BinaryImage {
    /// A white image.
    pub fn new(width: u32, height: u32) -> Self {
        let wpl = (width as usize).div_ceil(32);
        Self {
            width,
            height,
            wpl,
            data: vec![0; wpl * height as usize],
        }
    }

    pub fn filled(width: u32, height: u32, color: BWColor) -> Self {
        let mut img = Self::new(width, height);
        if color.is_black() {
            img.fill(BWColor::Black);
        }
        img
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn rect(&self) -> Rect {
        Rect::of_size(self.width, self.height)
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn words_per_line(&self) -> usize {
        self.wpl
    }

    pub fn data(&self) -> &[u32] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u32] {
        &mut self.data
    }

    pub fn line(&self, y: u32) -> &[u32] {
        let start = y as usize * self.wpl;
        &self.data[start..start + self.wpl]
    }

    pub fn line_mut(&mut self, y: u32) -> &mut [u32] {
        let start = y as usize * self.wpl;
        &mut self.data[start..start + self.wpl]
    }

    /// Mask of valid bits in the last word of a line.
    pub fn last_word_mask(&self) -> u32 {
        let rem = self.width % 32;
        if rem == 0 { !0 } else { !0u32 << (32 - rem) }
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> bool {
        let w = self.data[y as usize * self.wpl + (x as usize >> 5)];
        w & (MSB >> (x & 31)) != 0
    }

    /// Like `get`, but returns `outside` for coordinates outside the image.
    #[inline]
    pub fn get_or(&self, x: i64, y: i64, outside: bool) -> bool {
        if x < 0 || y < 0 || x >= self.width as i64 || y >= self.height as i64 {
            outside
        } else {
            self.get(x as u32, y as u32)
        }
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, black: bool) {
        let idx = y as usize * self.wpl + (x as usize >> 5);
        let mask = MSB >> (x & 31);
        if black {
            self.data[idx] |= mask;
        } else {
            self.data[idx] &= !mask;
        }
    }

    pub fn fill(&mut self, color: BWColor) {
        if color.is_black() {
            let last = self.last_word_mask();
            let wpl = self.wpl;
            for line in self.data.chunks_mut(wpl.max(1)) {
                line.fill(!0);
                if let Some(l) = line.last_mut() {
                    *l = last;
                }
            }
        } else {
            self.data.fill(0);
        }
    }

    pub fn fill_rect(&mut self, rect: Rect, color: BWColor) {
        let r = rect.intersect(&self.rect());
        if r.is_empty() {
            return;
        }
        let black = color.is_black();
        for y in r.y..r.bottom() {
            let line = self.line_mut(y as u32);
            set_bit_range(line, r.x as u32, r.right() as u32, black);
        }
    }

    pub fn invert(&mut self) {
        let last = self.last_word_mask();
        let wpl = self.wpl;
        if wpl == 0 {
            return;
        }
        for line in self.data.chunks_mut(wpl) {
            for w in line.iter_mut() {
                *w = !*w;
            }
            if let Some(l) = line.last_mut() {
                *l &= last;
            }
        }
    }

    pub fn inverted(&self) -> Self {
        let mut c = self.clone();
        c.invert();
        c
    }

    pub fn count_black(&self) -> u64 {
        self.data.iter().map(|w| w.count_ones() as u64).sum()
    }

    pub fn count_black_in(&self, rect: Rect) -> u64 {
        let r = rect.intersect(&self.rect());
        if r.is_empty() {
            return 0;
        }
        (r.y..r.bottom())
            .map(|y| count_bits_range(self.line(y as u32), r.x as u32, r.right() as u32) as u64)
            .sum()
    }

    /// Number of black pixels in each line.
    pub fn row_counts(&self) -> Vec<u32> {
        (0..self.height)
            .map(|y| self.line(y).iter().map(|w| w.count_ones()).sum())
            .collect()
    }

    /// Number of black pixels in each column.
    pub fn column_counts(&self) -> Vec<u32> {
        let mut counts = vec![0u32; self.width as usize];
        for y in 0..self.height {
            for (wi, &w) in self.line(y).iter().enumerate() {
                let mut bits = w;
                while bits != 0 {
                    let lz = bits.leading_zeros();
                    counts[wi * 32 + lz as usize] += 1;
                    bits &= !(MSB >> lz);
                }
            }
        }
        counts
    }

    /// Bounding box of pixels of the given color, or `None` if there are none.
    pub fn content_bounding_box(&self, color: BWColor) -> Option<Rect> {
        let img;
        let src = if color.is_black() {
            self
        } else {
            img = self.inverted();
            &img
        };
        let mut top = None;
        let mut bottom = 0;
        let mut left = u32::MAX;
        let mut right = 0u32;
        for y in 0..src.height {
            let line = src.line(y);
            let first = line.iter().position(|&w| w != 0);
            if let Some(fi) = first {
                if top.is_none() {
                    top = Some(y);
                }
                bottom = y;
                let l = fi as u32 * 32 + line[fi].leading_zeros();
                let li = line.iter().rposition(|&w| w != 0).unwrap();
                let r = li as u32 * 32 + 31 - line[li].trailing_zeros();
                left = left.min(l);
                right = right.max(r);
            }
        }
        top.map(|t| Rect::from_ltrb(left as i32, t as i32, right as i32 + 1, bottom as i32 + 1))
    }

    /// Pixels with `gray < threshold` become black (ScanTailor's `BinaryThreshold` semantics).
    pub fn from_gray(gray: &GrayImage, threshold: u8) -> Self {
        Self::from_gray_rect(gray, gray.rect(), threshold)
    }

    pub fn from_gray_rect(gray: &GrayImage, rect: Rect, threshold: u8) -> Self {
        let r = rect.intersect(&gray.rect());
        if r.is_empty() {
            return BinaryImage::new(0, 0);
        }
        let mut out = BinaryImage::new(r.w as u32, r.h as u32);
        let wpl = out.wpl;
        use rayon::prelude::*;
        out.data
            .par_chunks_mut(wpl)
            .enumerate()
            .for_each(|(y, line)| {
                let src = &gray.row((r.y + y as i32) as u32)[r.x as usize..r.right() as usize];
                pack_row(src, line, |v| v < threshold);
            });
        out
    }

    /// Black -> 0, white -> 255.
    pub fn to_gray(&self) -> GrayImage {
        let mut out = GrayImage::new(self.width, self.height);
        for y in 0..self.height {
            let line = self.line(y);
            let row = out.row_mut(y);
            for (x, px) in row.iter_mut().enumerate() {
                *px = if line[x >> 5] & (MSB >> (x & 31)) != 0 {
                    0
                } else {
                    255
                };
            }
        }
        out
    }

    /// Unpacks into one byte per pixel (1 = black).
    pub fn to_bytes(&self) -> Vec<u8> {
        let w = self.width as usize;
        let mut out = vec![0u8; w * self.height as usize];
        for y in 0..self.height as usize {
            let line = self.line(y as u32);
            let row = &mut out[y * w..(y + 1) * w];
            for (x, px) in row.iter_mut().enumerate() {
                *px = ((line[x >> 5] >> (31 - (x & 31))) & 1) as u8;
            }
        }
        out
    }

    /// Packs one byte per pixel (non-zero = black).
    pub fn from_bytes(width: u32, height: u32, bytes: &[u8]) -> Self {
        let mut out = BinaryImage::new(width, height);
        let w = width as usize;
        let wpl = out.wpl;
        if wpl == 0 {
            return out;
        }
        for (y, line) in out.data.chunks_mut(wpl).enumerate() {
            pack_row(&bytes[y * w..(y + 1) * w], line, |v| v != 0);
        }
        out
    }

    fn check_same_size(&self, other: &BinaryImage) {
        assert_eq!(
            self.size(),
            other.size(),
            "binary images must have the same size"
        );
    }

    /// `self = self AND other` (black where both are black).
    pub fn and_assign(&mut self, other: &BinaryImage) {
        self.check_same_size(other);
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d &= *s;
        }
    }

    /// `self = self OR other`.
    pub fn or_assign(&mut self, other: &BinaryImage) {
        self.check_same_size(other);
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d |= *s;
        }
    }

    /// `self = self AND NOT other` (`RopSubtract<RopDst, RopSrc>`).
    pub fn subtract_assign(&mut self, other: &BinaryImage) {
        self.check_same_size(other);
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d &= !*s;
        }
    }

    /// `self = self XOR other`.
    pub fn xor_assign(&mut self, other: &BinaryImage) {
        self.check_same_size(other);
        for (d, s) in self.data.iter_mut().zip(&other.data) {
            *d ^= *s;
        }
    }

    /// Copy of a sub-rectangle (areas outside the image become white).
    pub fn crop(&self, rect: Rect) -> BinaryImage {
        let mut out = BinaryImage::new(rect.w.max(0) as u32, rect.h.max(0) as u32);
        let r = rect.intersect(&self.rect());
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                if self.get(x as u32, y as u32) {
                    out.set((x - rect.x) as u32, (y - rect.y) as u32, true);
                }
            }
        }
        out
    }
}

/// Packs a row of values into MSB-first words, using `pred` to decide black pixels.
fn pack_row<T: Copy>(src: &[T], line: &mut [u32], pred: impl Fn(T) -> bool) {
    for (wi, word) in line.iter_mut().enumerate() {
        let start = wi * 32;
        let end = (start + 32).min(src.len());
        let mut w = 0u32;
        for (i, &v) in src[start..end].iter().enumerate() {
            if pred(v) {
                w |= MSB >> i;
            }
        }
        *word = w;
    }
}

/// Counts set bits of a line in `[x1, x2)`.
pub fn count_bits_range(line: &[u32], x1: u32, x2: u32) -> u32 {
    if x2 <= x1 {
        return 0;
    }
    let first = (x1 >> 5) as usize;
    let last = ((x2 - 1) >> 5) as usize;
    let head_mask = !0u32 >> (x1 & 31);
    let tail_mask = !0u32 << (31 - ((x2 - 1) & 31));
    if first == last {
        return (line[first] & head_mask & tail_mask).count_ones();
    }
    let mut n = (line[first] & head_mask).count_ones();
    for w in &line[first + 1..last] {
        n += w.count_ones();
    }
    n + (line[last] & tail_mask).count_ones()
}

/// Sets or clears bits of a line in `[x1, x2)`.
pub fn set_bit_range(line: &mut [u32], x1: u32, x2: u32, black: bool) {
    if x2 <= x1 {
        return;
    }
    let first = (x1 >> 5) as usize;
    let last = ((x2 - 1) >> 5) as usize;
    let head_mask = !0u32 >> (x1 & 31);
    let tail_mask = !0u32 << (31 - ((x2 - 1) & 31));
    let apply = |w: &mut u32, m: u32| {
        if black {
            *w |= m;
        } else {
            *w &= !m;
        }
    };
    if first == last {
        apply(&mut line[first], head_mask & tail_mask);
        return;
    }
    apply(&mut line[first], head_mask);
    for w in &mut line[first + 1..last] {
        apply(w, !0);
    }
    apply(&mut line[last], tail_mask);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_count() {
        let mut img = BinaryImage::new(70, 3);
        img.set(0, 0, true);
        img.set(69, 2, true);
        img.set(33, 1, true);
        assert!(img.get(0, 0) && img.get(69, 2) && img.get(33, 1));
        assert_eq!(img.count_black(), 3);
        assert_eq!(
            img.content_bounding_box(BWColor::Black),
            Some(Rect::new(0, 0, 70, 3))
        );
    }

    #[test]
    fn fill_and_invert_keep_padding_clear() {
        let mut img = BinaryImage::filled(37, 2, BWColor::Black);
        assert_eq!(img.count_black(), 74);
        img.invert();
        assert_eq!(img.count_black(), 0);
        img.fill_rect(Rect::new(5, 0, 30, 1), BWColor::Black);
        assert_eq!(img.count_black(), 30);
        assert_eq!(img.count_black_in(Rect::new(10, 0, 10, 2)), 10);
        assert_eq!(img.column_counts()[5], 1);
        assert_eq!(img.column_counts()[4], 0);
    }

    #[test]
    fn bit_range_helpers() {
        let mut line = vec![0u32; 3];
        set_bit_range(&mut line, 3, 70, true);
        assert_eq!(count_bits_range(&line, 0, 96), 67);
        assert_eq!(count_bits_range(&line, 31, 33), 2);
        set_bit_range(&mut line, 10, 20, false);
        assert_eq!(count_bits_range(&line, 0, 96), 57);
    }
}

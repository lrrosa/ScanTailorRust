//! 2x downscaling of binary images. Port of `imageproc/ReduceThreshold`.
//!
//! Each destination pixel corresponds to a 2x2 block of source pixels and becomes black if at
//! least `threshold` (1..=4) of them are black.

use crate::binary::BinaryImage;

/// For each pair of horizontally adjacent pixels, combines the 2x2 block formed with the next
/// line and stores the result in the first (higher) bit of the pair.
#[inline]
fn pair_reduce(top: u32, bottom: u32, threshold: u8) -> u32 {
    const HI: u32 = 0xAAAA_AAAA;
    let a = top & HI;
    let b = (top << 1) & HI;
    let c = bottom & HI;
    let d = (bottom << 1) & HI;
    match threshold {
        1 => a | b | c | d,
        2 => (a & b) | (c & d) | ((a | b) & (c | d)),
        3 => (a & b & (c | d)) | (c & d & (a | b)),
        _ => a & b & c & d,
    }
}

/// Gathers bits 31, 29, ..., 1 into a 16-bit MSB-first value.
#[inline]
fn compress_pairs(w: u32) -> u32 {
    let mut r = 0u32;
    let mut bits = w & 0xAAAA_AAAA;
    while bits != 0 {
        let lz = bits.leading_zeros();
        r |= 1 << (15 - lz / 2);
        bits &= !((1u32 << 31) >> lz);
    }
    r
}

/// Reduces the image by a factor of 2 in both directions.
pub fn reduce_threshold(src: &BinaryImage, threshold: u8) -> BinaryImage {
    assert!(
        (1..=4).contains(&threshold),
        "ReduceThreshold: invalid threshold"
    );
    if src.is_empty() {
        return src.clone();
    }
    let dst_w = src.width() / 2;
    let dst_h = src.height() / 2;
    if dst_h == 0 {
        return reduce_line(src, threshold, true);
    } else if dst_w == 0 {
        return reduce_line(src, threshold, false);
    }
    let mut dst = BinaryImage::new(dst_w, dst_h);
    let steps = (dst_w as usize * 2).div_ceil(32);
    let last_mask = dst.last_word_mask();
    for y in 0..dst_h {
        let top = src.line(2 * y);
        let bottom = src.line(2 * y + 1);
        let mut out = vec![0u32; dst.words_per_line()];
        for j in 0..steps {
            let v = compress_pairs(pair_reduce(top[j], bottom[j], threshold));
            if j % 2 == 0 {
                out[j / 2] |= v << 16;
            } else {
                out[j / 2] |= v;
            }
        }
        if let Some(l) = out.last_mut() {
            *l &= last_mask;
        }
        dst.line_mut(y).copy_from_slice(&out);
    }
    dst
}

/// Degenerate case of a single line or column: only the long dimension gets halved.
fn reduce_line(src: &BinaryImage, threshold: u8, horizontal: bool) -> BinaryImage {
    let need = if threshold <= 2 { 1 } else { 2 };
    if horizontal {
        let w = (src.width() / 2).max(1);
        let mut dst = BinaryImage::new(w, 1);
        for x in 0..w {
            let n = (0..2)
                .filter(|i| src.get_or((2 * x + i) as i64, 0, false))
                .count();
            dst.set(x, 0, n >= need);
        }
        dst
    } else {
        let h = (src.height() / 2).max(1);
        let mut dst = BinaryImage::new(1, h);
        for y in 0..h {
            let n = (0..2)
                .filter(|i| src.get_or(0, (2 * y + i) as i64, false))
                .count();
            dst.set(0, y, n >= need);
        }
        dst
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_brute_force() {
        let mut img = BinaryImage::new(77, 9);
        for y in 0..9 {
            for x in 0..77 {
                if (x * 7 + y * 13) % 5 < 2 {
                    img.set(x, y, true);
                }
            }
        }
        for t in 1..=4u8 {
            let r = reduce_threshold(&img, t);
            assert_eq!(r.size(), (38, 4));
            for y in 0..4 {
                for x in 0..38 {
                    let n = [(0, 0), (1, 0), (0, 1), (1, 1)]
                        .iter()
                        .filter(|(dx, dy)| img.get(2 * x + dx, 2 * y + dy))
                        .count() as u8;
                    assert_eq!(r.get(x, y), n >= t, "t={t} x={x} y={y}");
                }
            }
        }
    }
}

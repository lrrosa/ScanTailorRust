//! Morphological operations with rectangular structuring elements ("bricks").
//! Port of the brick operations from `imageproc/Morphology` (binary and grayscale).
//!
//! All operations are separable and run in O(1) per pixel regardless of the brick size
//! (sliding counts for binary images, monotonic queues for grayscale ones).

use std::collections::VecDeque;

use rayon::prelude::*;

use crate::binary::{BWColor, BinaryImage};
use crate::gray::GrayImage;

/// Window extents of a brick of `size` around the origin: `(before, after)` for erosion.
/// Dilation uses the mirrored extents so that opening/closing are idempotent even for even sizes.
fn extents(size: u32) -> (usize, usize) {
    let size = size.max(1) as usize;
    let before = size / 2;
    (before, size - 1 - before)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Erode,
    Dilate,
}

/// One-dimensional pass over each row (`horizontal`) or column of a byte image (1 = black).
fn binary_pass(
    src: &[u8],
    w: usize,
    h: usize,
    size: u32,
    horizontal: bool,
    op: BinOp,
    outside: u8,
) -> Vec<u8> {
    let (before, after) = extents(size);
    let (lo, hi) = if op == BinOp::Erode {
        (before, after)
    } else {
        (after, before)
    };
    let win = lo + hi + 1;
    let decide = |count: usize| -> u8 {
        match op {
            BinOp::Erode => (count == win) as u8,
            BinOp::Dilate => (count > 0) as u8,
        }
    };
    let mut dst = vec![0u8; w * h];
    if horizontal {
        dst.par_chunks_mut(w.max(1))
            .enumerate()
            .for_each(|(y, out)| {
                let row = &src[y * w..(y + 1) * w];
                let at = |i: isize| -> usize {
                    if i < 0 || i >= w as isize {
                        outside as usize
                    } else {
                        row[i as usize] as usize
                    }
                };
                let mut count: usize = (-(lo as isize)..=hi as isize).map(at).sum();
                for (x, o) in out.iter_mut().enumerate() {
                    *o = decide(count);
                    count += at(x as isize + hi as isize + 1);
                    count -= at(x as isize - lo as isize);
                }
            });
    } else {
        // Process all columns at once, sliding a window of rows.
        let at_row = |r: isize, x: usize| -> usize {
            if r < 0 || r >= h as isize {
                outside as usize
            } else {
                src[r as usize * w + x] as usize
            }
        };
        let mut counts = vec![0usize; w];
        for r in -(lo as isize)..=hi as isize {
            for (x, c) in counts.iter_mut().enumerate() {
                *c += at_row(r, x);
            }
        }
        for y in 0..h {
            let out = &mut dst[y * w..(y + 1) * w];
            for x in 0..w {
                out[x] = decide(counts[x]);
            }
            let add = y as isize + hi as isize + 1;
            let sub = y as isize - lo as isize;
            for (x, c) in counts.iter_mut().enumerate() {
                *c += at_row(add, x);
                *c -= at_row(sub, x);
            }
        }
    }
    dst
}

/// Both passes of one operation over a byte image (1 = black).
fn binary_brick_bytes(
    bytes: Vec<u8>,
    w: usize,
    h: usize,
    size: (u32, u32),
    op: BinOp,
    outside: u8,
) -> Vec<u8> {
    let tmp = if size.0 > 1 {
        binary_pass(&bytes, w, h, size.0, true, op, outside)
    } else {
        bytes
    };
    if size.1 > 1 {
        binary_pass(&tmp, w, h, size.1, false, op, outside)
    } else {
        tmp
    }
}

fn binary_brick(
    src: &BinaryImage,
    size: (u32, u32),
    op: BinOp,
    surroundings: BWColor,
) -> BinaryImage {
    if src.is_empty() {
        return src.clone();
    }
    let (w, h) = (src.width() as usize, src.height() as usize);
    let out = binary_brick_bytes(
        src.to_bytes(),
        w,
        h,
        size,
        op,
        surroundings.is_black() as u8,
    );
    BinaryImage::from_bytes(src.width(), src.height(), &out)
}

/// Pads a row-major image by `(px, py)` on every side with `fill`.
fn pad<T: Copy>(data: &[T], w: usize, h: usize, px: usize, py: usize, fill: T) -> Vec<T> {
    let pw = w + 2 * px;
    let mut out = vec![fill; pw * (h + 2 * py)];
    for y in 0..h {
        let o = (y + py) * pw + px;
        out[o..o + w].copy_from_slice(&data[y * w..(y + 1) * w]);
    }
    out
}

/// The inverse of [`pad`].
fn unpad<T: Copy>(data: &[T], w: usize, h: usize, px: usize, py: usize) -> Vec<T> {
    let pw = w + 2 * px;
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let o = (y + py) * pw + px;
        out.extend_from_slice(&data[o..o + w]);
    }
    out
}

/// Two operations in a row (an opening or a closing). As in the original (`extendByBrick`),
/// the first one is computed over the image extended by the brick size, so that the second
/// one sees what the first produced outside the image, given its surroundings.
fn binary_composite(
    src: &BinaryImage,
    size: (u32, u32),
    ops: [BinOp; 2],
    surroundings: BWColor,
) -> BinaryImage {
    if src.is_empty() {
        return src.clone();
    }
    let size = (size.0.max(1), size.1.max(1));
    let (w, h) = (src.width() as usize, src.height() as usize);
    let (px, py) = (size.0 as usize, size.1 as usize);
    let (pw, ph) = (w + 2 * px, h + 2 * py);
    let outside = surroundings.is_black() as u8;
    let padded = pad(&src.to_bytes(), w, h, px, py, outside);
    let first = binary_brick_bytes(padded, pw, ph, size, ops[0], outside);
    let second = binary_brick_bytes(first, pw, ph, size, ops[1], outside);
    BinaryImage::from_bytes(src.width(), src.height(), &unpad(&second, w, h, px, py))
}

/// Black areas shrink. Pixels outside the image are assumed to be `surroundings`.
pub fn erode_brick(src: &BinaryImage, size: (u32, u32), surroundings: BWColor) -> BinaryImage {
    binary_brick(src, size, BinOp::Erode, surroundings)
}

/// Black areas grow. Pixels outside the image are assumed to be `surroundings`.
pub fn dilate_brick(src: &BinaryImage, size: (u32, u32), surroundings: BWColor) -> BinaryImage {
    binary_brick(src, size, BinOp::Dilate, surroundings)
}

/// Erosion followed by dilation: removes black features smaller than the brick.
pub fn open_brick(src: &BinaryImage, size: (u32, u32), surroundings: BWColor) -> BinaryImage {
    binary_composite(src, size, [BinOp::Erode, BinOp::Dilate], surroundings)
}

/// Dilation followed by erosion: fills white gaps smaller than the brick.
pub fn close_brick(src: &BinaryImage, size: (u32, u32), surroundings: BWColor) -> BinaryImage {
    binary_composite(src, size, [BinOp::Dilate, BinOp::Erode], surroundings)
}

/// Sliding minimum (`is_min`) or maximum over `[i - lo, i + hi]`, with out-of-range = `outside`.
fn minmax_1d(src: &[u8], dst: &mut [u8], lo: usize, hi: usize, outside: u8, is_min: bool) {
    // What lies further than the length of the line is `outside` for every pixel of it: a brick
    // of any size costs no more than one that covers the line.
    let (lo, hi) = (lo.min(src.len()), hi.min(src.len()));
    let n = src.len() as isize;
    let val = |i: isize| {
        if i < 0 || i >= n {
            outside
        } else {
            src[i as usize]
        }
    };
    let better = |a: u8, b: u8| if is_min { a <= b } else { a >= b };
    let mut q: VecDeque<(isize, u8)> = VecDeque::new();
    let push = |q: &mut VecDeque<(isize, u8)>, i: isize| {
        let v = val(i);
        while let Some(&(_, bv)) = q.back() {
            if better(v, bv) {
                q.pop_back();
            } else {
                break;
            }
        }
        q.push_back((i, v));
    };
    for i in -(lo as isize)..=(hi as isize) {
        push(&mut q, i);
    }
    for (i, out) in dst.iter_mut().enumerate() {
        let i = i as isize;
        while let Some(&(fi, _)) = q.front() {
            if fi < i - lo as isize {
                q.pop_front();
            } else {
                break;
            }
        }
        *out = q.front().map(|&(_, v)| v).unwrap_or(outside);
        push(&mut q, i + hi as isize + 1);
    }
}

/// Grayscale operations, with ScanTailor's convention (dark = foreground): dilation spreads
/// darker pixels (minimum filter, `dilateGray`), erosion spreads lighter ones (maximum
/// filter, `erodeGray`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum GrayOp {
    Erode,
    Dilate,
}

/// One operation over a row-major byte image.
fn gray_brick_bytes(
    mut tmp: Vec<u8>,
    w: usize,
    h: usize,
    size: (u32, u32),
    op: GrayOp,
    outside: u8,
) -> Vec<u8> {
    let is_min = op == GrayOp::Dilate;
    // Dilation uses the mirrored extents, like the binary operations.
    let window = |size: u32| {
        let (b, a) = extents(size);
        if op == GrayOp::Erode { (b, a) } else { (a, b) }
    };
    if size.0 > 1 {
        let (lo, hi) = window(size.0);
        let input = tmp.clone();
        tmp.par_chunks_mut(w)
            .zip(input.par_chunks(w))
            .for_each(|(out, row)| {
                minmax_1d(row, out, lo, hi, outside, is_min);
            });
    }
    if size.1 > 1 {
        let (lo, hi) = window(size.1);
        let cols: Vec<Vec<u8>> = (0..w)
            .into_par_iter()
            .map(|x| {
                let col: Vec<u8> = (0..h).map(|y| tmp[y * w + x]).collect();
                let mut out = vec![0u8; h];
                minmax_1d(&col, &mut out, lo, hi, outside, is_min);
                out
            })
            .collect();
        for (x, col) in cols.iter().enumerate() {
            for (y, &v) in col.iter().enumerate() {
                tmp[y * w + x] = v;
            }
        }
    }
    tmp
}

fn gray_brick(src: &GrayImage, size: (u32, u32), op: GrayOp, surroundings: u8) -> GrayImage {
    if src.is_empty() {
        return src.clone();
    }
    let (w, h) = (src.width() as usize, src.height() as usize);
    let out = gray_brick_bytes(src.data().to_vec(), w, h, size, op, surroundings);
    GrayImage::from_raw(src.width(), src.height(), out)
}

/// See [`binary_composite`].
fn gray_composite(
    src: &GrayImage,
    size: (u32, u32),
    ops: [GrayOp; 2],
    surroundings: u8,
) -> GrayImage {
    if src.is_empty() {
        return src.clone();
    }
    let size = (size.0.max(1), size.1.max(1));
    let (w, h) = (src.width() as usize, src.height() as usize);
    let (px, py) = (size.0 as usize, size.1 as usize);
    let (pw, ph) = (w + 2 * px, h + 2 * py);
    let padded = pad(src.data(), w, h, px, py, surroundings);
    let first = gray_brick_bytes(padded, pw, ph, size, ops[0], surroundings);
    let second = gray_brick_bytes(first, pw, ph, size, ops[1], surroundings);
    GrayImage::from_raw(src.width(), src.height(), unpad(&second, w, h, px, py))
}

/// Spreads lighter pixels over the brick (maximum filter), ScanTailor's `erodeGray`.
pub fn erode_gray(src: &GrayImage, size: (u32, u32), surroundings: u8) -> GrayImage {
    gray_brick(src, size, GrayOp::Erode, surroundings)
}

/// Spreads darker pixels over the brick (minimum filter), ScanTailor's `dilateGray`.
pub fn dilate_gray(src: &GrayImage, size: (u32, u32), surroundings: u8) -> GrayImage {
    gray_brick(src, size, GrayOp::Dilate, surroundings)
}

/// Removes dark areas smaller than the brick (`openGray`: erosion, then dilation).
pub fn open_gray(src: &GrayImage, size: (u32, u32), surroundings: u8) -> GrayImage {
    gray_composite(src, size, [GrayOp::Erode, GrayOp::Dilate], surroundings)
}

/// Removes light areas smaller than the brick (`closeGray`: dilation, then erosion).
pub fn close_gray(src: &GrayImage, size: (u32, u32), surroundings: u8) -> GrayImage {
    gray_composite(src, size, [GrayOp::Dilate, GrayOp::Erode], surroundings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::Rect;

    #[test]
    fn open_removes_small_keeps_big() {
        let mut img = BinaryImage::new(100, 60);
        img.fill_rect(Rect::new(10, 10, 50, 20), BWColor::Black);
        img.fill_rect(Rect::new(80, 40, 3, 3), BWColor::Black);
        let opened = open_brick(&img, (5, 5), BWColor::White);
        assert_eq!(opened.count_black(), 50 * 20);
        assert!(!opened.get(81, 41));
    }

    #[test]
    fn erode_dilate_extents() {
        let mut img = BinaryImage::new(30, 30);
        img.set(15, 15, true);
        let d = dilate_brick(&img, (3, 5), BWColor::White);
        assert_eq!(d.count_black(), 15);
        assert_eq!(
            d.content_bounding_box(BWColor::Black),
            Some(Rect::new(14, 13, 3, 5))
        );
        let e = erode_brick(&d, (3, 5), BWColor::White);
        assert_eq!(e.count_black(), 1);
        assert!(e.get(15, 15));
    }

    #[test]
    fn surroundings_matter() {
        let img = BinaryImage::filled(10, 10, BWColor::Black);
        assert_eq!(erode_brick(&img, (3, 3), BWColor::White).count_black(), 64);
        assert_eq!(erode_brick(&img, (3, 3), BWColor::Black).count_black(), 100);
    }

    /// A brick larger than the image gives the extreme of all of it and of the surroundings,
    /// and takes no longer than one of its size.
    #[test]
    fn gray_bricks_larger_than_the_image() {
        let mut img = GrayImage::filled(9, 7, 100);
        img.set(2, 3, 40);
        img.set(8, 0, 200);
        for size in [19, 1000, u32::MAX - 1, u32::MAX] {
            let max = |outside| erode_gray(&img, (size, size), outside);
            assert_eq!(max(0), GrayImage::filled(9, 7, 200), "{size}");
            assert_eq!(max(230), GrayImage::filled(9, 7, 230), "{size}");
            let min = |outside| dilate_gray(&img, (size, size), outside);
            assert_eq!(min(255), GrayImage::filled(9, 7, 40), "{size}");
            assert_eq!(min(10), GrayImage::filled(9, 7, 10), "{size}");
        }
        // Along one axis only.
        let rows = erode_gray(&img, (u32::MAX, 1), 0);
        assert_eq!(rows.row(0), [200; 9]);
        assert_eq!(rows.row(3), [100; 9]);
    }

    #[test]
    fn opening_with_black_surroundings_keeps_white_borders() {
        // The surroundings only matter where black touches the border.
        let img = BinaryImage::new(300, 200);
        assert_eq!(open_brick(&img, (200, 14), BWColor::Black).count_black(), 0);
        assert_eq!(open_brick(&img, (14, 300), BWColor::Black).count_black(), 0);
        // A band along the left edge, too narrow for the brick on its own, is kept because
        // the brick fits when it extends outside the image.
        let mut img = BinaryImage::new(300, 200);
        img.fill_rect(Rect::new(0, 0, 10, 200), BWColor::Black);
        img.fill_rect(Rect::new(100, 50, 10, 100), BWColor::Black);
        let o = open_brick(&img, (14, 300), BWColor::Black);
        assert_eq!(o.count_black(), 10 * 200);
        assert_eq!(open_brick(&img, (14, 300), BWColor::White).count_black(), 0);
    }

    #[test]
    fn closing_with_white_surroundings_keeps_black_at_borders() {
        let mut img = BinaryImage::new(50, 50);
        img.fill_rect(Rect::new(0, 10, 50, 3), BWColor::Black);
        let c = close_brick(&img, (9, 9), BWColor::White);
        assert_eq!(c, img);
    }

    #[test]
    fn gray_conventions() {
        // Dilation spreads darker pixels, erosion lighter ones (ScanTailor's convention).
        let mut g = GrayImage::filled(20, 20, 200);
        g.set(10, 10, 10);
        assert_eq!(dilate_gray(&g, (3, 3), 255).get(9, 9), 10);
        assert_eq!(dilate_gray(&g, (3, 3), 255).get(12, 12), 200);
        assert_eq!(erode_gray(&g, (3, 3), 255).get(10, 10), 200);
        // Opening removes dark features smaller than the brick (text lines when estimating the
        // background), closing removes light ones.
        let mut lines = GrayImage::filled(40, 40, 220);
        for x in 5..35 {
            for y in 18..21 {
                lines.set(x, y, 30);
            }
        }
        let o = open_gray(&lines, (1, 7), 0x00);
        assert!((0..40).all(|y| o.get(20, y) == 220));
        assert_eq!(close_gray(&lines, (1, 7), 0xff), lines);
        let c = close_gray(&GrayImage::filled(20, 20, 100), (1, 7), 0);
        assert_eq!(c.get(5, 10), 100);
    }
}

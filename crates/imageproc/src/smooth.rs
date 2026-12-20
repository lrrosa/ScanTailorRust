//! The morphology of scantailor-experimental's black-and-white output: `smoothToGrayscale()`,
//! a Savitzky-Golay smoothing of the gray page before its threshold, and
//! `morphologicalSmoothInPlace()`, which smooths the edges of the letters after it. The page is
//! enlarged three times (`binarizeScale3x()`, the Scale3x rules), opened and closed with a
//! square brick, its stairs of pixels taken away by hit-miss patterns (`hitMissReplaceInPlace()`
//! with ScanTailor's patterns, in the four directions), and reduced again by a majority of each
//! 3 x 3 block (`binarizeScale3xReduce()`).
//!
//! Its strength is the fork's morphology coefficient, from 0 to 1: the window and the degree of
//! the smoothing and the size of the brick grow with it and with the resolution. The fork guesses
//! the resolution from the size of the page; here it is the page's.

use rayon::prelude::*;

use crate::binary::{BWColor, BinaryImage};
use crate::filters::sav_gol;
use crate::geom::Rect;
use crate::gray::GrayImage;
use crate::morphology::{close_brick, open_brick};

/// Rows of the page smoothed at a time, and the rows around them that are looked at too.
const BAND: u32 = 128;
const MARGIN: u32 = 16;

/// `smoothToGrayscale()`: the gray page at `dpi`, smoothed before its threshold with the
/// strength `coef` (0 to 1).
pub fn smooth_gray(gray: &GrayImage, coef: f64, dpi: u32) -> GrayImage {
    let (coef, dpi_k) = (coef.clamp(0.0, 1.0) as f32, dpi as f32 / 300.0);
    let window = (2.0 + coef * (1.85 + 3.6 * dpi_k)) as usize;
    let degree = (1.0 + coef * (2.25 + 0.55 * dpi_k)) as usize;
    sav_gol(gray, window, degree).unwrap_or_else(|| gray.clone())
}

/// `morphologicalSmoothInPlace()`: the edges of the black of `img`, a page at `dpi`, smoothed
/// with the strength `coef` (0 to 1). Done in bands of rows, in parallel.
pub fn smooth_edges(img: &mut BinaryImage, coef: f64, dpi: u32) {
    let (w, h) = img.size();
    if w == 0 || h == 0 {
        return;
    }
    let sized = (coef.clamp(0.0, 1.0) * dpi as f64 / 300.0 + 0.5) as u32;
    let brick = 3 + 2 * sized;
    let patterns = patterns();
    let bands: Vec<(u32, u32)> = (0..h)
        .step_by(BAND as usize)
        .map(|y0| (y0, (y0 + BAND).min(h)))
        .collect();
    let src = &*img;
    let done: Vec<BinaryImage> = bands
        .par_iter()
        .map(|&(y0, y1)| {
            let (a, b) = (y0.saturating_sub(MARGIN), (y1 + MARGIN).min(h));
            let part = src.crop(Rect::new(0, a as i32, w as i32, (b - a) as i32));
            let mut x3 = scale3x(&part);
            x3 = open_brick(&x3, (brick, brick), BWColor::White);
            x3 = close_brick(&x3, (brick, brick), BWColor::White);
            for (pattern, pw, ph) in &patterns {
                hit_miss_replace(&mut x3, BWColor::White, pattern, *pw, *ph);
            }
            reduce3x(&x3).crop(Rect::new(0, (y0 - a) as i32, w as i32, (y1 - y0) as i32))
        })
        .collect();
    for ((y0, _), band) in bands.into_iter().zip(done) {
        for y in 0..band.height() {
            img.line_mut(y0 + y).copy_from_slice(band.line(y));
        }
    }
}

/// The patterns of `morphologicalSmoothInPlace()`, each in the four directions: the small
/// black bumps taken away first, then the notches filled.
fn patterns() -> Vec<(Vec<u8>, usize, usize)> {
    const PATTERNS: [(&str, usize, usize); 6] = [
        ("XXX -    ", 3, 3),
        ("X ?X  X- X- X  X ?", 3, 6),
        ("X ?X ?X  X- X- X- X  X ?X ?", 3, 9),
        ("XX?XX?XX X+ X+ X+ XX XX?XX?", 3, 9),
        ("XX?XX X+ X+ XX XX?", 3, 6),
        ("   X+XXXX", 3, 3),
    ];
    let mut out = Vec::new();
    for (p, w, h) in PATTERNS {
        let p0: Vec<u8> = p.bytes().collect();
        assert_eq!(p0.len(), w * h);
        // Clockwise.
        let mut p90 = vec![b'?'; w * h];
        let mut p180 = vec![b'?'; w * h];
        let mut p270 = vec![b'?'; w * h];
        for y in 0..h {
            for x in 0..w {
                let c = p0[y * w + x];
                p90[x * h + (h - 1 - y)] = c;
                p180[(h - 1 - y) * w + (w - 1 - x)] = c;
                p270[(w - 1 - x) * h + y] = c;
            }
        }
        out.extend([(p0, w, h), (p90, h, w), (p180, w, h), (p270, h, w)]);
    }
    out
}

/// `binarizeScale3x()`: `src` three times larger by the Scale3x rules, which keep diagonal
/// edges diagonal.
pub fn scale3x(src: &BinaryImage) -> BinaryImage {
    let (w, h) = src.size();
    let mut out = BinaryImage::new(w * 3, h * 3);
    if w == 0 || h == 0 {
        return out;
    }
    let rows: Vec<Vec<u32>> = (0..h)
        .into_par_iter()
        .map(|y| {
            let mut band = BinaryImage::new(w * 3, 3);
            let (y0, y2) = (y.saturating_sub(1), (y + 1).min(h - 1));
            for x in 0..w {
                let (x0, x2) = (x.saturating_sub(1), (x + 1).min(w - 1));
                let g = |xx: u32, yy: u32| src.get(xx, yy);
                let (a, b, c) = (g(x0, y0), g(x, y0), g(x2, y0));
                let (d, e, f) = (g(x0, y), g(x, y), g(x2, y));
                let (gg, hh, i) = (g(x0, y2), g(x, y2), g(x2, y2));
                let r = if b != hh && d != f {
                    [
                        [
                            if d == b { d } else { e },
                            if (d == b && e != c) || (f == b && e != a) {
                                b
                            } else {
                                e
                            },
                            if f == b { f } else { e },
                        ],
                        [
                            if (d == b && e != gg) || (d == hh && e != a) {
                                d
                            } else {
                                e
                            },
                            e,
                            if (f == b && e != i) || (f == hh && e != c) {
                                f
                            } else {
                                e
                            },
                        ],
                        [
                            if d == hh { d } else { e },
                            if (d == hh && e != i) || (f == hh && e != gg) {
                                hh
                            } else {
                                e
                            },
                            if f == hh { f } else { e },
                        ],
                    ]
                } else {
                    [[e; 3]; 3]
                };
                for (dy, row) in r.iter().enumerate() {
                    for (dx, &v) in row.iter().enumerate() {
                        if v {
                            band.set(x * 3 + dx as u32, dy as u32, true);
                        }
                    }
                }
            }
            band.data().to_vec()
        })
        .collect();
    let wpl = out.words_per_line();
    for (y, words) in rows.into_iter().enumerate() {
        out.data_mut()[y * 3 * wpl..(y * 3 + 3) * wpl].copy_from_slice(&words);
    }
    out
}

/// `binarizeScale3xReduce()`: `src` three times smaller, each pixel black where most of its
/// 3 x 3 block is (past the edges, the edge pixels again).
pub fn reduce3x(src: &BinaryImage) -> BinaryImage {
    let (w, h) = src.size();
    let (w3, h3) = (w.div_ceil(3), h.div_ceil(3));
    let mut out = BinaryImage::new(w3, h3);
    if w == 0 || h == 0 {
        return out;
    }
    let wpl = out.words_per_line();
    out.data_mut()
        .par_chunks_mut(wpl)
        .enumerate()
        .for_each(|(y, line)| {
            let yy = y as u32 * 3;
            let ys = [yy, (yy + 1).min(h - 1), (yy + 2).min(h - 1)];
            // Past the bottom, the first row of the block, as the fork has it.
            let ys = ys.map(|r| if r >= h { yy } else { r });
            for x in 0..w3 {
                let xx = x * 3;
                let xs = [xx, (xx + 1).min(w - 1), (xx + 2).min(w - 1)];
                let black = ys
                    .iter()
                    .flat_map(|&r| xs.iter().map(move |&c| (c, r)))
                    .filter(|&(c, r)| src.get(c, r))
                    .count();
                if black > 4 {
                    line[x as usize >> 5] |= 0x8000_0000 >> (x & 31);
                }
            }
        });
    out
}

/// The words of row `y` of `img` moved so that bit `x` is the pixel `x + dx` of the row: `outside`
/// past its ends and for a row outside the image. The bits past the width are kept zero.
fn shifted(img: &BinaryImage, y: i64, dx: i64, outside: bool, out: &mut [u32]) {
    let wpl = img.words_per_line();
    let fill = if outside { !0u32 } else { 0 };
    if y < 0 || y >= img.height() as i64 {
        out.fill(fill);
    } else {
        let line = img.line(y as u32);
        let last = img.last_word_mask();
        let word = |k: i64| -> u32 {
            if k < 0 || k >= wpl as i64 {
                fill
            } else if k as usize == wpl - 1 {
                (line[k as usize] & last) | (fill & !last)
            } else {
                line[k as usize]
            }
        };
        for (i, o) in out.iter_mut().enumerate() {
            let s = i as i64 * 32 + dx;
            let (k, bit) = (s.div_euclid(32), s.rem_euclid(32) as u32);
            *o = if bit == 0 {
                word(k)
            } else {
                (word(k) << bit) | (word(k + 1) >> (32 - bit))
            };
        }
    }
    if let Some(l) = out.last_mut() {
        *l &= img.last_word_mask();
    }
}

/// `hitMissReplaceInPlace()`: where `pattern` (`pw` x `ph`) matches `img`, its `-` pixels made
/// white and its `+` pixels black. `X` is a black pixel, a space a white one, `?` either;
/// `surroundings` is the color outside the image.
pub fn hit_miss_replace(
    img: &mut BinaryImage,
    surroundings: BWColor,
    pattern: &[u8],
    pw: usize,
    ph: usize,
) {
    // The origin on the first replacement, so that a match partly outside the image is found.
    let Some(origin) = pattern.iter().position(|&c| c == b'-' || c == b'+') else {
        return;
    };
    let (ox, oy) = ((origin % pw) as i64, (origin / pw) as i64);
    let (mut hits, mut misses, mut to_black, mut to_white) = (vec![], vec![], vec![], vec![]);
    for y in 0..ph {
        for x in 0..pw {
            let at = (x as i64 - ox, y as i64 - oy);
            match pattern[y * pw + x] {
                b'X' => hits.push(at),
                b'-' => {
                    hits.push(at);
                    to_white.push(at);
                }
                b' ' => misses.push(at),
                b'+' => {
                    misses.push(at);
                    to_black.push(at);
                }
                _ => {}
            }
        }
    }
    let outside = surroundings.is_black();
    let (w, h) = img.size();
    let wpl = img.words_per_line();
    let mut matches = BinaryImage::new(w, h);
    let last = img.last_word_mask();
    {
        let src = &*img;
        matches
            .data_mut()
            .par_chunks_mut(wpl.max(1))
            .enumerate()
            .for_each(|(y, acc)| {
                acc.fill(!0);
                if let Some(l) = acc.last_mut() {
                    *l &= last;
                }
                let mut buf = vec![0u32; wpl];
                for &(dx, dy) in &hits {
                    shifted(src, y as i64 + dy, dx, outside, &mut buf);
                    acc.iter_mut().zip(&buf).for_each(|(a, b)| *a &= b);
                }
                for &(dx, dy) in &misses {
                    shifted(src, y as i64 + dy, dx, outside, &mut buf);
                    acc.iter_mut().zip(&buf).for_each(|(a, b)| *a &= !b);
                }
            });
    }
    if matches.count_black() == 0 {
        return;
    }
    // img(x + ox, y + oy) changes where matches(x, y) is black.
    img.data_mut()
        .par_chunks_mut(wpl.max(1))
        .enumerate()
        .for_each(|(y, line)| {
            let mut buf = vec![0u32; wpl];
            for &(dx, dy) in &to_black {
                shifted(&matches, y as i64 - dy, -dx, false, &mut buf);
                line.iter_mut().zip(&buf).for_each(|(a, b)| *a |= b);
            }
            for &(dx, dy) in &to_white {
                shifted(&matches, y as i64 - dy, -dx, false, &mut buf);
                line.iter_mut().zip(&buf).for_each(|(a, b)| *a &= !b);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_rows(rows: &[&str]) -> BinaryImage {
        let mut img = BinaryImage::new(rows[0].len() as u32, rows.len() as u32);
        for (y, r) in rows.iter().enumerate() {
            for (x, c) in r.bytes().enumerate() {
                img.set(x as u32, y as u32, c == b'#');
            }
        }
        img
    }

    fn rows(img: &BinaryImage) -> Vec<String> {
        (0..img.height())
            .map(|y| {
                (0..img.width())
                    .map(|x| if img.get(x, y) { '#' } else { '.' })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_bump_on_an_edge_is_taken_away() {
        // "XXX / - / " : a lone pixel on a straight black edge.
        let mut img = from_rows(&["......", "######", "..#...", "......"]);
        let (p, w, h) = (b"XXX -    ".to_vec(), 3, 3);
        // As the pattern is, upside down: the edge above the bump.
        hit_miss_replace(&mut img, BWColor::White, &p, w, h);
        assert_eq!(rows(&img), ["......", "######", "......", "......"]);
        // A pixel that is not a bump stays.
        let mut img = from_rows(&["......", "######", "..##..", "......"]);
        hit_miss_replace(&mut img, BWColor::White, &p, w, h);
        assert_eq!(rows(&img)[2], "..##..");
    }

    #[test]
    fn matches_cross_the_words_and_the_edges() {
        // Bumps at both sides of a word boundary, and at the edges of an image of 70 pixels.
        let mut img = BinaryImage::new(70, 3);
        for x in 0..70 {
            img.set(x, 0, true);
        }
        for x in [0, 31, 64, 69] {
            img.set(x, 1, true);
        }
        let (p, w, h) = (b"XXX -    ".to_vec(), 3, 3);
        hit_miss_replace(&mut img, BWColor::White, &p, w, h);
        // At the edges the pattern does not fit: white surroundings are no hits.
        let row1: Vec<u32> = (0..70).filter(|&x| img.get(x, 1)).collect();
        assert_eq!(row1, [0, 69]);
        // A bump on the top row: its edge is outside, a hit only on black surroundings.
        let mut img = BinaryImage::new(70, 3);
        img.set(10, 0, true);
        hit_miss_replace(&mut img, BWColor::White, &p, w, h);
        assert!(img.get(10, 0));
        hit_miss_replace(&mut img, BWColor::Black, &p, w, h);
        assert!(!img.get(10, 0));
    }

    #[test]
    fn the_patterns_turn_in_four_directions() {
        let p = patterns();
        assert_eq!(p.len(), 24);
        // "XXX / - / " turned clockwise: the edge on the right.
        assert_eq!(p[1].0, b"  X -X  X".to_vec());
        assert_eq!(p[2].0, b"    - XXX".to_vec());
        assert_eq!(p[3].0, b"X  X- X  ".to_vec());
    }

    #[test]
    fn scaling_three_times_and_back_keeps_the_page() {
        let img = from_rows(&[
            "..........",
            ".####.....",
            ".####..#..",
            ".####.###.",
            "......#...",
        ]);
        let x3 = scale3x(&img);
        assert_eq!(x3.size(), (30, 15));
        // The inside stays, the corners of the square are cut, the paper stays white.
        assert!(x3.get(7, 7) && x3.get(4, 4) && !x3.get(3, 3) && !x3.get(15, 3));
        assert_eq!(rows(&reduce3x(&x3)), rows(&img));
    }

    #[test]
    fn smoothing_takes_away_stairs_and_specks() {
        // A thick slanted bar with jagged edges, at 300 DPI, and a speck.
        let mut img = BinaryImage::new(200, 200);
        for y in 20..180u32 {
            let x0 = 40 + y / 4;
            for x in x0..x0 + 30 {
                img.set(x, y, true);
            }
        }
        img.set(150, 30, true);
        let before = img.count_black();
        smooth_edges(&mut img, 1.0, 300);
        assert!(!img.get(150, 30), "the speck stays");
        let after = img.count_black();
        assert!(
            (after as f64 - before as f64).abs() < before as f64 * 0.03,
            "{before} -> {after}"
        );
        // The middle of the bar stays black, the paper white.
        assert!(img.get(40 + 100 / 4 + 15, 100) && !img.get(10, 100));
    }

    #[test]
    fn the_gray_is_smoothed_more_when_stronger() {
        let mut g = GrayImage::filled(64, 64, 255);
        for y in 0..64 {
            for x in 0..64 {
                if (x + y) % 2 == 0 {
                    g.set(x, y, 0);
                }
            }
        }
        let spread = |g: &GrayImage| {
            let d = g.data();
            *d.iter().max().unwrap() as i32 - *d.iter().min().unwrap() as i32
        };
        let weak = smooth_gray(&g, 0.0, 300);
        let strong = smooth_gray(&g, 1.0, 300);
        assert_eq!(weak.data(), g.data());
        assert!(spread(&strong) < spread(&g) / 2, "{}", spread(&strong));
    }
}

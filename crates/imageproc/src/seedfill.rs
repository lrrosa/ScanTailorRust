//! Morphological reconstruction. Port of `imageproc/SeedFill` (binary) and the grayscale seed
//! fill used by background estimation.

use std::collections::VecDeque;

use crate::binary::{BinaryImage, Connectivity};
use crate::gray::GrayImage;

const N4: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
const N8: [(i32, i32); 8] = [
    (-1, 0),
    (1, 0),
    (0, -1),
    (0, 1),
    (-1, -1),
    (1, -1),
    (-1, 1),
    (1, 1),
];

pub(crate) fn neighbours(conn: Connectivity) -> &'static [(i32, i32)] {
    match conn {
        Connectivity::Conn4 => &N4,
        Connectivity::Conn8 => &N8,
    }
}

/// Black pixels of `mask` that are connected to a black pixel of `seed` (which is also black in
/// `mask`). `seedFill(seed, mask, conn)`.
pub fn seed_fill(seed: &BinaryImage, mask: &BinaryImage, conn: Connectivity) -> BinaryImage {
    assert_eq!(seed.size(), mask.size(), "seed_fill: size mismatch");
    let (w, h) = (mask.width() as i32, mask.height() as i32);
    let m = mask.to_bytes();
    let s = seed.to_bytes();
    let mut out = vec![0u8; m.len()];
    let mut queue: VecDeque<u32> = VecDeque::new();
    for i in 0..m.len() {
        if m[i] != 0 && s[i] != 0 {
            out[i] = 1;
            queue.push_back(i as u32);
        }
    }
    let nbh = neighbours(conn);
    while let Some(i) = queue.pop_front() {
        let x = (i % w as u32) as i32;
        let y = (i / w as u32) as i32;
        for &(dx, dy) in nbh {
            let (nx, ny) = (x + dx, y + dy);
            if nx < 0 || ny < 0 || nx >= w || ny >= h {
                continue;
            }
            let j = (ny * w + nx) as usize;
            if m[j] != 0 && out[j] == 0 {
                out[j] = 1;
                queue.push_back(j as u32);
            }
        }
    }
    BinaryImage::from_bytes(mask.width(), mask.height(), &out)
}

/// `seedFillGrayInPlace(seed, mask, conn)`: grayscale reconstruction by erosion. The darker
/// levels of `seed` spread as far as `mask` lets them: every pixel gets the lowest level it can
/// be reached at from a pixel of `seed` through pixels of `mask` not lighter than that level,
/// and never below its level in `mask`.
pub fn seed_fill_gray(seed: &GrayImage, mask: &GrayImage, conn: Connectivity) -> GrayImage {
    assert_eq!(seed.size(), mask.size(), "seed_fill_gray: size mismatch");
    let (w, h) = (mask.width() as i32, mask.height() as i32);
    let m = mask.data();
    let mut out: Vec<u8> = seed.data().iter().zip(m).map(|(&s, &k)| s.max(k)).collect();
    // Pixels by level, lowest first; a pixel lowered later is found again at its new level.
    let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); 256];
    for (i, &v) in out.iter().enumerate() {
        if v < 255 {
            buckets[v as usize].push(i as u32);
        }
    }
    let nbh = neighbours(conn);
    for level in 0..256usize {
        while let Some(i) = buckets[level].pop() {
            if out[i as usize] as usize != level {
                continue;
            }
            let x = (i % w as u32) as i32;
            let y = (i / w as u32) as i32;
            for &(dx, dy) in nbh {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w || ny >= h {
                    continue;
                }
                let j = (ny * w + nx) as usize;
                let v = m[j].max(level as u8);
                if v < out[j] {
                    out[j] = v;
                    buckets[v as usize].push(j as u32);
                }
            }
        }
    }
    GrayImage::from_raw(mask.width(), mask.height(), out)
}

/// `seedFillGrayInPlace(createFramedImage(size), image, conn)`: grayscale reconstruction by
/// erosion from the image border. Every pixel gets the lowest level at which it can be reached
/// from the border through pixels not lighter than that level. Dark "basins" (such as text on a
/// light page) are filled up to the level of their surroundings.
pub fn fill_holes_gray(image: &GrayImage, conn: Connectivity) -> GrayImage {
    let (w, h) = (image.width() as i32, image.height() as i32);
    if w == 0 || h == 0 {
        return image.clone();
    }
    let src = image.data();
    let mut out = vec![0u8; src.len()];
    let mut done = vec![false; src.len()];
    let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); 256];
    for y in 0..h {
        for x in 0..w {
            if x == 0 || y == 0 || x == w - 1 || y == h - 1 {
                let i = (y * w + x) as usize;
                out[i] = src[i];
                done[i] = true;
                buckets[src[i] as usize].push(i as u32);
            }
        }
    }
    let nbh = neighbours(conn);
    for level in 0..256usize {
        while let Some(i) = buckets[level].pop() {
            let x = (i % w as u32) as i32;
            let y = (i / w as u32) as i32;
            for &(dx, dy) in nbh {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w || ny >= h {
                    continue;
                }
                let j = (ny * w + nx) as usize;
                if !done[j] {
                    done[j] = true;
                    let v = src[j].max(level as u8);
                    out[j] = v;
                    buckets[v as usize].push(j as u32);
                }
            }
        }
    }
    GrayImage::from_raw(image.width(), image.height(), out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BWColor;
    use crate::geom::Rect;

    #[test]
    fn gray_seed_fill_spreads_dark_levels_within_the_mask() {
        // A dark seed in the left of a valley of level 50 walled off at x = 5 by level 200: the
        // valley fills to 50 up to the wall, the wall keeps its level, the right stays at the
        // seed's 255.
        let mut mask = GrayImage::filled(10, 3, 50);
        for y in 0..3 {
            mask.set(5, y, 200);
        }
        let mut seed = GrayImage::filled(10, 3, 255);
        seed.set(0, 1, 0);
        let out = seed_fill_gray(&seed, &mask, Connectivity::Conn8);
        assert_eq!(out.get(0, 1), 50);
        assert_eq!(out.get(4, 0), 50);
        assert_eq!(out.get(5, 1), 200);
        assert_eq!(out.get(7, 1), 200);
        // The framed seed of fill_holes_gray gives the same as it.
        let mut framed = GrayImage::filled(10, 3, 255);
        for x in 0..10 {
            framed.set(x, 0, 0);
            framed.set(x, 2, 0);
        }
        for y in 0..3 {
            framed.set(0, y, 0);
            framed.set(9, y, 0);
        }
        assert_eq!(
            seed_fill_gray(&framed, &mask, Connectivity::Conn8),
            fill_holes_gray(&mask, Connectivity::Conn8)
        );
    }

    #[test]
    fn seed_fill_keeps_only_seeded_components() {
        let mut mask = BinaryImage::new(40, 20);
        mask.fill_rect(Rect::new(2, 2, 10, 10), BWColor::Black);
        mask.fill_rect(Rect::new(20, 2, 10, 10), BWColor::Black);
        let mut seed = BinaryImage::new(40, 20);
        seed.set(25, 5, true);
        let r = seed_fill(&seed, &mask, Connectivity::Conn8);
        assert_eq!(r.count_black(), 100);
        assert!(r.get(21, 3) && !r.get(3, 3));
    }

    #[test]
    fn fill_holes_removes_dark_text() {
        let mut g = GrayImage::filled(30, 30, 200);
        for y in 10..20 {
            for x in 10..20 {
                g.set(x, y, 20);
            }
        }
        let f = fill_holes_gray(&g, Connectivity::Conn8);
        assert!(f.data().iter().all(|&v| v == 200));
    }
}

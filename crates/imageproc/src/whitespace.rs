//! Maximal white rectangles (`MaxWhitespaceFinder`): Breuel's branch and bound search, over an
//! integral image of the black pixels, best rectangle first.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::{BinaryImage, Rect};

/// How good a white rectangle is: bigger is better.
pub type Quality = fn(&Rect) -> u64;

/// Area (the default of the original).
pub fn by_area(r: &Rect) -> u64 {
    r.w as u64 * r.h as u64
}

/// Area times width: wide rectangles first (`PreferHorizontal`).
pub fn prefer_horizontal(r: &Rect) -> u64 {
    r.w as u64 * r.w as u64 * r.h as u64
}

/// Area times height: tall rectangles first (`PreferVertical`).
pub fn prefer_vertical(r: &Rect) -> u64 {
    r.w as u64 * r.h as u64 * r.h as u64
}

/// Sums of black pixels over rectangles.
struct Integral {
    w: usize,
    /// `(w + 1) x (h + 1)`, a row and a column of zeros first.
    sums: Vec<u32>,
}

impl Integral {
    fn new(img: &BinaryImage) -> Self {
        let (w, h) = (img.width() as usize, img.height() as usize);
        let mut sums = vec![0u32; (w + 1) * (h + 1)];
        for y in 0..h {
            let line = img.line(y as u32);
            let mut row = 0u32;
            for x in 0..w {
                row += (line[x >> 5] >> (31 - (x & 31))) & 1;
                sums[(y + 1) * (w + 1) + x + 1] = sums[y * (w + 1) + x + 1] + row;
            }
        }
        Self { w, sums }
    }

    fn sum(&self, r: &Rect) -> u32 {
        if r.is_empty() {
            return 0;
        }
        let s = |x: i32, y: i32| self.sums[y as usize * (self.w + 1) + x as usize];
        let (l, t, rr, b) = (r.x, r.y, r.x + r.w, r.y + r.h);
        s(rr, b) + s(l, t) - s(l, b) - s(rr, t)
    }
}

#[derive(Clone, Debug)]
struct Region {
    quality: u64,
    /// Global obstacles added before this region was made.
    known_new_obstacles: usize,
    bounds: Rect,
    obstacles: Vec<Rect>,
}

impl PartialEq for Region {
    fn eq(&self, other: &Self) -> bool {
        self.quality == other.quality
    }
}

impl Eq for Region {}

impl PartialOrd for Region {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Region {
    fn cmp(&self, other: &Self) -> Ordering {
        self.quality.cmp(&other.quality)
    }
}

/// Whether [`MaxWhitespaceFinder::next`] makes each rectangle it returns an obstacle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObstacleMode {
    Auto,
    /// The caller adds obstacles ([`MaxWhitespaceFinder::add_obstacle`]).
    Manual,
}

/// Finds white rectangles of a binary image, the best ([`Quality`]) first, that contain no
/// black pixel and no obstacle.
pub struct MaxWhitespaceFinder {
    integral: Integral,
    quality: Quality,
    min_size: (i32, i32),
    queue: BinaryHeap<Region>,
    new_obstacles: Vec<Rect>,
}

impl MaxWhitespaceFinder {
    /// `min_size`: smaller rectangles are not looked for.
    pub fn new(img: &BinaryImage, quality: Quality, min_size: (u32, u32)) -> Self {
        let bounds = img.rect();
        let mut queue = BinaryHeap::new();
        if !bounds.is_empty() {
            queue.push(Region {
                quality: quality(&bounds),
                known_new_obstacles: 0,
                bounds,
                obstacles: Vec::new(),
            });
        }
        Self {
            integral: Integral::new(img),
            quality,
            min_size: (min_size.0.max(1) as i32, min_size.1.max(1) as i32),
            queue,
            new_obstacles: Vec::new(),
        }
    }

    /// Makes `obstacle` off limits for the rectangles still to be found.
    pub fn add_obstacle(&mut self, obstacle: Rect) {
        if self.queue.len() == 1 {
            let mut top = self.queue.pop().unwrap();
            top.obstacles.push(obstacle);
            self.queue.push(top);
        } else {
            self.new_obstacles.push(obstacle);
        }
    }

    /// The next best white rectangle, or `None` when there is none left or `max_iterations`
    /// were spent (1000 in the original).
    pub fn next(&mut self, mode: ObstacleMode, max_iterations: usize) -> Option<Rect> {
        for _ in 0..max_iterations {
            let mut region = self.queue.pop()?;
            for o in &self.new_obstacles[region.known_new_obstacles..] {
                let i = o.intersect(&region.bounds);
                if !i.is_empty() {
                    region.obstacles.push(i);
                }
            }
            region.known_new_obstacles = self.new_obstacles.len();
            if !region.obstacles.is_empty() {
                let pivot = pivot_obstacle(&region);
                self.subdivide(&region, pivot);
                continue;
            }
            if self.integral.sum(&region.bounds) != 0 {
                let pixel = self.black_pixel_close_to_center(region.bounds);
                let pivot = self.extend_to_black_box(pixel, region.bounds);
                self.subdivide(&region, pivot);
                continue;
            }
            if mode == ObstacleMode::Auto {
                self.new_obstacles.push(region.bounds);
            }
            return Some(region.bounds);
        }
        None
    }

    fn push(&mut self, parent: &Region, bounds: Rect) {
        let obstacles = parent
            .obstacles
            .iter()
            .map(|o| o.intersect(&bounds))
            .filter(|o| !o.is_empty())
            .collect();
        self.queue.push(Region {
            quality: (self.quality)(&bounds),
            known_new_obstacles: self.new_obstacles.len(),
            bounds,
            obstacles,
        });
    }

    fn subdivide(&mut self, region: &Region, pivot: Rect) {
        let b = region.bounds;
        let (min_w, min_h) = self.min_size;
        if pivot.y - b.y >= min_h {
            self.push(region, Rect::from_ltrb(b.x, b.y, b.right(), pivot.y));
        }
        if b.bottom() - pivot.bottom() >= min_h {
            self.push(
                region,
                Rect::from_ltrb(b.x, pivot.bottom(), b.right(), b.bottom()),
            );
        }
        if pivot.x - b.x >= min_w {
            self.push(region, Rect::from_ltrb(b.x, b.y, pivot.x, b.bottom()));
        }
        if b.right() - pivot.right() >= min_w {
            self.push(
                region,
                Rect::from_ltrb(pivot.right(), b.y, b.right(), b.bottom()),
            );
        }
    }

    /// A black pixel of `rect` near its center, found by halving the distance between a
    /// white rectangle around the center and `rect` (`findBlackPixelCloseToCenter`).
    fn black_pixel_close_to_center(&self, rect: Rect) -> (i32, i32) {
        let (cx, cy) = center(&rect);
        let mut outer = rect;
        let mut inner = Rect::new(cx, cy, 1, 1);
        if self.integral.sum(&inner) != 0 {
            return (cx, cy);
        }
        while outer.w - inner.w > 1 || outer.h - inner.h > 1 {
            let middle = middle_rect(&outer, &inner);
            if self.integral.sum(&middle) == 0 {
                inner = middle;
            } else {
                outer = middle;
            }
        }
        // `outer` is at most a pixel bigger than `inner` on each side: the black pixel is on
        // one of its edges.
        let (ol, ot, or, ob) = (outer.x, outer.y, outer.right() - 1, outer.bottom() - 1);
        if ol != inner.x {
            let edge = Rect::new(ol, ot, 1, outer.h);
            let sum = self.integral.sum(&edge);
            if outer.h == 1 {
                return if sum != 0 { (ol, ot) } else { (or, ot) };
            } else if sum != 0 {
                return self.black_pixel_close_to_center(edge);
            }
        }
        if or != inner.right() - 1 {
            let edge = Rect::new(or, ot, 1, outer.h);
            let sum = self.integral.sum(&edge);
            if outer.h == 1 {
                return if sum != 0 { (or, ot) } else { (ol, ot) };
            } else if sum != 0 {
                return self.black_pixel_close_to_center(edge);
            }
        }
        if ot != inner.y {
            let edge = Rect::new(ol, ot, outer.w, 1);
            let sum = self.integral.sum(&edge);
            if outer.w == 1 {
                return if sum != 0 { (ol, ot) } else { (ol, ob) };
            } else if sum != 0 {
                return self.black_pixel_close_to_center(edge);
            }
        }
        let edge = Rect::new(ol, ob, outer.w, 1);
        if outer.w == 1 {
            (ol, ob)
        } else {
            self.black_pixel_close_to_center(edge)
        }
    }

    /// A rectangle of black pixels around `pixel`, within `bounds`
    /// (`extendBlackPixelToBlackBox`).
    fn extend_to_black_box(&self, pixel: (i32, i32), bounds: Rect) -> Rect {
        let mut outer = bounds;
        let mut inner = Rect::new(pixel.0, pixel.1, 1, 1);
        if self.integral.sum(&outer) as i64 == outer.area() {
            return outer;
        }
        while outer.w - inner.w > 1 || outer.h - inner.h > 1 {
            let middle = middle_rect(&outer, &inner);
            if self.integral.sum(&middle) as i64 == middle.area() {
                inner = middle;
            } else {
                outer = middle;
            }
        }
        inner
    }
}

/// The center pixel, as `QRect::center` (rounding down).
fn center(r: &Rect) -> (i32, i32) {
    (r.x + (r.w - 1) / 2, r.y + (r.h - 1) / 2)
}

/// The rectangle halfway between `outer` and `inner`, which it contains.
fn middle_rect(outer: &Rect, inner: &Rect) -> Rect {
    let delta_left = inner.x - outer.x;
    let delta_right = (outer.right() - 1) - (inner.right() - 1);
    let delta_top = inner.y - outer.y;
    let delta_bottom = (outer.bottom() - 1) - (inner.bottom() - 1);
    let left = outer.x + ((delta_left + 1) >> 1);
    let top = outer.y + ((delta_top + 1) >> 1);
    let right = (outer.right() - 1) - (delta_right >> 1);
    let bottom = (outer.bottom() - 1) - (delta_bottom >> 1);
    Rect::from_ltrb(left, top, right + 1, bottom + 1)
}

/// The obstacle whose center is the nearest to that of the region (the last of equals).
fn pivot_obstacle(region: &Region) -> Rect {
    let (cx, cy) = center(&region.bounds);
    let mut best = region.obstacles[0];
    let mut best_distance = i64::MAX;
    for o in &region.obstacles {
        let (ox, oy) = center(o);
        let (dx, dy) = ((cx - ox) as i64, (cy - oy) as i64);
        let d = dx * dx + dy * dy;
        if d <= best_distance {
            best = *o;
            best_distance = d;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BWColor;

    #[test]
    fn finds_the_biggest_white_rectangles_first() {
        // A 100 x 60 image with a black bar across the middle row band and a dot.
        let mut img = BinaryImage::new(100, 60);
        img.fill_rect(Rect::new(0, 30, 100, 2), BWColor::Black);
        img.set(50, 10, true);
        let mut f = MaxWhitespaceFinder::new(&img, by_area, (1, 1));
        let first = f.next(ObstacleMode::Auto, 1000).unwrap();
        // Below the bar: 100 x 28.
        assert_eq!(first, Rect::new(0, 32, 100, 28));
        let second = f.next(ObstacleMode::Auto, 1000).unwrap();
        // Between the dot and the bar.
        assert_eq!(second, Rect::new(0, 11, 100, 19));
        for r in [first, second] {
            assert_eq!(img.count_black_in(r), 0);
        }
        // Rectangles found never overlap in auto mode.
        let third = f.next(ObstacleMode::Auto, 1000).unwrap();
        assert_eq!(third, Rect::new(0, 0, 100, 10));
    }

    #[test]
    fn manual_obstacles() {
        let mut img = BinaryImage::new(40, 40);
        img.set(20, 39, true);
        let mut f = MaxWhitespaceFinder::new(&img, prefer_horizontal, (1, 1));
        let first = f.next(ObstacleMode::Manual, 1000).unwrap();
        assert_eq!(first, Rect::new(0, 0, 40, 39));
        // Without an obstacle, the next one would overlap it.
        f.add_obstacle(Rect::new(0, 10, 40, 1));
        let next = f.next(ObstacleMode::Manual, 1000).unwrap();
        assert_eq!(next, Rect::new(0, 11, 20, 29));
    }
}

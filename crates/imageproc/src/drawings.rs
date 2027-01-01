//! The drawings of a page, for the recognition of its text to leave out: what is on it that is
//! neither lines of text nor the rules of a table. In a circuit diagram, a flow chart or a
//! screened picture, a program that reads text finds hundreds of words that are not there, and
//! may miss the text around them.
//!
//! The rules are set aside, and the rest is taken mark by mark. Letters stand in rows, near each
//! other and about as high: those marks are text, and so are the small ones on them, such as
//! accents. Where the ink of the other marks is more than that of the text, there is a drawing:
//! the marks that make it are taken out, one by one, so that the text beside it, and the rows of
//! letters in it, stay whole. A dark background with rows of light letters on it is no drawing.

use std::collections::HashMap;

use crate::binary::{BWColor, BinaryImage, Connectivity};
use crate::conncomp::{Component, ConnectivityMap, find_components};
use crate::geom::Rect;
use crate::morphology::{close_brick, dilate_brick, open_brick};
use crate::reduce::reduce_threshold;

/// The page is looked at with a resolution under this, halved until it is.
const MAX_DPI: f64 = 450.0;
/// A level or upright stroke this long, and at most so thick, is a rule.
const RULE_MM: f64 = 8.0;
const THICK_MM: f64 = 1.3;
/// A mark that is a level or upright stroke is a dash from this length, or a piece of a rule,
/// and is taken for a rule from the other one.
const DASH_MM: f64 = 2.0;
const PIECE_MM: f64 = 5.0;
/// Letters are at least so high, and seldom more than that.
const LETTER_MM: f64 = 0.8;
const LARGE_LETTER_MM: f64 = 8.0;
/// The letters of a word are at most this part of their height apart, and as high as each other
/// within this factor.
const APART: f64 = 1.0;
const AS_HIGH: f64 = 2.5;
/// They stand on one line, or reach as high, within this part of their height.
const LEVEL: f64 = 0.4;
/// So many letters in a row are text.
const IN_A_ROW: usize = 3;
/// A page lies on its side when this part of its ink is turned text, and there is no other.
const ON_ITS_SIDE: f64 = 0.1;
/// What is at most this part of their height from them, in their row, is text too.
const BESIDE: f64 = 2.2;
/// How much the ink counts for the text of marks in a row that may be no text, and for a drawing
/// of a mark like a letter that is in no row.
const ROW: f32 = 0.3;
const SINGLE: f32 = 0.1;
/// The same of one that is wider than it is high by this much, like a letter on its side.
const LYING: f32 = 0.7;
const WIDE: f64 = 1.2;
/// The next letter of a turned word is this near, for its height.
const STACKED: f64 = 0.33;
/// The side of a cell of the grid the ink is counted in, and of the window around each.
const CELL_MM: f64 = 1.0;
const WINDOW: usize = 11;
/// In a drawing, the ink that is not text is at least this part of the window, and so many times
/// that of the text.
const MIN_INK: f64 = 0.015;
const TIMES_TEXT: f64 = 1.5;
/// It is so for certain with these, and a drawing has that in this part of it: broken letters
/// look like one only here and there.
const SURE_INK: f64 = 0.03;
const SURE_TIMES_TEXT: f64 = 4.0;
const SURE_PART: f64 = 0.2;
/// Gaps in a part of a drawing up to this many cells are filled, and it is at least so large.
const CLOSED: u32 = 10;
const MIN_SIDE: i32 = 8;
const MIN_CELLS: u32 = 100;
/// Rules that cross each other are of a drawing when this part of them is in it, unless they go
/// around so much of the page each way.
const OF_A_DRAWING: f64 = 0.25;
const FRAME: f64 = 0.6;
/// Parts at most this many cells from each other are one drawing.
const NEAR: u32 = 35;
/// Of what is around a light letter on a dark background, as far as it is high, this part is dark,
/// and so are the cells of the background; rows of such letters are in this part of it at least.
const DARK: f64 = 0.5;
const LIGHT_PART: f64 = 0.08;

/// The drawings of a page.
#[derive(Clone, Debug, Default)]
pub struct Drawings {
    /// How many there are; those near each other are one.
    pub count: usize,
    /// Where they are, with what is between their parts: boxes that together make it, in pixels
    /// of the page.
    pub areas: Vec<Rect>,
    /// What they and the rules cover, and how many pixels of the page one of it is on each side.
    covered: Option<(BinaryImage, u32)>,
}

impl Drawings {
    /// Whether the pixel of the page is part of a drawing or a rule: its ink, what is right
    /// beside it, and the paper between, with what is on it that is too light to be ink.
    pub fn covers(&self, x: u32, y: u32) -> bool {
        self.covered.as_ref().is_some_and(|(covered, factor)| {
            let (x, y) = (x / factor, y / factor);
            x < covered.width() && y < covered.height() && covered.get(x, y)
        })
    }
}

/// What a mark is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Text,
    /// In a row that does not look enough like text to be it in a drawing too.
    Row,
    /// As high as a letter, but in no row.
    Single,
    /// The same, but wider than it is high, as letters are that lie on their side.
    Lying,
    /// A dash or a piece of a rule, which tells nothing.
    Neither,
    Other,
}

/// The drawings of `bw`, whose resolution is `dpi`.
pub fn drawings(bw: &BinaryImage, dpi: (f64, f64)) -> Drawings {
    let mut factor = 1;
    let mut page = bw.clone();
    while dpi.0.min(dpi.1) / factor as f64 > MAX_DPI {
        page = reduce_threshold(&page, 2);
        factor *= 2;
    }
    let px = dpi.0.min(dpi.1) / factor as f64 / 25.4;
    if page.is_empty() || px.is_nan() || px < 2.0 {
        return Drawings::default();
    }
    let (w, h) = page.size();
    let mm = |v: f64| ((v * px).round() as u32).max(1);
    let grid = Grid::new(w, h, mm(CELL_MM));
    let background = grid.background(&page, &light_rows(&page, px));
    let rules = rules(&page, mm(RULE_MM), mm(THICK_MM));
    page.subtract_assign(&rules);
    let (map, marks) = find_components(&page, Connectivity::Conn8);
    let (mut kinds, rows) = kinds(&marks, px);
    let ink = grid.ink_of(&map, marks.len());
    for (kind, ink) in kinds.iter_mut().zip(&ink) {
        let all: u32 = ink.iter().map(|c| c.1).sum();
        let inside = ink.iter().filter(|c| grid.get(&background, c.0));
        if 2 * inside.map(|c| c.1).sum::<u32>() >= all {
            *kind = Kind::Neither;
        }
    }
    let mut doubtful: Vec<&Run> = rows.iter().filter(|r| !r.convinces()).collect();
    let region = loop {
        let region = grid.region(&ink, &kinds);
        // The rows in a drawing that do not look enough like text are part of it.
        let before = doubtful.len();
        doubtful.retain(|row| {
            let (mut all, mut inside) = (0, 0);
            for &(cell, n) in row.marks.iter().flat_map(|&i| &ink[i]) {
                all += n;
                inside += if grid.get(&region, cell) { n } else { 0 };
            }
            let stays = 2 * inside < all;
            if !stays {
                row.marks.iter().for_each(|&i| kinds[i] = Kind::Other);
            }
            stays
        });
        if doubtful.len() == before {
            break region;
        }
    };
    let mut region = grid.with_lines(region, &rules);
    region.subtract_assign(&background);
    // The marks that make the drawings are those with a part in them.
    let taken: Vec<bool> = marks
        .iter()
        .zip(&kinds)
        .zip(&ink)
        .map(|((m, kind), ink)| {
            let long = m.rect.w.max(m.rect.h) as f64 >= PIECE_MM * px;
            let inside: u32 = ink
                .iter()
                .filter(|c| grid.get(&region, c.0))
                .map(|c| c.1)
                .sum();
            match kind {
                Kind::Text | Kind::Row => false,
                Kind::Neither if long && m.is_stroke(px) => true,
                _ => inside > 0 && inside * 4 >= m.pixels,
            }
        })
        .collect();
    let mut covered = rules;
    let mut kept = BinaryImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            match map.label(x, y) as usize {
                0 => {}
                label if taken[label - 1] => covered.set(x, y, true),
                _ => kept.set(x, y, true),
            }
        }
    }
    let mut covered = dilate_brick(&covered, (3, 3), BWColor::White);
    covered.subtract_assign(&kept);
    let mut paper = grid.pixels(&region, w, h);
    paper.subtract_assign(&dilate_brick(&kept, (5, 5), BWColor::White));
    covered.or_assign(&paper);
    covered.subtract_assign(&grid.pixels(&background, w, h));
    let mut whole = close_brick(&region, (NEAR, NEAR), BWColor::White);
    whole.subtract_assign(&background);
    let side = (grid.cell * factor) as i32;
    Drawings {
        count: find_components(&whole, Connectivity::Conn8).1.len(),
        areas: boxes(&whole)
            .into_iter()
            .map(|r| {
                Rect::new(r.x * side, r.y * side, r.w * side, r.h * side).intersect(&bw.rect())
            })
            .collect(),
        covered: Some((covered, factor)),
    }
}

/// The rows of light letters on a dark background of `page`, for `px` pixels a millimeter.
fn light_rows(page: &BinaryImage, px: f64) -> Vec<Rect> {
    let (_, mut marks) = find_components(&page.inverted(), Connectivity::Conn8);
    marks.retain(|m| {
        let (r, h) = (m.rect, m.rect.h as f64);
        if !(LETTER_MM * px..=2.0 * LARGE_LETTER_MM * px).contains(&h) || r.w as f64 > 12.0 * h {
            return false;
        }
        // The holes of letters are light too, but around those there is paper.
        let around = Rect::new(r.x - r.h, r.y - r.h, r.w + 2 * r.h, r.h + 2 * r.h);
        let around = around.intersect(&page.rect());
        page.count_black_in(around) as f64 >= DARK * around.area() as f64
    });
    let rows = Rows { marks: &marks, px };
    let lines = rows.join(&rows.next(false), &rows.next(true), false);
    let text = lines.iter().filter(|r| r.convinces());
    text.map(|r| r.rect).collect()
}

/// The level and upright strokes of `page` at least `long` and at most `thick`.
fn rules(page: &BinaryImage, long: u32, thick: u32) -> BinaryImage {
    let mut lines = open_brick(page, (long, 1), BWColor::White);
    lines.or_assign(&open_brick(page, (1, long), BWColor::White));
    let solid = open_brick(page, (thick, thick), BWColor::White);
    lines.subtract_assign(&dilate_brick(&solid, (3, 3), BWColor::White));
    dilate_brick(&lines, (5, 5), BWColor::White)
}

/// The boxes that together are the black of `image`: its runs, those of one row with the same
/// ones of the next.
fn boxes(image: &BinaryImage) -> Vec<Rect> {
    let mut boxes: Vec<Rect> = Vec::new();
    for y in 0..image.height() {
        let mut x = 0;
        while x < image.width() {
            if !image.get(x, y) {
                x += 1;
                continue;
            }
            let from = x;
            while x < image.width() && image.get(x, y) {
                x += 1;
            }
            let (from, long, y) = (from as i32, (x - from) as i32, y as i32);
            match boxes
                .iter_mut()
                .find(|b| b.bottom() == y && b.x == from && b.w == long)
            {
                Some(b) => b.h += 1,
                None => boxes.push(Rect::new(from, y, long, 1)),
            }
        }
    }
    boxes
}

/// The page in cells, to count its ink.
struct Grid {
    /// The side of a cell, pixels.
    cell: u32,
    across: u32,
    down: u32,
}

impl Grid {
    fn new(w: u32, h: u32, cell: u32) -> Self {
        Self {
            cell,
            across: w.div_ceil(cell),
            down: h.div_ceil(cell),
        }
    }

    /// Whether the cell number `at` is black in `region`.
    fn get(&self, region: &BinaryImage, at: u32) -> bool {
        region.get(at % self.across, at / self.across)
    }

    /// The cells of the dark areas of `page` that the `light` rows of letters are on.
    fn background(&self, page: &BinaryImage, light: &[Rect]) -> BinaryImage {
        let mut dark = BinaryImage::new(self.across, self.down);
        if light.is_empty() {
            return dark;
        }
        let side = self.cell as i32;
        let mut text = dark.clone();
        for r in light {
            let (right, bottom) = ((r.right() - 1) / side + 1, (r.bottom() - 1) / side + 1);
            let cells = Rect::from_ltrb(r.x / side, r.y / side, right, bottom);
            text.fill_rect(cells, BWColor::Black);
        }
        for y in 0..self.down {
            for x in 0..self.across {
                let cell = Rect::new(x as i32 * side, y as i32 * side, side, side);
                let cell = cell.intersect(&page.rect());
                let black = page.count_black_in(cell) as f64;
                dark.set(x, y, black >= DARK * cell.area() as f64);
            }
        }
        dark.or_assign(&text);
        let dark = close_brick(&dark, (CLOSED, CLOSED), BWColor::White);
        let (map, areas) = find_components(&dark, Connectivity::Conn8);
        let mut of_text = vec![0u32; areas.len() + 1];
        for y in 0..self.down {
            for x in (0..self.across).filter(|&x| text.get(x, y)) {
                of_text[map.label(x, y) as usize] += 1;
            }
        }
        let mut found = BinaryImage::new(self.across, self.down);
        for y in 0..self.down {
            for x in (0..self.across).filter(|&x| dark.get(x, y)) {
                let label = map.label(x, y) as usize;
                let all = areas[label - 1].pixels as f64;
                found.set(x, y, of_text[label] as f64 >= LIGHT_PART * all);
            }
        }
        found
    }

    /// The cells of `region` as pixels of a page of `w` x `h`.
    fn pixels(&self, region: &BinaryImage, w: u32, h: u32) -> BinaryImage {
        let mut page = BinaryImage::new(w, h);
        let side = self.cell as i32;
        for b in boxes(region) {
            let r = Rect::new(b.x * side, b.y * side, b.w * side, b.h * side);
            page.fill_rect(r.intersect(&page.rect()), BWColor::Black);
        }
        page
    }

    /// The pixels of each of the `marks` of `map` in the cells it is in.
    fn ink_of(&self, map: &ConnectivityMap, marks: usize) -> Vec<Vec<(u32, u32)>> {
        let mut ink: Vec<Vec<(u32, u32)>> = vec![Vec::new(); marks];
        // The ink of a mark in a cell comes in runs: most are of the last cells of its list.
        for y in 0..map.height {
            for x in 0..map.width {
                let label = map.label(x, y);
                if label > 0 {
                    let at = y / self.cell * self.across + x / self.cell;
                    let cells = &mut ink[label as usize - 1];
                    match cells.iter_mut().rev().take(8).find(|c| c.0 == at) {
                        Some(c) => c.1 += 1,
                        None => cells.push((at, 1)),
                    }
                }
            }
        }
        ink
    }

    /// The cells of the drawings, for the `ink` of the marks in the cells and what they are.
    fn region(&self, ink: &[Vec<(u32, u32)>], kinds: &[Kind]) -> BinaryImage {
        let (across, down) = (self.across, self.down);
        let cells = across as usize * down as usize;
        let (mut text, mut other) = (vec![0f32; cells], vec![0f32; cells]);
        for (ink, kind) in ink.iter().zip(kinds) {
            let (of, weight) = match kind {
                Kind::Text => (&mut text, 1.0),
                Kind::Row => (&mut text, ROW),
                Kind::Single => (&mut other, SINGLE),
                Kind::Lying => (&mut other, LYING),
                Kind::Neither => continue,
                Kind::Other => (&mut other, 1.0),
            };
            for &(at, n) in ink {
                of[at as usize] += weight * n as f32;
            }
        }
        let (text, other) = (self.around(&text), self.around(&other));
        let window = (WINDOW * WINDOW) as f64 * (self.cell * self.cell) as f64;
        let more = |i: usize, least: f64, times: f64| {
            other[i] >= least * window && other[i] >= times * text[i]
        };
        let mut found = BinaryImage::new(across, down);
        for i in (0..cells).filter(|&i| more(i, MIN_INK, TIMES_TEXT)) {
            found.set(i as u32 % across, i as u32 / across, true);
        }
        let found = close_brick(&found, (CLOSED, CLOSED), BWColor::White);
        let whole = close_brick(&found, (NEAR, NEAR), BWColor::White);
        let whole = ConnectivityMap::new(&whole, Connectivity::Conn8);
        let (parts, found) = find_components(&found, Connectivity::Conn8);
        // How much of each drawing is one for certain.
        let mut drawing_of = vec![0; found.len() + 1];
        let mut sure = vec![(0u32, 0u32); whole.count as usize + 1];
        for i in 0..cells {
            let (x, y) = (i as u32 % across, i as u32 / across);
            let part = parts.label(x, y);
            if part > 0 {
                let drawing = whole.label(x, y) as usize;
                drawing_of[part as usize] = drawing;
                sure[drawing].0 += more(i, SURE_INK, SURE_TIMES_TEXT) as u32;
                sure[drawing].1 += 1;
            }
        }
        let large: Vec<bool> = std::iter::once(false)
            .chain(found.iter().map(|part| {
                let (sure, all) = sure[drawing_of[part.label as usize]];
                part.rect.w.min(part.rect.h) >= MIN_SIDE
                    && part.pixels >= MIN_CELLS
                    && sure as f64 >= SURE_PART * all as f64
            }))
            .collect();
        let mut region = BinaryImage::new(across, down);
        for y in 0..down {
            for x in (0..across).filter(|&x| large[parts.label(x, y) as usize]) {
                region.set(x, y, true);
            }
        }
        region
    }

    /// `region` with the boxes of the `rules` that cross each other and are in it for a good
    /// part: the lines of a drawing. Not those of a frame around the page.
    fn with_lines(&self, mut region: BinaryImage, rules: &BinaryImage) -> BinaryImage {
        let (map, groups) = find_components(rules, Connectivity::Conn8);
        let ink = self.ink_of(&map, groups.len());
        let (w, h) = (rules.width() as f64, rules.height() as f64);
        let boxes: Vec<Rect> = groups
            .iter()
            .zip(&ink)
            .filter(|(g, ink)| {
                let inside: u32 = ink
                    .iter()
                    .filter(|c| self.get(&region, c.0))
                    .map(|c| c.1)
                    .sum();
                let whole = g.rect.w as f64 >= FRAME * w && g.rect.h as f64 >= FRAME * h;
                !whole && inside as f64 >= OF_A_DRAWING * g.pixels as f64
            })
            .map(|(g, _)| {
                let cell = self.cell as i32;
                let (x, y) = (g.rect.x / cell, g.rect.y / cell);
                Rect::from_ltrb(
                    x,
                    y,
                    (g.rect.right() - 1) / cell + 1,
                    (g.rect.bottom() - 1) / cell + 1,
                )
            })
            .collect();
        for b in boxes {
            region.fill_rect(b, BWColor::Black);
        }
        region
    }

    /// The sum of the values of the cells in the window around each.
    fn around(&self, values: &[f32]) -> Vec<f64> {
        let (across, down) = (self.across as usize, self.down as usize);
        let mut sums = vec![0f64; (across + 1) * (down + 1)];
        for y in 0..down {
            let mut row = 0.0;
            for x in 0..across {
                row += values[y * across + x] as f64;
                sums[(y + 1) * (across + 1) + x + 1] = sums[y * (across + 1) + x + 1] + row;
            }
        }
        let half = WINDOW / 2;
        let mut out = Vec::with_capacity(across * down);
        for y in 0..down {
            let (y0, y1) = (y.saturating_sub(half), (y + half + 1).min(down));
            for x in 0..across {
                let (x0, x1) = (x.saturating_sub(half), (x + half + 1).min(across));
                let at = |x: usize, y: usize| sums[y * (across + 1) + x];
                out.push(at(x1, y1) + at(x0, y0) - at(x0, y1) - at(x1, y0));
            }
        }
        out
    }
}

impl Component {
    /// Whether it is a level or upright stroke of a pen: a dash, or a piece of a rule.
    fn is_stroke(&self, px: f64) -> bool {
        let (w, h) = (self.rect.w as f64, self.rect.h as f64);
        let (long, thin) = (w.max(h), w.min(h));
        long >= DASH_MM * px && long >= 5.0 * thin && thin <= 1.5 * px
    }
}

/// What each of the `marks` is, for `px` pixels a millimeter, and the rows of letters.
fn kinds(marks: &[Component], px: f64) -> (Vec<Kind>, Vec<Run>) {
    let rows = Rows { marks, px };
    let (right, below) = (rows.next(false), rows.next(true));
    // What has the next letter right over or under it: letters joined to each other are wide too,
    // but the next line is farther.
    let mut stacked = vec![false; marks.len()];
    for (i, next) in below.iter().enumerate() {
        if let Some((j, gap)) = *next
            && gap as f64 <= STACKED * marks[i].rect.h.min(marks[j].rect.h) as f64
        {
            stacked[i] = true;
            stacked[j] = true;
        }
    }
    let mut kinds: Vec<Kind> = marks
        .iter()
        .zip(&stacked)
        .map(|(m, &stacked)| {
            let (w, h) = (m.rect.w as f64, m.rect.h as f64);
            if m.is_stroke(px) {
                Kind::Neither
            } else if !(LETTER_MM * px..=LARGE_LETTER_MM * px).contains(&h) || w > 1.5 * h {
                Kind::Other
            } else if stacked && w > WIDE * h {
                Kind::Lying
            } else {
                Kind::Single
            }
        })
        .collect();
    let mut lines = rows.join(&right, &below, false);
    lines.retain(|r| r.letters >= IN_A_ROW);
    lines.sort_by_key(|r| (r.rect.y, r.rect.x));
    let mut turned = rows.join(&below, &right, true);
    turned.retain(|r| r.letters >= IN_A_ROW && r.shape() <= 1.1);
    // A page with no text but on its side is one to turn, and not a drawing.
    let ink = |row: &Run| -> u32 { row.marks.iter().map(|&i| marks[i].pixels).sum() };
    let upright: u32 = lines.iter().filter(|r| r.convinces()).map(ink).sum();
    let on_side: u32 = turned.iter().filter(|r| r.letters >= 5).map(ink).sum();
    let all: u32 = marks.iter().map(|m| m.pixels).sum();
    if on_side > 20 * upright && on_side as f64 > ON_ITS_SIDE * all as f64 {
        return (vec![Kind::Neither; marks.len()], Vec::new());
    }
    // Turned letters are part of a drawing.
    for row in &turned {
        row.marks.iter().for_each(|&i| kinds[i] = Kind::Other);
    }
    // Letters that touch each other are one mark, as high as the letters of the page.
    let sure = lines.iter().filter(|r| r.convinces());
    let mut heights: Vec<f64> = sure.flat_map(|r| r.sizes.iter().map(|s| s.1)).collect();
    heights.sort_by(f64::total_cmp);
    if heights.len() >= 30 {
        let usual = heights[heights.len() / 2];
        for (kind, m) in kinds.iter_mut().zip(marks) {
            let (w, h) = (m.rect.w as f64, m.rect.h as f64);
            let high = (0.7 * usual..=1.7 * usual).contains(&h);
            let full = (0.25..0.75).contains(&(m.pixels as f64 / (w * h)));
            if *kind == Kind::Other && high && w > h && full {
                *kind = Kind::Single;
            }
        }
    }
    for row in &lines {
        row.marks.iter().for_each(|&i| kinds[i] = Kind::Text);
    }
    take_beside(marks, px, &mut lines, &mut kinds);
    for row in lines.iter().filter(|r| !r.convinces()) {
        let near = row.marks.iter().filter(|&&i| stacked[i]).count();
        let lies = row.lies() && near * 2 >= row.marks.len();
        let kind = if lies { Kind::Lying } else { Kind::Row };
        row.marks.iter().for_each(|&i| kinds[i] = kind);
    }
    (kinds, lines)
}

/// Adds to the `lines` what is beside them, on the same line or a little over or under it; and
/// then what is beside that, in those that are text for certain: a broken letter is in no row.
fn take_beside(marks: &[Component], px: f64, lines: &mut [Run], kinds: &mut [Kind]) {
    let band = (10.0 * px) as i32;
    for turn in 0.. {
        let mut by_band: HashMap<i32, Vec<usize>> = HashMap::new();
        let around: Vec<Rect> = lines
            .iter()
            .map(|line| {
                let r = line.rect;
                let (dx, dy) = ((line.height * BESIDE) as i32, (line.height * 0.3) as i32);
                Rect::new(r.x - dx, r.y - dy, r.w + 2 * dx, r.h + 2 * dy)
            })
            .collect();
        for (n, line) in lines.iter().enumerate() {
            if turn == 0 || (line.letters >= 8 && line.convinces()) {
                for b in around[n].y.div_euclid(band)..=around[n].bottom().div_euclid(band) {
                    by_band.entry(b).or_default().push(n);
                }
            }
        }
        let mut more = false;
        for (i, r) in marks.iter().map(|m| m.rect).enumerate() {
            if kinds[i] == Kind::Text {
                continue;
            }
            let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
            let line = by_band
                .get(&y.div_euclid(band))
                .into_iter()
                .flatten()
                .copied()
                .find(|&n| {
                    let (around, height) = (around[n], lines[n].height);
                    (around.x..around.right()).contains(&x)
                        && r.y >= around.y
                        && r.bottom() <= around.bottom()
                        && r.h as f64 <= 1.5 * height
                        && r.w as f64 <= 3.0 * height
                });
            if let Some(n) = line {
                kinds[i] = Kind::Text;
                more = true;
                let line = &mut lines[n];
                line.marks.push(i);
                // As high as it was: what is beside it is on the same line.
                let (left, right) = (line.rect.x.min(r.x), line.rect.right().max(r.right()));
                line.rect = Rect::new(left, line.rect.y, right - left, line.rect.h);
            }
        }
        if !more {
            break;
        }
    }
}

/// A row of letters.
struct Run {
    rect: Rect,
    marks: Vec<usize>,
    /// How many letters it has: a mark as wide as several is that many.
    letters: usize,
    /// The height of the highest one.
    height: f64,
    /// Width and height of each letter.
    sizes: Vec<(f64, f64)>,
}

impl Run {
    /// Width / height of the letter in the middle, by that.
    fn shape(&self) -> f64 {
        let mut shapes: Vec<f64> = self.sizes.iter().map(|(w, h)| w / h).collect();
        shapes.sort_by(f64::total_cmp);
        shapes[shapes.len() / 2]
    }

    /// Whether its letters lie on their side: the first ones of labels side by side.
    fn lies(&self) -> bool {
        (WIDE..2.5).contains(&self.shape()) && self.letters < 2 * self.sizes.len()
    }

    /// Whether it looks like text in a drawing too: not a row of pins or of turned numbers.
    fn convinces(&self) -> bool {
        let high = self
            .sizes
            .iter()
            .filter(|s| s.1 >= 0.5 * self.height)
            .count();
        self.letters >= 5
            && self.sizes.len() >= 4
            && self.shape() <= 1.1
            && high * 10 >= self.sizes.len() * 7
    }
}

/// The marks of a page that may be letters, by where they are.
struct Rows<'a> {
    marks: &'a [Component],
    px: f64,
}

/// How much of the shorter of two spans is beside the other.
fn beside(a: (i32, i32), b: (i32, i32)) -> f64 {
    let shared = a.1.min(b.1) - a.0.max(b.0);
    shared as f64 / (a.1 - a.0).min(b.1 - b.0).max(1) as f64
}

/// The box as it is when the page lies on its side: what was below is to the right.
fn turned(r: &Rect) -> Rect {
    Rect::new(r.y, r.x, r.h, r.w)
}

impl Rows<'_> {
    fn box_of(&self, i: usize, down: bool) -> Rect {
        let r = &self.marks[i].rect;
        if down { turned(r) } else { *r }
    }

    /// The nearest mark after each one, to its right or, `down`, below it, with the gap.
    fn next(&self, down: bool) -> Vec<Option<(usize, i32)>> {
        let least = (LETTER_MM * self.px) as i32;
        let boxes: Vec<Rect> = (0..self.marks.len())
            .map(|i| self.box_of(i, down))
            .collect();
        let band = (4.0 * self.px).max(1.0) as i32;
        let bands = boxes
            .iter()
            .map(|r| r.bottom() / band + 1)
            .max()
            .unwrap_or(0) as usize;
        let mut by_band: Vec<Vec<usize>> = vec![Vec::new(); bands];
        let mut order: Vec<usize> = (0..boxes.len()).filter(|&i| boxes[i].h >= least).collect();
        order.sort_by_key(|&i| boxes[i].x);
        for &i in &order {
            for b in boxes[i].y / band..=(boxes[i].bottom() - 1) / band {
                by_band[b as usize].push(i);
            }
        }
        let mut next = vec![None; boxes.len()];
        for &i in &order {
            let a = boxes[i];
            let far = APART * a.h as f64 * AS_HIGH;
            let mut best: Option<(usize, i32)> = None;
            for b in a.y / band..=(a.bottom() - 1) / band {
                let list = &by_band[b as usize];
                let from = list.partition_point(|&j| boxes[j].x <= a.x);
                for &j in &list[from..] {
                    let c = boxes[j];
                    let gap = c.x - a.right();
                    if gap as f64 > far || best.is_some_and(|(_, g)| gap >= g) {
                        break;
                    }
                    let (low, high) = (a.h.min(c.h) as f64, a.h.max(c.h) as f64);
                    if 2 * c.x + c.w > 2 * a.x + a.w
                        && gap as f64 <= APART * high
                        && high <= AS_HIGH * low
                        && beside((a.y, a.bottom()), (c.y, c.bottom())) >= 0.5
                    {
                        best = Some((j, gap));
                    }
                }
            }
            next[i] = best;
        }
        next
    }

    /// The rows of the marks joined to the `next` one, where it is nearer than what is
    /// `across`, over or under them.
    fn join(
        &self,
        next: &[Option<(usize, i32)>],
        across: &[Option<(usize, i32)>],
        down: bool,
    ) -> Vec<Run> {
        let n = self.marks.len();
        // Over or under a letter, nearer than this, is another piece of it, when it is broken.
        let piece = if down { -1 } else { (0.25 * self.px) as i32 };
        let mut apart = vec![i32::MAX; n];
        for (i, next) in across.iter().enumerate() {
            if let Some((j, gap)) = *next
                && gap > piece
            {
                apart[i] = apart[i].min(gap);
                apart[j] = apart[j].min(gap);
            }
        }
        let mut root: Vec<usize> = (0..n).collect();
        fn find(root: &mut [usize], mut i: usize) -> usize {
            while root[i] != i {
                root[i] = root[root[i]];
                i = root[i];
            }
            i
        }
        let large = LARGE_LETTER_MM * self.px;
        for (i, next) in next.iter().enumerate() {
            let Some((j, gap)) = *next else { continue };
            let (a, b) = (self.box_of(i, down), self.box_of(j, down));
            let high = a.h.max(b.h) as f64;
            let within = LEVEL * high;
            let level = ((a.y - b.y).abs() as f64) <= within
                || ((a.bottom() - b.bottom()).abs() as f64) <= within;
            // Larger letters are only those of a title, all as high.
            let title = high <= large
                || (high <= 1.4 * a.h.min(b.h) as f64 && (a.w.max(b.w) as f64) < 1.5 * high);
            if level && title && gap <= apart[i].min(apart[j]) {
                let (a, b) = (find(&mut root, i), find(&mut root, j));
                root[a] = b;
            }
        }
        let least = LETTER_MM * self.px;
        let mut runs: HashMap<usize, Run> = HashMap::new();
        for i in 0..n {
            let r = self.box_of(i, down);
            let (w, h) = (r.w as f64, r.h as f64);
            if h < least {
                continue;
            }
            let letters = ((w / (0.8 * h)).round() as usize).clamp(1, 30);
            let run = runs.entry(find(&mut root, i)).or_insert(Run {
                rect: r,
                marks: Vec::new(),
                letters: 0,
                height: 0.0,
                sizes: Vec::new(),
            });
            run.rect = run.rect.unite(&r);
            run.marks.push(i);
            run.letters += letters;
            run.height = run.height.max(h);
            run.sizes.push((w, h));
        }
        // One mark alone is no row, however wide.
        runs.into_values().filter(|r| r.marks.len() > 1).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of 150 x 200 mm with `times` x 150 dots an inch.
    fn page(times: i32) -> BinaryImage {
        BinaryImage::new(886 * times as u32, 1181 * times as u32)
    }

    fn dpi(times: i32) -> (f64, f64) {
        (150.0 * times as f64, 150.0 * times as f64)
    }

    fn fill(page: &mut BinaryImage, times: i32, x: i32, y: i32, w: i32, h: i32, color: BWColor) {
        page.fill_rect(Rect::new(x * times, y * times, w * times, h * times), color);
    }

    /// A letter: a ring 1.5 mm wide and 2.4 mm high.
    fn letter(page: &mut BinaryImage, times: i32, x: i32, y: i32, turned: bool) {
        let (w, h) = if turned { (14, 9) } else { (9, 14) };
        fill(page, times, x, y, w, h, BWColor::Black);
        fill(page, times, x + 2, y + 2, w - 4, h - 4, BWColor::White);
    }

    /// Words of six letters, in `lines` lines of `words`.
    fn text(page: &mut BinaryImage, times: i32, (x, y): (i32, i32), words: i32, lines: i32) {
        for line in 0..lines {
            for word in 0..words {
                for i in 0..6 {
                    letter(page, times, x + word * 85 + i * 12, y + line * 28, false);
                }
            }
        }
    }

    /// Slanted strokes that cross each other, in a square of 50 mm.
    fn strokes(page: &mut BinaryImage, times: i32, x: i32, y: i32) {
        for k in 0..6 {
            for i in 0..240 {
                let down = (i + k * 45) % 290;
                fill(page, times, x + i, y + down, 3, 3, BWColor::Black);
                fill(page, times, x + i, y + 290 - down, 3, 3, BWColor::Black);
            }
        }
    }

    /// Whether the middle of the left side of a letter is left out.
    fn covers(drawings: &Drawings, times: i32, x: i32, y: i32) -> bool {
        drawings.covers(((x + 1) * times) as u32, ((y + 5) * times) as u32)
    }

    #[test]
    fn a_drawing_is_left_out_and_the_text_stays() {
        for times in [1, 2, 4] {
            let mut bw = page(times);
            text(&mut bw, times, (60, 60), 9, 6);
            strokes(&mut bw, times, 300, 450);
            // A label in the drawing, where nothing crosses it.
            fill(&mut bw, times, 340, 560, 120, 30, BWColor::White);
            text(&mut bw, times, (360, 568), 1, 1);
            // A rule under the text.
            fill(&mut bw, times, 60, 260, 700, 3, BWColor::Black);
            let found = drawings(&bw, dpi(times));
            assert_eq!(found.count, 1, "{times}");
            for (x, y) in [(60, 60), (72, 88), (740 - 85, 200), (360, 568), (408, 568)] {
                assert!(
                    !covers(&found, times, x, y),
                    "{times}: the letter at {x}, {y}"
                );
            }
            assert!(
                found.covers(400 * times as u32, 261 * times as u32),
                "{times}: the rule"
            );
            let (mut ink, mut left) = (0, 0);
            for y in 450 * times..745 * times {
                for x in 300 * times..545 * times {
                    let label = (330 * times..470 * times).contains(&x)
                        && (550 * times..600 * times).contains(&y);
                    if !label && bw.get(x as u32, y as u32) {
                        ink += 1;
                        left += !found.covers(x as u32, y as u32) as i32;
                    }
                }
            }
            assert!(
                left * 50 < ink,
                "{times}: {left} of {ink} pixels of the drawing stay"
            );
            // It is where the strokes are, not where the text is.
            let inside = |x: i32, y: i32| {
                let at = |r: &Rect| {
                    (r.x..r.right()).contains(&(x * times))
                        && (r.y..r.bottom()).contains(&(y * times))
                };
                found.areas.iter().any(at)
            };
            assert!(
                inside(420, 480) && inside(420, 575) && inside(420, 720),
                "{times}"
            );
            assert!(!inside(100, 90) && !inside(700, 200), "{times}");
        }
    }

    #[test]
    fn text_is_no_drawing() {
        let mut bw = page(2);
        text(&mut bw, 2, (60, 60), 9, 30);
        // A table: numbers in columns, between rules.
        for line in 0..6 {
            for column in 0..5 {
                for i in 0..3 {
                    letter(
                        &mut bw,
                        2,
                        80 + column * 140 + i * 12,
                        940 + line * 28,
                        false,
                    );
                }
            }
        }
        for column in 0..6 {
            fill(&mut bw, 2, 60 + column * 140, 930, 2, 180, BWColor::Black);
        }
        let found = drawings(&bw, dpi(2));
        assert_eq!((found.count, found.areas.len()), (0, 0));
        assert!(!covers(&found, 2, 60, 60) && !covers(&found, 2, 80, 940));
        assert!(
            found.covers(2 * 61, 2 * 1000),
            "the rules are left out all the same"
        );
        let none = drawings(&page(2), dpi(2));
        assert_eq!(none.count, 0);
        assert!(!none.covers(100, 100));
        assert_eq!(drawings(&BinaryImage::new(0, 0), dpi(2)).count, 0);
    }

    /// Light letters on a dark background are text; a dark area with none is a drawing.
    #[test]
    fn light_letters_are_no_drawing() {
        for times in [1, 2] {
            let mut bw = page(times);
            text(&mut bw, times, (60, 60), 9, 6);
            let mut letters = page(times);
            text(&mut letters, times, (70, 430), 6, 6);
            for (y0, dark) in [(400, letters.inverted()), (800, page(times).inverted())] {
                for y in y0 * times..(y0 + 220) * times {
                    for x in 40 * times..620 * times {
                        bw.set(x as u32, y as u32, dark.get(x as u32, y as u32));
                    }
                }
            }
            let found = drawings(&bw, dpi(times));
            assert_eq!(found.count, 1, "{times}");
            let covers = |x: i32, y: i32| found.covers((x * times) as u32, (y * times) as u32);
            for (x, y) in [(45, 405), (72, 435), (300, 424), (610, 610)] {
                assert!(!covers(x, y), "{times}: {x}, {y}");
            }
            assert!(covers(300, 900) && covers(60, 820), "{times}");
            let tops = found.areas.iter().map(|r| r.y / times);
            assert!(tops.clone().all(|y| y > 700), "{times}: {:?}", found.areas);
        }
    }

    /// The lines of a drawing make it larger; those of a frame around the page do not.
    #[test]
    fn a_drawing_has_its_lines() {
        let mut bw = page(2);
        text(&mut bw, 2, (60, 60), 9, 4);
        strokes(&mut bw, 2, 100, 500);
        for y in [600, 700] {
            fill(&mut bw, 2, 100, y, 650, 3, BWColor::Black);
        }
        fill(&mut bw, 2, 747, 600, 3, 103, BWColor::Black);
        let inside = |found: &Drawings, x: i32, y: i32| {
            let at = |r: &Rect| {
                (r.x..r.right()).contains(&(2 * x)) && (r.y..r.bottom()).contains(&(2 * y))
            };
            found.areas.iter().any(at)
        };
        let found = drawings(&bw, dpi(2));
        assert_eq!(found.count, 1);
        assert!(inside(&found, 700, 650) && !inside(&found, 700, 1000));
        for (x, y, w, h) in [
            (20, 20, 846, 3),
            (20, 1150, 846, 3),
            (20, 20, 3, 1133),
            (863, 20, 3, 1133),
        ] {
            fill(&mut bw, 2, x, y, w, h, BWColor::Black);
        }
        let framed = drawings(&bw, dpi(2));
        assert_eq!(framed.count, 1);
        assert!(inside(&framed, 700, 650) && !inside(&framed, 700, 1000));
        assert!(framed.covers(2 * 21, 2 * 800), "the frame is left out too");
    }

    /// The labels of a drawing that lies on its side are part of it; text that does so on a page
    /// with no other is that of a page to turn.
    #[test]
    fn turned_letters() {
        let labels = |bw: &mut BinaryImage| {
            for column in 0..12 {
                for word in 0..3 {
                    for i in 0..6 {
                        letter(bw, 2, 250 + column * 40, 400 + word * 110 + i * 12, true);
                    }
                }
            }
        };
        let mut bw = page(2);
        labels(&mut bw);
        let alone = drawings(&bw, dpi(2));
        assert_eq!(alone.count, 0);
        assert!(!covers(&alone, 2, 250, 400));
        text(&mut bw, 2, (60, 60), 9, 2);
        let found = drawings(&bw, dpi(2));
        assert_eq!(found.count, 1);
        assert!(covers(&found, 2, 250, 400) && covers(&found, 2, 490, 510));
        assert!(!covers(&found, 2, 60, 60));
    }

    #[test]
    fn boxes_make_the_shape() {
        let mut shape = BinaryImage::new(20, 20);
        shape.fill_rect(Rect::new(2, 3, 10, 5), BWColor::Black);
        shape.fill_rect(Rect::new(6, 8, 10, 4), BWColor::Black);
        shape.fill_rect(Rect::new(0, 15, 3, 1), BWColor::Black);
        let found = boxes(&shape);
        assert_eq!(found.len(), 3, "{found:?}");
        let mut again = BinaryImage::new(20, 20);
        for r in found {
            again.fill_rect(r, BWColor::Black);
        }
        assert_eq!(again, shape);
    }
}

//! Small marks that stand alone on a black-and-white page: specks of dirt, mostly, but also
//! the punctuation of a faint line or a piece of a dashed one. They are for a person to look
//! at: nothing is removed here, unlike in [`crate::speckles`].
//!
//! Marks near each other are taken as one first, so that the dots of a shaded drawing, the
//! dashes of a broken line and the letters of a word are no marks on their own. This is done on
//! a grid of cells ([`CELL_MM`]), of which the ink of the page makes some black.

use crate::binary::{BWColor, BinaryImage, Connectivity};
use crate::conncomp::{Component, ConnectivityMap, find_components};
use crate::geom::Rect;
use crate::morphology::dilate_brick;

/// The side of a cell of the grid.
const CELL_MM: f64 = 0.25;
/// Marks with up to this many cells between them are one: those up to 1 mm apart, and some up to
/// 1.5 mm.
const JOINED_CELLS: u32 = 4;
/// The longer side of the largest mark looked for.
pub const MAX_MARK_MM: f64 = 3.0;
/// How far the nearest ink is looked for.
pub const MAX_GAP_MM: f64 = 15.0;
/// The height of a letter.
const LETTER_MM: std::ops::RangeInclusive<f64> = 1.0..=7.0;
/// A mark of a text is at most this far from its letters, along the line: a letter of a
/// typewriter and a space.
const ALONG_LINE_MM: f64 = 4.0;
/// The same above or below them.
const ACROSS_LINE_MM: f64 = 1.5;
/// The letters of a line stand on it, or reach as high, within this.
const ON_LINE_MM: f64 = 0.35;
/// The next dash of a broken line is at most this far.
const NEXT_DASH_MM: f64 = 5.0;
/// A level or upright stroke from this length on may be a dash or a 1, when it leans at most
/// this much (the sine of the angle).
const DASH_MM: f64 = 1.4;
const DASH_LEANS: f64 = 0.14;
/// A mark as large as a letter on both sides may be one, when its strokes are at most this part
/// of its longer side: a blot is thicker.
const DRAWN_MM: f64 = 1.0;
const STROKE: f64 = 0.19;
/// The smallest letters of a row: those of a drawing.
const ROW_MM: f64 = 0.7;
/// How far what belongs with a mark is looked for, along a line or down a column: the text of a
/// list after its dash, the words around a sign, the line after one of a single dot, the next of
/// a row of marks.
const NEXT_MM: f64 = 10.0;
/// None of two marks of a row is larger than this many times the other.
const LIKE: f64 = 3.0;
/// The shortest dash of a list.
const LIST_DASH_MM: f64 = 0.8;
/// The parts of a colon or an equals sign are one right over the other, within this.
const OVER_MM: f64 = 0.2;

/// A mark that stands alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoneMark {
    /// Where its ink is, pixels.
    pub rect: Rect,
    /// The longer side of its largest piece, millimeters.
    pub size_mm: f64,
    /// The gap to the nearest other ink in millimeters, when it is within [`MAX_GAP_MM`].
    pub gap_mm: Option<f64>,
    /// What it may be, if not dirt.
    pub doubt: Option<Doubt>,
}

/// What a mark that stands alone may be, if not dirt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doubt {
    /// Beside letters, on their line or right above or below them: a period, a comma, an accent
    /// or a dash. Or between two words, under the first letter of a line (the dots that stand for
    /// the rest of a program), or of two parts, one over the other (a colon, an equals sign).
    Text,
    /// Of thin strokes, as large as a letter, or a row of small letters: a number in a drawing,
    /// or that of the page.
    Character,
    /// A level or upright stroke (a dash, a 1), shorter when it is level with text (the dash of a
    /// list), or one that goes on at its ends: a piece of a broken line.
    Line,
    /// Two more marks about as large are on its level, or right above and below it: the dashes
    /// of a list, the dots of a grid, the characters of a table. Dirt has no such order.
    Row,
}

/// The marks of `bw` from `min_mm` to [`MAX_MARK_MM`] that stand alone, from top to bottom; `dpi`
/// is its resolution. The single letters of a text ("a", "e", "o") are left out.
pub fn lone_marks(bw: &BinaryImage, dpi: (f64, f64), min_mm: f64) -> Vec<LoneMark> {
    let px = (dpi.0 / 25.4, dpi.1 / 25.4);
    if bw.is_empty() || !(px.0 > 0.0 && px.1 > 0.0) {
        return Vec::new();
    }
    let cell = (
        ((CELL_MM * px.0).round() as u32).max(1),
        ((CELL_MM * px.1).round() as u32).max(1),
    );
    let grid = inked_cells(bw, cell);
    let brick = (JOINED_CELLS + 1, JOINED_CELLS + 1);
    let (groups, found) = find_components(
        &dilate_brick(&grid, brick, BWColor::White),
        Connectivity::Conn8,
    );
    // The cells of a group reach beyond its ink on each side.
    let largest = MAX_MARK_MM + (JOINED_CELLS + 2) as f64 * CELL_MM;
    let mut marks = Vec::new();
    // All the small marks: the letters alone and the smallest specks too.
    let mut small = Vec::new();
    for group in &found {
        if group.rect.w.max(group.rect.h) as f64 * CELL_MM > largest {
            continue;
        }
        let area = Rect::new(
            group.rect.x * cell.0 as i32,
            group.rect.y * cell.1 as i32,
            group.rect.w * cell.0 as i32,
            group.rect.h * cell.1 as i32,
        )
        .intersect(&bw.rect());
        let its =
            |x: i32, y: i32| groups.label(x as u32 / cell.0, y as u32 / cell.1) == group.label;
        let Some(rect) = ink_of(bw, area, its) else {
            continue;
        };
        if (rect.w as f64 / px.0).max(rect.h as f64 / px.1) > MAX_MARK_MM {
            continue;
        }
        let around = Around::new(bw, rect, px);
        let Some(main) = around.main else { continue };
        let size_mm = around.mm(&main.rect);
        let size_mm = size_mm.0.max(size_mm.1);
        small.push((middle(&rect, px), size_mm));
        if size_mm < min_mm || around.is_letter_of_text() {
            continue;
        }
        marks.push(LoneMark {
            rect,
            size_mm,
            gap_mm: nearest(&grid, &groups, group.label, rect, cell),
            doubt: around.doubt(),
        });
    }
    for m in marks.iter_mut().filter(|m| m.doubt.is_none()) {
        if is_in_row((middle(&m.rect, px), m.size_mm), &small) {
            m.doubt = Some(Doubt::Row);
        }
    }
    marks.sort_by_key(|m| (m.rect.y, m.rect.x));
    marks
}

/// The middle of `r`, millimeters.
fn middle(r: &Rect, px: (f64, f64)) -> (f64, f64) {
    (
        (r.x as f64 + r.w as f64 / 2.0) / px.0,
        (r.y as f64 + r.h as f64 / 2.0) / px.1,
    )
}

/// Whether `mark` is in a row of three or more of the `small` marks, all about as large, across the
/// page or down it. Each is its middle and its size.
fn is_in_row(mark: ((f64, f64), f64), small: &[((f64, f64), f64)]) -> bool {
    let ((x, y), size) = mark;
    let (mut across, mut down) = (Vec::new(), Vec::new());
    for &(at, its) in small {
        if its.max(size) > LIKE * its.min(size) {
            continue;
        }
        let (dx, dy) = (at.0 - x, at.1 - y);
        if dy.abs() <= ON_LINE_MM {
            across.push(dx);
        }
        if dx.abs() <= ON_LINE_MM {
            down.push(dy);
        }
    }
    [across, down].into_iter().any(|mut row| {
        row.sort_by(f64::total_cmp);
        // The mark itself is at 0.
        let mut runs = row.chunk_by(|a, b| b - a <= NEXT_MM);
        runs.any(|run| run.len() > 2 && run.contains(&0.0))
    })
}

/// The cells of `bw` with any ink.
fn inked_cells(bw: &BinaryImage, cell: (u32, u32)) -> BinaryImage {
    let (w, h) = bw.size();
    let mut grid = BinaryImage::new(w.div_ceil(cell.0), h.div_ceil(cell.1));
    for y in 0..h {
        for (i, &word) in bw.line(y).iter().enumerate() {
            let first = i as u32 * 32;
            let mut word = word;
            while word != 0 {
                let x = first + word.leading_zeros();
                if x < w {
                    grid.set(x / cell.0, y / cell.1, true);
                }
                // The rest of this cell is known.
                let next = (x / cell.0 + 1) * cell.0 - first;
                word = if next >= 32 {
                    0
                } else {
                    word & (u32::MAX >> next)
                };
            }
        }
    }
    grid
}

/// The bounds of the ink of `bw` in `area` at the pixels that are `its`.
fn ink_of(bw: &BinaryImage, area: Rect, its: impl Fn(i32, i32) -> bool) -> Option<Rect> {
    let mut bounds: Option<Rect> = None;
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if bw.get(x as u32, y as u32) && its(x, y) {
                let p = Rect::new(x, y, 1, 1);
                bounds = Some(bounds.map_or(p, |b| b.unite(&p)));
            }
        }
    }
    bounds
}

/// The gap in millimeters between `rect` (pixels) and the nearest inked cell of another group
/// than `own`.
fn nearest(
    grid: &BinaryImage,
    groups: &ConnectivityMap,
    own: u32,
    rect: Rect,
    cell: (u32, u32),
) -> Option<f64> {
    let (w, h) = (grid.width() as i32, grid.height() as i32);
    let (x0, x1) = (rect.x / cell.0 as i32, (rect.right() - 1) / cell.0 as i32);
    let (y0, y1) = (rect.y / cell.1 as i32, (rect.bottom() - 1) / cell.1 as i32);
    let reach = (MAX_GAP_MM / CELL_MM).ceil() as i32 + 1;
    let mut best = MAX_GAP_MM / CELL_MM;
    let mut found = false;
    for y in (y0 - reach).max(0)..=(y1 + reach).min(h - 1) {
        let dy = ((y0 - y).max(y - y1).max(1) - 1) as f64;
        if dy > best {
            continue;
        }
        for x in (x0 - reach).max(0)..=(x1 + reach).min(w - 1) {
            let (cx, cy) = (x as u32, y as u32);
            if !grid.get(cx, cy) || groups.label(cx, cy) == own {
                continue;
            }
            let gap = (((x0 - x).max(x - x1).max(1) - 1) as f64).hypot(dy);
            if gap <= best {
                (best, found) = (gap, true);
            }
        }
    }
    found.then_some(best * CELL_MM)
}

/// A mark and what is around it.
struct Around {
    /// Pixels a millimeter.
    px: (f64, f64),
    map: ConnectivityMap,
    /// The mark in `map`.
    rect: Rect,
    pieces: Vec<Component>,
    /// The largest of its pieces.
    main: Option<Component>,
    /// The components of the ink around it.
    others: Vec<Component>,
}

/// The gap between two spans, negative where they overlap.
fn gap(a: (i32, i32), b: (i32, i32)) -> i32 {
    (a.0 - b.1).max(b.0 - a.1)
}

impl Around {
    fn new(bw: &BinaryImage, rect: Rect, px: (f64, f64)) -> Self {
        let reach = NEXT_MM + LETTER_MM.end() / 2.0;
        let (dx, dy) = ((reach * px.0) as i32, (reach * px.1) as i32);
        let area = Rect::new(rect.x - dx, rect.y - dy, rect.w + 2 * dx, rect.h + 2 * dy)
            .intersect(&bw.rect());
        let here = Rect::new(rect.x - area.x, rect.y - area.y, rect.w, rect.h);
        let (map, all) = find_components(&bw.crop(area), Connectivity::Conn8);
        let (pieces, others): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|c| c.rect.intersect(&here) == c.rect);
        Self {
            px,
            map,
            rect: here,
            main: pieces.iter().copied().max_by_key(|c| c.pixels),
            pieces,
            others,
        }
    }

    fn mm(&self, r: &Rect) -> (f64, f64) {
        (r.w as f64 / self.px.0, r.h as f64 / self.px.1)
    }

    /// The letters around it, with the gaps to them in millimeters, across and down, negative
    /// where the mark and the letter overlap.
    fn letters(&self) -> impl Iterator<Item = (&Component, (f64, f64))> {
        self.others.iter().filter_map(|c| {
            let (wide, high) = self.mm(&c.rect);
            let letter = LETTER_MM.contains(&wide.max(high)) && wide.min(high) >= 0.3;
            letter.then(|| {
                let (a, b) = (&self.rect, &c.rect);
                let x = gap((a.x, a.right()), (b.x, b.right())) as f64 / self.px.0;
                let y = gap((a.y, a.bottom()), (b.y, b.bottom())) as f64 / self.px.1;
                (c, (x, y))
            })
        })
    }

    /// Whether the mark is a letter of a text, a word of its own ("a", "e") or the letter of a
    /// name: as high as another beside it, on the same line. Text may run up the page too.
    fn is_letter_of_text(&self) -> bool {
        let Some(main) = self.main else { return false };
        let (wide, high) = self.mm(&main.rect);
        if wide.min(high) < 0.6 || wide.max(high) < *LETTER_MM.start() {
            return false;
        }
        let like = |a: f64, b: f64| a >= 0.6 * b && a <= 1.7 * b;
        let near = |a: i32, b: i32, px: f64| (a - b).abs() as f64 / px <= ON_LINE_MM;
        self.letters().any(|(c, (x, y))| {
            let (a, b) = (&main.rect, &c.rect);
            let (w, h) = self.mm(b);
            let across = (0.0..=1.5 * ALONG_LINE_MM).contains(&x)
                && like(high, h)
                && (near(a.bottom(), b.bottom(), self.px.1) || near(a.y, b.y, self.px.1));
            let down = (0.0..=1.5 * ALONG_LINE_MM).contains(&y)
                && like(wide, w)
                && near(a.right(), b.right(), self.px.0)
                && near(a.x, b.x, self.px.0);
            across || down
        })
    }

    fn doubt(&self) -> Option<Doubt> {
        let beside = self.letters().any(|(_, (x, y))| {
            (y <= 0.3 && (0.0..=ALONG_LINE_MM).contains(&x))
                || (x <= 0.0 && (0.0..=ACROSS_LINE_MM).contains(&y))
        });
        if beside || self.is_between_words() {
            Some(Doubt::Text)
        } else if self.is_dash() || self.is_between_dashes() || self.is_dash_of_list() {
            Some(Doubt::Line)
        } else if self.is_drawn() || self.is_row() {
            Some(Doubt::Character)
        } else if self.is_of_two_parts() || self.is_at_start_of_lines() {
            Some(Doubt::Text)
        } else {
            None
        }
    }

    /// Whether letters are on both sides of the mark, on its level.
    fn is_between_words(&self) -> bool {
        let mut sides = [false; 2];
        for (c, (x, y)) in self.letters() {
            if y <= -ON_LINE_MM && (0.0..=NEXT_MM).contains(&x) {
                sides[(c.rect.x > self.rect.x) as usize] = true;
            }
        }
        sides == [true; 2]
    }

    /// Whether the mark is a level stroke, with a letter on its level, as far as the text of a
    /// list is from its dash.
    fn is_dash_of_list(&self) -> bool {
        let level = |a: &Axis| 2.0 * a.half >= LIST_DASH_MM && a.dir.1.abs() <= DASH_LEANS;
        let Some(main) = self
            .main
            .filter(|m| self.axis(m).is_some_and(|a| level(&a)))
        else {
            return false;
        };
        let y = main.rect.y as f64 + main.rect.h as f64 / 2.0;
        self.letters().any(|(c, (x, _))| {
            let at = (y - c.rect.y as f64) / c.rect.h as f64;
            (0.0..=NEXT_MM).contains(&x) && (0.25..=0.85).contains(&at)
        })
    }

    /// Whether the mark is of two parts, one right over the other, or beside it in text that runs
    /// up the page.
    fn is_of_two_parts(&self) -> bool {
        let Some(main) = self.main else { return false };
        let large = self.pieces.iter().filter(|c| c.pixels * 5 >= main.pixels);
        let large: Vec<(f64, f64)> = large.map(|c| middle(&c.rect, self.px)).collect();
        let &[a, b] = &large[..] else { return false };
        let (dx, dy) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        dx.min(dy) <= OVER_MM && dx.max(dy) > OVER_MM
    }

    /// Whether the mark is under the first letter of a line of text, or over it.
    fn is_at_start_of_lines(&self) -> bool {
        let x = middle(&self.rect, self.px).0;
        let mut over = self.letters().filter(|(c, (_, y))| {
            let sides = [c.rect.x, c.rect.right()].map(|x| x as f64 / self.px.0);
            (0.0..=NEXT_MM).contains(y) && (sides[0] - OVER_MM..=sides[1] + OVER_MM).contains(&x)
        });
        over.any(|(c, _)| {
            let (mut before, mut after) = (0, 0);
            for (o, _) in self.letters() {
                let (a, b) = (&c.rect, &o.rect);
                if 2 * gap((a.y, a.bottom()), (b.y, b.bottom())) > -a.h.min(b.h) {
                    continue;
                }
                let gaps = [a.x - b.right(), b.x - a.right()].map(|g| g as f64 / self.px.0);
                before += (0.0..=ALONG_LINE_MM).contains(&gaps[0]) as u32;
                after += (0.0..=NEXT_MM).contains(&gaps[1]) as u32;
            }
            before == 0 && after >= 3
        })
    }

    /// Whether the mark is as large as a letter, and its largest piece of thin strokes, unlike a
    /// blot, and of more than one, unlike a hair or a scratch.
    fn is_drawn(&self) -> bool {
        let Some(main) = self.main else { return false };
        let (wide, high) = self.mm(&self.rect);
        if wide.min(high) < DRAWN_MM
            || wide.max(high) > 2.5 * wide.min(high)
            || self.axis(&main).is_some_and(|a| a.straight)
        {
            return false;
        }
        // Twice the area by the outline is the width of a stroke.
        let (a, mut edges) = (&main.rect, 0u32);
        let ink = |x: i32, y: i32| {
            (0..self.map.width as i32).contains(&x)
                && (0..self.map.height as i32).contains(&y)
                && self.map.label(x as u32, y as u32) == main.label
        };
        for y in a.y..a.bottom() {
            for x in a.x..a.right() {
                if ink(x, y) {
                    let sides = [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)];
                    edges += sides.iter().filter(|(x, y)| !ink(*x, *y)).count() as u32;
                }
            }
        }
        let stroke = 2.0 * main.pixels as f64 / edges.max(1) as f64;
        stroke <= STROKE * a.w.max(a.h) as f64
    }

    /// Whether the mark is of pieces in a row, all as high, as the letters of a small word are,
    /// across the page or up it.
    fn is_row(&self) -> bool {
        let Some(main) = self.main else { return false };
        // The specks among them do not count.
        let mut large = self.pieces.iter().filter(|c| c.pixels * 5 >= main.pixels);
        let near = |a: i32, b: i32, px: f64| (a - b).abs() as f64 / px <= ON_LINE_MM;
        let (wide, high) = self.mm(&main.rect);
        let (mut across, mut down) = (high >= ROW_MM, wide >= ROW_MM);
        let mut n = 0;
        for c in &mut large {
            let (a, b) = (&main.rect, &c.rect);
            across &= near(a.y, b.y, self.px.1) && near(a.bottom(), b.bottom(), self.px.1);
            down &= near(a.x, b.x, self.px.0) && near(a.right(), b.right(), self.px.0);
            n += 1;
        }
        n > 1 && (across || down)
    }

    /// Whether the mark is a dash, or a stroke with ink past both of its ends, or past one of
    /// them another in the same direction.
    fn is_dash(&self) -> bool {
        let Some(main) = self.main else { return false };
        let Some(own) = self.axis(&main) else {
            return false;
        };
        if 2.0 * own.half >= DASH_MM && own.dir.0.abs().min(own.dir.1.abs()) <= DASH_LEANS {
            return true;
        }
        let mut ends = [false; 2];
        for c in &self.others {
            // The part of it in the corridor past each end.
            let (mut past, mut inside) = ([false; 2], false);
            for y in c.rect.y..c.rect.bottom() {
                for x in c.rect.x..c.rect.right() {
                    if self.map.label(x as u32, y as u32) != c.label {
                        continue;
                    }
                    let (along, off) = own.place(x as f64 / self.px.0, y as f64 / self.px.1);
                    let beyond = along.abs() - own.half;
                    if off.abs() <= 0.5 && (0.0..=NEXT_DASH_MM).contains(&beyond) {
                        past[(along > 0.0) as usize] = true;
                        inside = true;
                    }
                }
            }
            if !inside {
                continue;
            }
            ends = [ends[0] || past[0], ends[1] || past[1]];
            let same = self
                .axis(c)
                .is_some_and(|o| (o.dir.0 * own.dir.1 - o.dir.1 * own.dir.0).abs() < 0.2);
            if same || ends == [true; 2] {
                return true;
            }
        }
        false
    }

    /// Whether strokes on both sides of the mark lead to it: the dot of a line of dashes and dots.
    fn is_between_dashes(&self) -> bool {
        let center = middle(&self.rect, self.px);
        let mut from: Vec<(f64, f64)> = Vec::new();
        for c in &self.others {
            let Some(axis) = self.axis(c).filter(|a| a.straight) else {
                continue;
            };
            let (along, off) = axis.place(center.0, center.1);
            if off.abs() <= 0.5 && (0.0..=NEXT_DASH_MM).contains(&(along.abs() - axis.half)) {
                let d = (center.0 - axis.center.0, center.1 - axis.center.1);
                if from.iter().any(|o| o.0 * d.0 + o.1 * d.1 < 0.0) {
                    return true;
                }
                from.push(d);
            }
        }
        false
    }

    /// The direction of a long component; `None` for one that is not long.
    fn axis(&self, c: &Component) -> Option<Axis> {
        let (mut n, mut sx, mut sy, mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for y in c.rect.y..c.rect.bottom() {
            for x in c.rect.x..c.rect.right() {
                if self.map.label(x as u32, y as u32) == c.label {
                    let (x, y) = (x as f64 / self.px.0, y as f64 / self.px.1);
                    n += 1.0;
                    sx += x;
                    sy += y;
                    xx += x * x;
                    yy += y * y;
                    xy += x * y;
                }
            }
        }
        let (mx, my) = (sx / n, sy / n);
        let (vx, vy, vxy) = (xx / n - mx * mx, yy / n - my * my, xy / n - mx * my);
        let half = ((vx - vy) / 2.0).hypot(vxy);
        let (long, short) = ((vx + vy) / 2.0 + half, (vx + vy) / 2.0 - half);
        // The spreads along and across it: a dash is twice as long as it is thick, or more.
        if long < 4.0 * short.max(0.0) || long <= 0.0 {
            return None;
        }
        let angle = 0.5 * (2.0 * vxy).atan2(vx - vy);
        Some(Axis {
            center: (mx, my),
            dir: (angle.cos(), angle.sin()),
            // That of an even stroke.
            half: (3.0 * long).sqrt(),
            straight: long >= 12.0 * short,
        })
    }
}

/// The middle line of a stroke, millimeters.
struct Axis {
    center: (f64, f64),
    dir: (f64, f64),
    half: f64,
    /// It is a straight stroke, over three times as long as it is thick.
    straight: bool,
}

impl Axis {
    /// How far a point is along the line from its middle, and off it.
    fn place(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.center.0, y - self.center.1);
        (
            dx * self.dir.0 + dy * self.dir.1,
            dx * self.dir.1 - dy * self.dir.0,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPI: (f64, f64) = (600.0, 600.0);
    /// Pixels of `mm`.
    fn px(mm: f64) -> i32 {
        (mm * 600.0 / 25.4).round() as i32
    }

    struct Page(BinaryImage);

    impl Page {
        fn new() -> Self {
            Self(BinaryImage::new(px(100.0) as u32, px(60.0) as u32))
        }

        /// A black box, millimeters.
        fn ink(&mut self, x: f64, y: f64, w: f64, h: f64) {
            let r = Rect::new(px(x), px(y), px(w), px(h));
            self.0.fill_rect(r, BWColor::Black);
        }

        /// A letter of strokes 0.3 mm wide: a box, hollow.
        fn letter(&mut self, x: f64, y: f64, w: f64, h: f64) {
            self.ink(x, y, w, h);
            let inside = Rect::new(px(x + 0.3), px(y + 0.3), px(w - 0.6), px(h - 0.6));
            self.0.fill_rect(inside, BWColor::White);
        }

        /// The marks found: where they begin, millimeters, and what they may be.
        fn marks(&self) -> Vec<(i32, i32, Option<Doubt>)> {
            let mm = |v: i32| (v as f64 * 25.4 / 600.0).round() as i32;
            lone_marks(&self.0, DPI, 0.5)
                .iter()
                .map(|m| (mm(m.rect.x), mm(m.rect.y), m.doubt))
                .collect()
        }
    }

    #[test]
    fn a_blot_away_from_everything_is_found() {
        let mut page = Page::new();
        page.ink(20.0, 20.0, 1.2, 1.0);
        // Under the smallest size, and over the largest.
        page.ink(60.0, 20.0, 0.3, 0.3);
        page.ink(70.0, 40.0, 4.0, 4.0);
        assert_eq!(page.marks(), [(20, 20, None)]);
        let mark = lone_marks(&page.0, DPI, 0.5)[0];
        assert_eq!(mark.rect, Rect::new(px(20.0), px(20.0), px(1.2), px(1.0)));
        assert!((mark.size_mm - 1.2).abs() < 0.05, "{}", mark.size_mm);
        // The nearest ink is the small speck at 60 mm: too far.
        assert_eq!(mark.gap_mm, None);
        page.ink(26.0, 20.0, 0.3, 0.3);
        let gap = lone_marks(&page.0, DPI, 0.5)[0].gap_mm.unwrap();
        assert!((gap - 4.8).abs() <= 0.5, "{gap}");
        assert!(lone_marks(&BinaryImage::new(0, 0), DPI, 0.5).is_empty());
    }

    /// The dots that shade a drawing, and a row of them, are one thing.
    #[test]
    fn dots_near_each_other_are_no_marks() {
        let mut page = Page::new();
        for i in 0..20 {
            for j in 0..10 {
                page.ink(20.0 + i as f64 * 1.1, 20.0 + j as f64 * 1.1, 0.6, 0.6);
            }
            page.ink(20.0 + i as f64 * 1.1, 45.0, 0.6, 0.6);
        }
        assert_eq!(page.marks(), []);
    }

    /// Words of letters 2.5 mm apart, as of a typewriter.
    #[test]
    fn letters_and_their_punctuation_are_told_from_dirt() {
        let mut page = Page::new();
        for i in [0, 1, 2, 3, 5, 7, 8, 9] {
            page.letter(10.0 + i as f64 * 2.5, 20.0, 1.8, 2.0);
        }
        // The letter at 22.5 mm is a word: nothing to look at. A period may be ink, and so may
        // a dash between words.
        page.ink(36.2, 21.5, 0.6, 0.5);
        for x in [10.0, 12.5, 15.0, 23.4, 25.9] {
            page.letter(x, 30.0, 1.8, 2.0);
        }
        page.ink(19.3, 30.9, 1.6, 0.4);
        // A blot between the lines.
        page.ink(20.0, 25.4, 0.9, 0.9);
        let text = Some(Doubt::Text);
        assert_eq!(
            page.marks(),
            [(36, 22, text), (20, 25, None), (19, 31, text)]
        );
    }

    #[test]
    fn a_number_alone_and_the_dashes_of_a_line_may_be_ink() {
        let mut page = Page::new();
        page.letter(20.0, 40.0, 1.6, 2.4);
        // The same size, but a blot.
        page.ink(40.0, 40.0, 1.6, 2.4);
        // Dashes that go down to the right, 2 mm apart.
        let mut dash = |x: f64, y: f64| {
            for i in 0..px(1.6) {
                let x = px(x) + i;
                let r = Rect::new(x, px(y) + i / 2, px(0.3), px(0.3));
                page.0.fill_rect(r, BWColor::Black);
            }
        };
        dash(60.0, 20.0);
        dash(63.6, 21.8);
        dash(67.2, 23.6);
        // Two small letters, one over the other: a number that runs up the page.
        page.ink(80.0, 20.0, 1.1, 0.8);
        page.ink(80.1, 21.1, 1.0, 0.9);
        // Blots as near each other, not in a row.
        page.ink(90.0, 20.0, 1.1, 0.8);
        page.ink(91.2, 21.1, 0.9, 0.9);
        // The dot of a line of dashes and dots, and one beside it.
        page.ink(30.0, 10.0, 6.0, 0.3);
        page.ink(38.0, 9.8, 0.7, 0.7);
        page.ink(40.7, 10.0, 6.0, 0.3);
        page.ink(38.0, 6.0, 0.7, 0.7);
        // One that leans the other way, alone.
        for i in 0..px(1.6) {
            let r = Rect::new(px(10.0) + i, px(52.0) - i / 2, px(0.3), px(0.3));
            page.0.fill_rect(r, BWColor::Black);
        }
        // A level one, alone.
        page.ink(80.0, 50.0, 1.8, 0.4);
        let line = Some(Doubt::Line);
        assert_eq!(
            page.marks(),
            [
                (38, 6, None),
                (38, 10, line),
                (60, 20, line),
                (80, 20, Some(Doubt::Character)),
                (90, 20, None),
                (64, 22, line),
                (67, 24, line),
                (20, 40, Some(Doubt::Character)),
                (40, 40, None),
                (80, 50, line),
                (10, 51, None),
            ]
        );
    }

    /// What a text has apart from its words, and dirt near it.
    #[test]
    fn signs_apart_from_the_words_may_be_ink() {
        let mut page = Page::new();
        let mut line = |x: f64, y: f64| {
            for i in 0..5 {
                page.letter(x + i as f64 * 2.5, y, 1.8, 2.0);
            }
        };
        line(30.0, 10.0);
        line(30.0, 16.0);
        line(55.0, 16.0);
        line(30.0, 40.0);
        // The dash of a list, 6 mm before its text, and the same stroke far from any.
        page.ink(22.9, 11.0, 1.1, 0.4);
        page.ink(80.0, 50.0, 1.1, 0.4);
        // A sign between two words, 5 mm from each, and what is as far from one only.
        page.ink(48.0, 16.6, 1.0, 0.9);
        page.ink(74.0, 16.6, 1.0, 0.9);
        // The dot of a line with nothing else, and one under the third letter.
        page.ink(30.6, 21.4, 0.7, 0.6);
        page.ink(35.6, 21.4, 0.7, 0.6);
        page.ink(30.6, 54.0, 0.7, 0.6);
        // A colon, and two blots that are not one over the other.
        page.ink(10.0, 30.0, 0.6, 0.6);
        page.ink(10.1, 31.2, 0.6, 0.6);
        page.ink(20.0, 30.0, 0.7, 0.6);
        page.ink(20.6, 31.2, 0.7, 0.6);
        let (text, line) = (Some(Doubt::Text), Some(Doubt::Line));
        assert_eq!(
            page.marks(),
            [
                (23, 11, line),
                (48, 17, text),
                (74, 17, None),
                (31, 21, text),
                (36, 21, None),
                (10, 30, text),
                (20, 30, None),
                (80, 50, None),
                (31, 54, None),
            ]
        );
    }

    /// The dashes of a list, too short to be taken for dashes one by one, and marks along an
    /// edge at uneven steps; dirt is not in order.
    #[test]
    fn marks_in_a_row_may_be_ink() {
        let mut page = Page::new();
        for i in 0..4 {
            page.ink(20.0, 10.0 + i as f64 * 4.0, 1.0, 0.6);
        }
        for x in [40.0, 45.0, 54.0] {
            page.ink(x, 50.0, 0.9, 0.7);
        }
        // Two in a row, and a third that is far larger, or farther.
        for (x, side) in [(60.0, 0.8), (65.0, 0.8), (70.0, 2.5), (90.0, 0.8)] {
            page.ink(x, 20.0, side, side);
        }
        // None of these is on the level of another.
        for (x, y) in [(70.0, 40.0), (74.0, 41.0), (78.0, 42.0), (82.0, 41.5)] {
            page.ink(x, y, 0.8, 0.8);
        }
        for (x, y, doubt) in page.marks() {
            let row = x == 20 || y == 50;
            assert_eq!(doubt, row.then_some(Doubt::Row), "{x}, {y}");
        }
        assert_eq!(page.marks().len(), 15);
    }

    /// At another resolution in each direction.
    #[test]
    fn the_resolution_may_differ_by_direction() {
        let mut bw = BinaryImage::new(1200, 1200);
        bw.fill_rect(Rect::new(400, 400, 12, 24), BWColor::Black);
        let marks = lone_marks(&bw, (300.0, 600.0), 0.5);
        assert_eq!(marks.len(), 1);
        assert!((marks[0].size_mm - 1.016).abs() < 1e-6);
        assert_eq!(marks[0].doubt, None);
    }
}

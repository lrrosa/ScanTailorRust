//! Punched holes: a row of round or square holes along an edge of a page, made for a spiral,
//! comb, wire or ring binding. Where the background behind the paper is dark, the scan shows
//! them as dark blobs, which are not content: the detection of the content box, the cut of an
//! offcut and the ink looked for outside a content box leave them out. An addition of this
//! port; ScanTailor has none.
//!
//! A row of holes is told from the ink of the page by its shape: solid blobs of the same size
//! and at the same distance from the edge of the paper, close to it (bindings punch within
//! about 12 mm of it, inside the margins of a page), at regular intervals along it, with nothing
//! between them and the edge. A short row also has no ink beside most of its holes (a column of
//! bullets has text beside every one); a long one, along most of the edge (a spiral binding),
//! may have text close to it. A hole that touches a line (the frame of a box, a rule) is
//! separated from it first: an opening of the image keeps the solid blobs and drops the thin
//! lines and the strokes of letters.
//!
//! Where the background is light, the scan shows only the shadows at the ends of the holes: see
//! [`super::slots`].

use scantailor_imageproc::conncomp::{Component, find_components};
use scantailor_imageproc::morphology::open_brick;
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, PointF, Rect};

use crate::geometry::MM_PER_INCH;

/// Smallest and largest sides of a hole, millimeters.
const MIN_HOLE_MM: f64 = 2.5;
const MAX_HOLE_MM: f64 = 14.0;
/// The longer side of a hole is at most this many times its shorter one (comb binding slots).
const MAX_ELONGATION: f64 = 3.0;
/// The part of its bounding box a hole fills at least (a disk fills 0.785 of it).
const MIN_FILL: f64 = 0.6;
/// How far from the edge of the paper the center of a hole may be, millimeters (ISO 838 punches
/// 12 mm from it; spiral and comb bindings closer).
const MAX_EDGE_MM: f64 = 14.0;
/// What is thinner than this (millimeters), lines and strokes, is not looked at for holes.
const THIN_MM: f64 = 1.2;
/// Two holes alone make a row only when they are this large (a two-hole punch), millimeters.
const MIN_PAIR_HOLE_MM: f64 = 4.0;
/// And this far apart, millimeters.
const MIN_PAIR_GAP_MM: f64 = 40.0;
/// A longer row runs along this much of its edge at least, millimeters: the bold letters of a
/// logo at the top of a page are blobs in a row too.
const MIN_ROW_MM: f64 = 40.0;
/// What is darker than this part of the paper may be the shadow of a hole.
const PALE: f64 = 0.9;
/// Ink beside a hole, on the side of the page, within this distance (millimeters) makes it
/// look like a bullet of a list.
const BESIDE_MM: f64 = 3.0;
/// A row of at least this many holes, along at least [`LONG_ROW_SPAN`] of its edge, is a
/// binding whatever lies beside it.
const LONG_ROW_HOLES: usize = 8;
const LONG_ROW_SPAN: f64 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Top,
    Right,
    Bottom,
}

/// A row of punched holes along an edge of a page.
#[derive(Clone, Debug, PartialEq)]
pub struct HoleRow {
    pub edge: Edge,
    /// The bounding boxes of the holes, in order along the edge.
    pub holes: Vec<Rect>,
}

/// A component seen along an edge: its position across the edge (`p`, from the edge inwards)
/// and along it (`q`), and its size across and along.
#[derive(Clone, Copy, Debug)]
struct Seen {
    index: usize,
    p: f64,
    q: f64,
    size_p: f64,
    size_q: f64,
}

/// The rows of punched holes of `bw`, a page at `dpi` where black is ink (and what lies outside
/// the paper, when it touches the borders of the image).
pub fn find_hole_rows(bw: &BinaryImage, dpi: u32) -> Vec<HoleRow> {
    let px_per_mm = dpi as f64 / MM_PER_INCH;
    let thin = ((THIN_MM * px_per_mm).round() as u32).max(3);
    let solid = open_brick(bw, (thin, thin), BWColor::White);
    let (_, blobs) = find_components(&solid, Connectivity::Conn8);
    let (_, ink) = find_components(bw, Connectivity::Conn8);
    let paper = EDGES.map(|e| paper_edge(bw, e));
    let mut rows = hole_rows(&blobs, &ink, bw.size(), paper, px_per_mm);
    // The holes over a light background, which are not dark. Where some of a row are, the row
    // with more of them is the whole one.
    for row in super::slots::slot_rows(bw, EDGES, px_per_mm) {
        match rows.iter_mut().find(|r| r.edge == row.edge) {
            Some(r) if r.holes.len() >= row.holes.len() => {}
            Some(r) => *r = row,
            None => rows.push(row),
        }
    }
    rows
}

const EDGES: [Edge; 4] = [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom];

/// How far the edge of the paper lies from `edge` of `bw`: the median length of the black runs
/// from that edge (the background of the scanner, or what lies outside the page), over the
/// middle of the page.
fn paper_edge(bw: &BinaryImage, edge: Edge) -> f64 {
    let (w, h) = bw.size();
    let (across, along) = match edge {
        Edge::Left | Edge::Right => (w, h),
        Edge::Top | Edge::Bottom => (h, w),
    };
    let black = |p: u32, q: u32| match edge {
        Edge::Left => bw.get(p, q),
        Edge::Right => bw.get(w - 1 - p, q),
        Edge::Top => bw.get(q, p),
        Edge::Bottom => bw.get(q, h - 1 - p),
    };
    let step = (along / 64).max(1) as usize;
    let mut runs: Vec<f64> = (along / 10..along - along / 10)
        .step_by(step)
        .map(|q| (0..across / 2).take_while(|&p| black(p, q)).count() as f64)
        .collect();
    runs.sort_by(f64::total_cmp);
    runs.get(runs.len() / 2).copied().unwrap_or(0.0)
}

/// Removes the rows of punched holes of `bw` (see [`find_hole_rows`]); returns them.
pub fn remove_hole_rows(bw: &mut BinaryImage, dpi: u32) -> Vec<HoleRow> {
    let rows = find_hole_rows(bw, dpi);
    erase(bw, &rows, dpi, 1);
    if !rows.is_empty() {
        log::debug!(
            "punched holes: {}",
            rows.iter()
                .map(|r| format!("{} along the {:?} edge", r.holes.len(), r.edge))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    rows
}

/// Removes the rows of slots of `bw` whose shadows are too pale to be ink, but for a few specks of
/// them: they are looked for in `gray`, the page `bw` was made from, along the edges without
/// another row. `outline` is that of the page, black outside it.
pub(super) fn remove_pale_slots(
    bw: &mut BinaryImage,
    gray: &GrayImage,
    outline: &[PointF],
    rows: &[HoleRow],
    dpi: u32,
) {
    // Most of a page is paper.
    let histogram = gray.histogram();
    let half = histogram.iter().map(|&n| n as u64).sum::<u64>() / 2;
    let mut below = 0;
    let paper = histogram
        .iter()
        .position(|&n| {
            below += n as u64;
            below > half
        })
        .unwrap_or(0);
    let mut pale = BinaryImage::from_gray(gray, (PALE * paper as f64) as u8);
    fill_except(&mut pale, BWColor::Black, outline);
    let mut found = super::slots::slot_rows(&pale, EDGES, dpi as f64 / MM_PER_INCH);
    found.retain(|f| rows.iter().all(|r| r.edge != f.edge));
    for r in &found {
        log::debug!("pale slots: {} along the {:?} edge", r.holes.len(), r.edge);
    }
    erase(bw, &found, dpi, 1);
}

/// Whitens the holes of `rows`, found at `dpi`, in `bw`, an image `times` larger.
pub(super) fn erase(bw: &mut BinaryImage, rows: &[HoleRow], dpi: u32, times: i32) {
    // The ragged rim of a hole too.
    let rim = (0.35 * dpi as f64 / MM_PER_INCH).ceil() as i32;
    for hole in rows.iter().flat_map(|r| &r.holes) {
        let r = Rect::new(
            times * (hole.x - rim),
            times * (hole.y - rim),
            times * (hole.w + 2 * rim),
            times * (hole.h + 2 * rim),
        );
        bw.fill_rect(r.intersect(&bw.rect()), BWColor::White);
    }
}

/// The rows of holes among `comps`, the solid blobs of a page of `w x h` pixels whose ink is
/// `ink` (its components) and whose paper begins `paper` pixels from its edges (in the order of
/// [`EDGES`]).
fn hole_rows(
    comps: &[Component],
    ink: &[Component],
    (w, h): (u32, u32),
    paper: [f64; 4],
    px_per_mm: f64,
) -> Vec<HoleRow> {
    let (wf, hf) = (w as f64, h as f64);
    let touches_border =
        |r: &Rect| r.x <= 0 || r.y <= 0 || r.right() >= w as i32 || r.bottom() >= h as i32;
    let is_hole_shaped = |c: &Component| {
        let r = c.rect;
        let (lo, hi) = (r.w.min(r.h) as f64, r.w.max(r.h) as f64);
        lo >= MIN_HOLE_MM * px_per_mm
            && hi <= MAX_HOLE_MM * px_per_mm
            && hi <= MAX_ELONGATION * lo
            && c.pixels as f64 >= MIN_FILL * r.area() as f64
            && !touches_border(&r)
    };
    let candidates: Vec<usize> = (0..comps.len())
        .filter(|&i| is_hole_shaped(&comps[i]))
        .collect();
    if candidates.len() < 2 {
        return Vec::new();
    }
    // The other ink, which may lie between a row and its edge or beside a hole; specks aside.
    let speck = px_per_mm * px_per_mm;
    let others: Vec<Rect> = ink
        .iter()
        .filter(|c| c.pixels as f64 >= speck && !touches_border(&c.rect) && !is_hole_shaped(c))
        .map(|c| c.rect)
        .collect();

    let mut rows = Vec::new();
    for (edge, paper) in EDGES.into_iter().zip(paper) {
        let along = match edge {
            Edge::Left | Edge::Right => hf,
            Edge::Top | Edge::Bottom => wf,
        };
        let seen: Vec<Seen> = candidates
            .iter()
            .map(|&i| seen_from(edge, i, &comps[i].rect, wf, hf))
            .filter(|s| s.p - paper <= MAX_EDGE_MM * px_per_mm)
            .collect();
        if let Some(row) = best_row(&seen, px_per_mm)
            && nothing_outside(edge, &row, comps, &others, wf, hf)
            && (is_long(&row, along) || mostly_alone(edge, &row, comps, &others, px_per_mm, wf, hf))
        {
            let mut holes: Vec<(f64, Rect)> =
                row.iter().map(|s| (s.q, comps[s.index].rect)).collect();
            holes.sort_by(|a, b| a.0.total_cmp(&b.0));
            rows.push(HoleRow {
                edge,
                holes: holes.into_iter().map(|(_, r)| r).collect(),
            });
        }
    }
    rows
}

fn seen_from(edge: Edge, index: usize, r: &Rect, w: f64, h: f64) -> Seen {
    let (cx, cy) = (r.x as f64 + 0.5 * r.w as f64, r.y as f64 + 0.5 * r.h as f64);
    let (rw, rh) = (r.w as f64, r.h as f64);
    let (p, q, size_p, size_q) = match edge {
        Edge::Left => (cx, cy, rw, rh),
        Edge::Right => (w - cx, cy, rw, rh),
        Edge::Top => (cy, cx, rh, rw),
        Edge::Bottom => (h - cy, cx, rh, rw),
    };
    Seen {
        index,
        p,
        q,
        size_p,
        size_q,
    }
}

/// The largest group of `seen` at the same distance from the edge, of the same size and at
/// regular intervals along it, if it makes a row of holes.
fn best_row(seen: &[Seen], px_per_mm: f64) -> Option<Vec<Seen>> {
    let mut best: Option<Vec<Seen>> = None;
    for s in seen {
        let tol_p = (1.5 * px_per_mm).max(0.35 * s.size_p);
        let alike = |o: &Seen| {
            (o.p - s.p).abs() <= tol_p
                && (o.size_p - s.size_p).abs() <= 0.3 * s.size_p
                && (o.size_q - s.size_q).abs() <= 0.3 * s.size_q
        };
        let group: Vec<Seen> = seen.iter().filter(|o| alike(o)).copied().collect();
        if best.as_ref().is_none_or(|b| group.len() > b.len()) {
            best = Some(group);
        }
    }
    let mut row = best?;
    row.sort_by(|a, b| a.q.total_cmp(&b.q));
    let gaps: Vec<f64> = row.windows(2).map(|p| p[1].q - p[0].q).collect();
    let size_q = median(row.iter().map(|s| s.size_q).collect());
    match row.len() {
        0 | 1 => None,
        2 => {
            let round = row.iter().all(|s| {
                s.size_p.min(s.size_q) >= MIN_PAIR_HOLE_MM * px_per_mm
                    && s.size_p.max(s.size_q) <= 1.3 * s.size_p.min(s.size_q)
            });
            (round && gaps[0] >= MIN_PAIR_GAP_MM * px_per_mm).then_some(row)
        }
        _ => {
            // Intervals of one step, or of a few where a hole is missing.
            let step = median(gaps.clone());
            if step < 1.3 * size_q || gaps.iter().sum::<f64>() < MIN_ROW_MM * px_per_mm {
                return None;
            }
            let regular = gaps
                .iter()
                .filter(|&&g| {
                    let k = (g / step).round();
                    k >= 1.0 && (g / step - k).abs() <= 0.2
                })
                .count();
            (regular as f64 >= 0.8 * gaps.len() as f64).then_some(row)
        }
    }
}

/// Whether `row` (in order along its edge, `along` pixels long) runs along most of it.
fn is_long(row: &[Seen], along: f64) -> bool {
    let span = match (row.first(), row.last()) {
        (Some(a), Some(b)) => b.q - a.q,
        _ => 0.0,
    };
    row.len() >= LONG_ROW_HOLES && span >= LONG_ROW_SPAN * along
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// The band of the page between `edge` and the inner side of the holes of `row` (`inner`
/// false), or beside them inwards over `depth` pixels (`inner` true), along the row.
fn band(
    edge: Edge,
    row: &[Seen],
    comps: &[Component],
    inner: bool,
    depth: i32,
    w: f64,
    h: f64,
) -> Rect {
    let rects: Vec<Rect> = row.iter().map(|s| comps[s.index].rect).collect();
    let left = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let top = rects.iter().map(|r| r.y).min().unwrap_or(0);
    let right = rects.iter().map(|r| r.right()).max().unwrap_or(0);
    let bottom = rects.iter().map(|r| r.bottom()).max().unwrap_or(0);
    let (w, h) = (w as i32, h as i32);
    match (edge, inner) {
        (Edge::Left, false) => Rect::from_ltrb(0, top, left, bottom),
        (Edge::Right, false) => Rect::from_ltrb(right, top, w, bottom),
        (Edge::Top, false) => Rect::from_ltrb(left, 0, right, top),
        (Edge::Bottom, false) => Rect::from_ltrb(left, bottom, right, h),
        (Edge::Left, true) => Rect::from_ltrb(right, top, right + depth, bottom),
        (Edge::Right, true) => Rect::from_ltrb(left - depth, top, left, bottom),
        (Edge::Top, true) => Rect::from_ltrb(left, bottom, right, bottom + depth),
        (Edge::Bottom, true) => Rect::from_ltrb(left, top - depth, right, top),
    }
}

fn overlaps(a: &Rect, b: &Rect) -> bool {
    !a.intersect(b).is_empty()
}

/// Whether no ink lies between the holes of `row` and their edge.
fn nothing_outside(
    edge: Edge,
    row: &[Seen],
    comps: &[Component],
    others: &[Rect],
    w: f64,
    h: f64,
) -> bool {
    let outside = band(edge, row, comps, false, 0, w, h);
    !others.iter().any(|o| {
        let within = match edge {
            Edge::Left => o.right() <= outside.right(),
            Edge::Right => o.x >= outside.x,
            Edge::Top => o.bottom() <= outside.bottom(),
            Edge::Bottom => o.y >= outside.y,
        };
        within && overlaps(o, &outside)
    })
}

/// Whether most holes of `row` have no ink right beside them, on the side of the page.
fn mostly_alone(
    edge: Edge,
    row: &[Seen],
    comps: &[Component],
    others: &[Rect],
    px_per_mm: f64,
    w: f64,
    h: f64,
) -> bool {
    let depth = (BESIDE_MM * px_per_mm).round() as i32;
    let beside = row
        .iter()
        .filter(|s| {
            let near = band(edge, std::slice::from_ref(s), comps, true, depth, w, h);
            others.iter().any(|o| overlaps(o, &near))
        })
        .count();
    2 * beside <= row.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DPI: u32 = 150;

    fn mm(v: f64) -> i32 {
        (v * DPI as f64 / MM_PER_INCH).round() as i32
    }

    fn disk(img: &mut BinaryImage, cx: i32, cy: i32, r: i32) {
        for y in cy - r..=cy + r {
            for x in cx - r..=cx + r {
                if (x - cx).pow(2) + (y - cy).pow(2) <= r * r {
                    img.set(x as u32, y as u32, true);
                }
            }
        }
    }

    /// Lines of "text" (thin bars of words) in the area `x0..x1`, from `y0`, every 6 mm.
    fn text(img: &mut BinaryImage, x0: i32, x1: i32, y0: i32, lines: i32) {
        for line in 0..lines {
            let y = y0 + line * mm(6.0);
            let mut x = x0;
            while x + mm(8.0) < x1 {
                img.fill_rect(Rect::new(x, y, mm(8.0), mm(2.0)), BWColor::Black);
                x += mm(10.0);
            }
        }
    }

    /// A page 148 x 210 mm with text, and holes of 4.2 mm every 7.4 mm, 6 mm from the left
    /// edge.
    fn spiral_page() -> BinaryImage {
        let mut img = BinaryImage::new(mm(148.0) as u32, mm(210.0) as u32);
        text(&mut img, mm(20.0), mm(135.0), mm(20.0), 28);
        let mut y = mm(5.0);
        while y < mm(205.0) {
            disk(&mut img, mm(6.0), y, mm(2.1));
            y += mm(7.4);
        }
        img
    }

    #[test]
    fn finds_a_row_of_spiral_holes() {
        let mut img = spiral_page();
        let rows = find_hole_rows(&img, DPI);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].edge, Edge::Left);
        assert!(rows[0].holes.len() >= 26, "{}", rows[0].holes.len());
        let text_box = Rect::new(mm(20.0), mm(20.0), mm(115.0), mm(170.0));
        let ink = img.count_black() - img.count_black_in(text_box);
        assert!(ink > 0);
        remove_hole_rows(&mut img, DPI);
        assert_eq!(img.count_black(), img.count_black_in(text_box));
    }

    #[test]
    fn holes_that_touch_the_frame_of_a_box() {
        // A box whose left side runs over the holes, and a rule that ends on one.
        let mut img = spiral_page();
        let frame = Rect::new(mm(6.0), mm(100.0), mm(130.0), mm(60.0));
        for side in [
            Rect::new(frame.x, frame.y, frame.w, 2),
            Rect::new(frame.x, frame.bottom() - 2, frame.w, 2),
            Rect::new(frame.x, frame.y, 2, frame.h),
            Rect::new(frame.right() - 2, frame.y, 2, frame.h),
            Rect::new(mm(6.0), mm(5.0), mm(130.0), 2),
        ] {
            img.fill_rect(side, BWColor::Black);
        }
        let rows = find_hole_rows(&img, DPI);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].holes.len() >= 26, "{}", rows[0].holes.len());
    }

    #[test]
    fn a_spiral_binding_with_text_close_to_it() {
        // Justified text that ends 2 mm from the holes, on every line.
        let mut img = BinaryImage::new(mm(148.0) as u32, mm(210.0) as u32);
        for line in 0..32 {
            let y = mm(12.0) + line * mm(6.0);
            img.fill_rect(Rect::new(mm(10.1), y, mm(120.0), mm(2.0)), BWColor::Black);
        }
        let mut y = mm(5.0);
        while y < mm(205.0) {
            disk(&mut img, mm(6.0), y, mm(2.1));
            y += mm(7.4);
        }
        let rows = find_hole_rows(&img, DPI);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].edge, Edge::Left);
    }

    #[test]
    fn holes_on_paper_inside_a_dark_border() {
        // The page of spiral_page, 25 mm into a black background on the left.
        let page = spiral_page();
        let (pw, ph) = page.size();
        let border = mm(25.0) as u32;
        let mut img = BinaryImage::new(pw + border, ph);
        img.fill_rect(Rect::new(0, 0, border as i32, ph as i32), BWColor::Black);
        for y in 0..ph {
            for x in 0..pw {
                if page.get(x, y) {
                    img.set(border + x, y, true);
                }
            }
        }
        let rows = find_hole_rows(&img, DPI);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].edge, Edge::Left);
    }

    #[test]
    fn the_holes_of_a_right_page_and_a_two_hole_punch() {
        let mut img = spiral_page();
        // Mirrored: holes along the right edge.
        let (w, h) = img.size();
        let mut mirrored = BinaryImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                if img.get(x, y) {
                    mirrored.set(w - 1 - x, y, true);
                }
            }
        }
        let rows = find_hole_rows(&mirrored, DPI);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].edge, Edge::Right);

        // Two holes of 6 mm, 80 mm apart, along the top edge.
        img = BinaryImage::new(w, h);
        text(&mut img, mm(20.0), mm(135.0), mm(30.0), 25);
        disk(&mut img, mm(34.0), mm(10.0), mm(3.0));
        disk(&mut img, mm(114.0), mm(10.0), mm(3.0));
        let rows = find_hole_rows(&img, DPI);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0].edge, rows[0].holes.len()), (Edge::Top, 2));
    }

    #[test]
    fn bullets_and_lone_dots_are_not_holes() {
        // A list: a round bullet of 3 mm before every line, text right beside it, in the
        // margin of 20 mm.
        let mut img = BinaryImage::new(mm(148.0) as u32, mm(210.0) as u32);
        for line in 0..20 {
            let y = mm(20.0) + line * mm(8.0);
            disk(&mut img, mm(20.0), y + mm(1.0), mm(1.5));
            text(&mut img, mm(24.0), mm(135.0), y, 1);
        }
        assert_eq!(find_hole_rows(&img, DPI), vec![]);
        // Closer to the edge, a short list still has text beside its bullets.
        let mut img = BinaryImage::new(mm(148.0) as u32, mm(210.0) as u32);
        for line in 0..6 {
            let y = mm(20.0) + line * mm(8.0);
            disk(&mut img, mm(10.0), y + mm(1.0), mm(1.5));
            text(&mut img, mm(14.0), mm(135.0), y, 1);
        }
        assert_eq!(find_hole_rows(&img, DPI), vec![]);

        // Two small dots are no two-hole punch.
        let mut img = BinaryImage::new(mm(148.0) as u32, mm(210.0) as u32);
        text(&mut img, mm(20.0), mm(135.0), mm(30.0), 25);
        disk(&mut img, mm(8.0), mm(60.0), mm(1.5));
        disk(&mut img, mm(8.0), mm(140.0), mm(1.5));
        assert_eq!(find_hole_rows(&img, DPI), vec![]);

        // Holes with a mark between them and the edge are not a row along that edge.
        let mut img = spiral_page();
        img.fill_rect(
            Rect::new(mm(1.0), mm(50.0), mm(2.0), mm(40.0)),
            BWColor::Black,
        );
        assert_eq!(find_hole_rows(&img, DPI), vec![]);
    }
}

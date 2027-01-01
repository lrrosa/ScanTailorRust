//! The frame printed around the pages of a manual or a form: a rectangle of four lines close to
//! the edges of the paper, with the text and the drawings in it. An addition of this port;
//! ScanTailor has none.
//!
//! With such a frame the page tells where its content ends: what is outside it, the punched
//! holes, the shadows of a spiral, the ragged edge of the paper and the specks of a copy, is not
//! content, unless it is text (a running title, a page number, a logo on the frame). The
//! detection of the content box only sees ink, and takes in those of them that are close to the
//! frame.
//!
//! The lines are looked for in the runs of ink down and across the page, at small slants: the
//! page was deskewed by its text, and the frame of a copy is often a little askew to it and not
//! quite square. They may be broken, as thin lines of a light copy are.

use scantailor_imageproc::conncomp::{Component, find_components};
use scantailor_imageproc::morphology::{close_brick, dilate_brick, open_brick};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, PointF, Rect, RectF};

use crate::geometry::MM_PER_INCH;

/// The frame spans at least this part of the page each way.
const MIN_SPAN: f64 = 0.75;
/// A line that may be a side of a frame is straight along this much of the page.
const MIN_STRAIGHT: f64 = 0.35;
/// The part of a side, between its corners, that there is ink along, and the part of the sides
/// that are there together.
const MIN_COVERED: f64 = 0.45;
const MIN_COVERED_MEAN: f64 = 0.7;
/// Two opposite sides with at least so much of them there, from corner to corner, are enough: a
/// logo opens a corner of many frames, and the other sides may be faint.
const MIN_WHOLE: f64 = 0.8;
/// How far from straight a side may run, millimeters.
const BOW_MM: f64 = 0.8;
/// How far from a corner its sides may end, and how far beyond it they may go on, millimeters.
const CORNER_MM: f64 = 3.0;
/// The most slant of a side, degrees, and the steps it is looked for in.
const MAX_SLANT: f64 = 2.0;
const SLANT_STEP: f64 = 0.125;
/// At least three sides of a frame are this far from the edges of the scan, millimeters: lines
/// closer to them are the edges of the paper.
const MIN_MARGIN_MM: f64 = 3.5;
/// The paper beside a side of a frame, within these distances from it, millimeters, is as light
/// outside as inside, but for so many levels of gray: where it is not, the line is the edge of
/// the paper, of a picture or of a gray box.
const BESIDE_MM: (f64, f64) = (1.5, 3.5);
const SAME_PAPER: i32 = 10;
/// What is thicker than this, millimeters, is no line.
const THICK_MM: f64 = 2.0;

/// A line down an image (or across it, in its transpose).
#[derive(Clone, Copy, Debug)]
struct Line {
    /// Where it crosses the middle row.
    at: f64,
    /// How far it moves per row.
    slant: f64,
    /// The rows with ink along it; 0 for a line that is not drawn ([`between_ends`]).
    rows: u32,
}

impl Line {
    fn x(&self, y: f64, h: f64) -> f64 {
        self.at + self.slant * (y - 0.5 * h)
    }

    fn is_drawn(&self) -> bool {
        self.rows > 0
    }

    /// The ink of row `y` of `img` closest to the line, at most `bow` from it.
    fn ink(&self, img: &BinaryImage, y: i64, bow: i64) -> Option<i64> {
        let x = self.x(y as f64, img.height() as f64).round() as i64;
        (0..=bow)
            .flat_map(|d| [x - d, x + d])
            .find(|&x| (0..img.width() as i64).contains(&x) && img.get(x as u32, y as u32))
    }
}

/// The first and the last pixel of the ink of row `y` of `img` that `x` is in, at most `thick`
/// from it.
fn stroke_at(img: &BinaryImage, x: i64, y: i64, thick: i64) -> (i64, i64) {
    let is_ink = |x: i64| (0..img.width() as i64).contains(&x) && img.get(x as u32, y as u32);
    let end = |step: i64| {
        let n = (1..=thick).take_while(|n| is_ink(x + n * step)).count() as i64;
        x + n * step
    };
    (end(-1), end(1))
}

/// The frame printed around the page `gray` with the outline `outline`, given in the pixels of
/// `bw`: the page in black and white at `dpi`, white outside the outline, from which `gray` may
/// differ in its resolution. Returns its bounding box in `bw`.
pub fn find_frame(
    bw: &BinaryImage,
    gray: &GrayImage,
    outline: &[PointF],
    dpi: u32,
) -> Option<Rect> {
    let (w, h) = bw.size();
    if w < 100 || h < 100 {
        return None;
    }
    let px = dpi as f64 / MM_PER_INCH;
    let thick = (THICK_MM * px).round() as u32;
    let mut thin = bw.clone();
    let solid = open_brick(bw, (thick, thick), BWColor::White);
    thin.subtract_assign(&dilate_brick(&solid, (5, 5), BWColor::White));
    let down = long_runs(&thin, px);
    let across = long_runs(&transposed(&thin), px);
    let sides = |lines: &BinaryImage| -> (Vec<Line>, Vec<Line>) {
        let found = find_lines(lines);
        let w = lines.width() as f64;
        let max_margin = (1.0 - MIN_SPAN) * w;
        found
            .into_iter()
            .filter(|l| l.at <= max_margin || l.at >= w - max_margin)
            .partition(|l| l.at < 0.5 * w)
    };
    let (mut left, mut right) = sides(&down);
    let (mut top, mut bottom) = sides(&across);
    // A side too faint to be seen, or beyond the edge of the scan, is where both lines across it
    // end.
    let (ends_top, ends_bottom) = between_ends(&left, &right, &down, px);
    let (ends_left, ends_right) = between_ends(&top, &bottom, &across, px);
    top.extend(ends_top);
    bottom.extend(ends_bottom);
    left.extend(ends_left);
    right.extend(ends_right);
    let mut best: Option<Rect> = None;
    for &l in &left {
        for &r in &right {
            for &t in &top {
                for &b in &bottom {
                    let larger = |rect: Rect| best.is_none_or(|b| rect.area() > b.area());
                    let sides = [l, t, r, b];
                    if let Some(rect) = frame_of(sides, &down, &across, px, larger)
                        && has_margins(rect, outline, px)
                        && is_on_paper(sides, rect, (w, h), gray, outline, px)
                    {
                        best = Some(rect);
                    }
                }
            }
        }
    }
    let rect = best?;
    log::debug!("frame printed at {rect:?} of {w} x {h}");
    Some(rect)
}

/// A letter, millimeters: its height, and its least width.
const LETTER_MM: (f64, f64) = (1.3, 10.0);
const MIN_LETTER_WIDTH_MM: f64 = 0.5;
/// The height of the digits of a page number, millimeters.
const DIGIT_MM: f64 = 1.8;
const MAX_DIGIT_MM: f64 = 6.0;
/// As many letters make a word.
const WORD: usize = 3;
/// As many letters one under the other, this close to each other, millimeters, are a title down
/// the margin: the holes of a spiral and its shadows are farther apart.
const COLUMN: usize = 5;
const COLUMN_GAP_MM: f64 = 1.5;
/// A logo or a title on a line of the frame goes out of it by so much, and is this wide at
/// least, millimeters.
const OUT_MM: (f64, f64) = (1.5, 14.0);
const MIN_ON_FRAME_MM: f64 = 10.0;
/// What is this large each way is no dirt, millimeters.
const MIN_PICTURE_MM: f64 = 12.0;
/// Nor is a block of ink of this width and length.
const BLOCK_MM: (f64, f64) = (7.5, 12.0);
/// A page number beyond the sides of the frame, in the margin, is this far from the edges of the
/// page, millimeters: there are spots of a copy closer to them.
const NUMBER_TO_EDGE_MM: f64 = 5.0;

/// The box is so much larger than the frame each way, millimeters: the faint parts of its lines
/// may run a little outside what is seen of them.
const PADDING_MM: f64 = 0.5;

/// The content box of the page `bw` (white outside the paper, without its punched holes) in
/// whose `frame` the content is: the frame and the text outside it.
pub fn content_around(bw: &BinaryImage, frame: Rect, dpi: u32) -> Rect {
    let px = dpi as f64 / MM_PER_INCH;
    let mm = |v: f64| (v * px).round() as i32;
    let mut outside = bw.clone();
    super::content::remove_what_touches_the_edges(&mut outside);
    // The frame holds what touches it: a mark of a logo may reach the edge of the paper, too.
    let line = 2;
    let inner = Rect::new(
        frame.x - line,
        frame.y - line,
        frame.w + 2 * line,
        frame.h + 2 * line,
    );
    outside.fill_rect(inner.intersect(&bw.rect()), BWColor::White);
    let (_, marks) = find_components(&outside, Connectivity::Conn8);
    // The marks close to each other, in groups.
    let gap = mm(1.8) as u32 | 1;
    let joined = dilate_brick(&outside, (gap, (mm(0.8) as u32) | 1), BWColor::White);
    let (map, groups) = find_components(&joined, Connectivity::Conn8);
    let mut of_group: Vec<Vec<&Component>> = vec![Vec::new(); groups.len() + 1];
    for m in &marks {
        // Any pixel of the mark: the first of its top row.
        let x = (m.rect.x..m.rect.right())
            .find(|&x| outside.get(x as u32, m.rect.y as u32))
            .unwrap_or(m.rect.x);
        of_group[map.label(x as u32, m.rect.y as u32) as usize].push(m);
    }
    let padding = mm(PADDING_MM);
    let padded = Rect::new(
        frame.x - padding,
        frame.y - padding,
        frame.w + 2 * padding,
        frame.h + 2 * padding,
    );
    let mut all = padded.intersect(&bw.rect());
    for marks in of_group.iter().filter(|g| !g.is_empty()) {
        let rect = marks.iter().fold(marks[0].rect, |r, m| r.unite(&m.rect));
        let what = what_is(marks, rect, frame, bw.size(), px);
        if what != Outside::Dirt {
            log::debug!(
                "outside the frame: {rect:?}, {} marks: {what:?}",
                marks.len()
            );
            all = all.unite(&rect);
        }
    }
    // A title down the margin, its letters one under the other.
    let letters: Vec<Rect> = marks
        .iter()
        .map(|m| m.rect)
        .filter(|r| (mm(LETTER_MM.0)..=mm(LETTER_MM.1)).contains(&r.w) && r.h <= mm(LETTER_MM.1))
        .collect();
    for r in super::content::in_columns(&letters, mm(COLUMN_GAP_MM), COLUMN) {
        log::debug!("outside the frame: {r:?}, a letter of a column");
        all = all.unite(&r);
    }
    all
}

/// What a group of marks outside a frame is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
    Text,
    PageNumber,
    OnFrame,
    Picture,
    Dirt,
}

fn what_is(marks: &[&Component], rect: Rect, frame: Rect, page: (u32, u32), px: f64) -> Outside {
    let mm = |v: f64| (v * px).round() as i32;
    let ink: u32 = marks.iter().map(|m| m.pixels).sum();
    let is_letter = |m: &&&Component| {
        (mm(LETTER_MM.0)..=mm(LETTER_MM.1)).contains(&m.rect.h)
            && (mm(MIN_LETTER_WIDTH_MM)..=mm(LETTER_MM.1)).contains(&m.rect.w)
    };
    let letters: Vec<_> = marks.iter().filter(is_letter).collect();
    let in_letters: u32 = letters.iter().map(|m| m.pixels).sum();
    let above_or_below = rect.bottom() <= frame.y || rect.y >= frame.bottom();
    // Letters stand in a line: the shadows of a spiral, in a column.
    let middle = |r: &Rect| r.y + r.h / 2;
    let in_a_line = letters
        .iter()
        .map(|a| {
            letters
                .iter()
                .filter(|b| 2 * (middle(&a.rect) - middle(&b.rect)).abs() <= a.rect.h)
                .count()
        })
        .max()
        .unwrap_or(0);
    if in_a_line >= WORD && rect.w >= rect.h && in_letters as f64 >= 0.6 * ink as f64 {
        return Outside::Text;
    }
    // One or two digits, of the height of the line they make; a 1 alone may be a scratch.
    let digits = letters.iter().all(|m| {
        (mm(DIGIT_MM)..=mm(MAX_DIGIT_MM)).contains(&m.rect.h) && 4 * m.rect.h >= 3 * rect.h
    });
    let within = rect.x >= frame.x - mm(2.0) && rect.right() <= frame.right() + mm(2.0);
    let to_edge = [
        rect.x,
        rect.y,
        page.0 as i32 - rect.right(),
        page.1 as i32 - rect.bottom(),
    ];
    let inwards = to_edge.iter().all(|&d| d >= mm(NUMBER_TO_EDGE_MM));
    if above_or_below
        && (within || inwards)
        && digits
        && in_a_line == letters.len()
        && in_letters as f64 >= 0.8 * ink as f64
        && letters.iter().any(|m| 5 * m.rect.w >= 2 * m.rect.h)
    {
        return Outside::PageNumber;
    }
    let away = [
        frame.y - rect.bottom(),
        rect.y - frame.bottom(),
        frame.x - rect.right(),
        rect.x - frame.right(),
    ];
    let out = rect.w.min(rect.h);
    if above_or_below
        && away.iter().all(|&d| d <= mm(1.0))
        && (mm(OUT_MM.0)..=mm(OUT_MM.1)).contains(&out)
        && rect.w >= mm(MIN_ON_FRAME_MM)
    {
        return Outside::OnFrame;
    }
    // A picture, or an index tab: a hole is smaller, and the shadows of a spiral are thin.
    let is_block = |m: &&Component| {
        let (short, long) = (m.rect.w.min(m.rect.h), m.rect.w.max(m.rect.h));
        let solid = m.pixels as f64 >= 0.4 * m.rect.area() as f64;
        solid && short >= mm(BLOCK_MM.0) && long >= mm(BLOCK_MM.1)
    };
    if out >= mm(MIN_PICTURE_MM) || marks.iter().any(is_block) {
        return Outside::Picture;
    }
    Outside::Dirt
}

/// The runs of ink down `img` that are long enough for a line, a little wider than they are.
fn long_runs(img: &BinaryImage, px: f64) -> BinaryImage {
    let mm = |v: f64| ((v * px).round() as u32).max(3) | 1;
    let wide = dilate_brick(img, (3, 1), BWColor::White);
    let joined = close_brick(&wide, (1, mm(1.5)), BWColor::White);
    open_brick(&joined, (1, mm(6.0)), BWColor::White)
}

/// The straight lines down `img`, the longest of those close to each other.
fn find_lines(img: &BinaryImage) -> Vec<Line> {
    let (w, h) = img.size();
    let min = (MIN_STRAIGHT * h as f64) as u32;
    let steps = (MAX_SLANT / SLANT_STEP).round() as i32;
    let mut lines: Vec<Line> = Vec::new();
    for i in -steps..=steps {
        let slant = (i as f64 * SLANT_STEP).to_radians().tan();
        let counts = super::deskew::hshear_column_counts(img, -slant);
        for (x, &rows) in counts.iter().enumerate() {
            if rows >= min {
                lines.push(Line {
                    at: x as f64,
                    slant,
                    rows,
                });
            }
        }
    }
    lines.sort_by(|a, b| b.rows.cmp(&a.rows).then(a.at.total_cmp(&b.at)));
    let mut kept: Vec<Line> = Vec::new();
    for l in lines {
        if kept.len() < 40 && kept.iter().all(|k| (k.at - l.at).abs() > w as f64 * 0.008) {
            kept.push(l);
        }
    }
    kept
}

/// The lines across the ends of the lines `first` and `second` down `img` that begin, or end, at
/// the same height: those at their beginnings and those at their ends.
fn between_ends(
    first: &[Line],
    second: &[Line],
    img: &BinaryImage,
    px: f64,
) -> (Vec<Line>, Vec<Line>) {
    let (w, h) = (img.width() as f64, img.height() as f64);
    let near = CORNER_MM * px;
    let ends = |lines: &[Line]| -> Vec<(Line, [f64; 2])> {
        lines
            .iter()
            .filter_map(|&l| Some((l, ends_of(l, img, px)?)))
            .collect()
    };
    let (first, second) = (ends(first), ends(second));
    let mut lines = [Vec::new(), Vec::new()];
    for (a, of_a) in &first {
        for (b, of_b) in &second {
            for (i, lines) in lines.iter_mut().enumerate() {
                let edge = [0.0, h - 1.0][i];
                let (mut ya, mut yb) = (of_a[i], of_b[i]);
                let off = |y: f64| (y - edge).abs() <= near;
                if off(ya) && off(yb) {
                    (ya, yb) = (edge, edge);
                } else if (ya - yb).abs() > near {
                    continue;
                }
                let (xa, xb) = (a.x(ya, h), b.x(yb, h));
                let slant = (yb - ya) / (xb - xa);
                lines.push(Line {
                    at: ya + slant * (0.5 * w - xa),
                    slant,
                    rows: 0,
                });
            }
        }
    }
    let [beginnings, endings] = lines;
    (beginnings, endings)
}

/// The first and the last row of `img` with ink along `line`, without the bits away from it.
fn ends_of(line: Line, img: &BinaryImage, px: f64) -> Option<[f64; 2]> {
    let h = img.height() as i64;
    let bow = (BOW_MM * px).round() as i64;
    let long = (2.0 * CORNER_MM * px).round() as usize;
    let there: Vec<bool> = (0..h).map(|y| line.ink(img, y, bow).is_some()).collect();
    let dense = |w: &[bool]| w[0] && 4 * w.iter().filter(|&&t| t).count() >= 3 * long;
    let first = there.windows(long).position(dense)?;
    let last = there
        .windows(long)
        .rposition(|w| w[long - 1] && 4 * w.iter().filter(|&&t| t).count() >= 3 * long)?;
    Some([first as f64, (last + long - 1) as f64])
}

/// The bounding box of the frame that the lines `sides` (left, top, right, bottom) make, if they
/// make one that is `larger` than another. `down` and `across`: the long runs of ink, those
/// across the page transposed.
fn frame_of(
    sides: [Line; 4],
    down: &BinaryImage,
    across: &BinaryImage,
    px: f64,
    larger: impl Fn(Rect) -> bool,
) -> Option<Rect> {
    if sides.iter().filter(|s| !s.is_drawn()).count() > 1 {
        return None;
    }
    let (w, h) = (down.width() as f64, down.height() as f64);
    let [left, top, right, bottom] = sides;
    // Where a line down the page and one across it meet.
    let corner = |v: Line, a: Line| -> (f64, f64) {
        // x = v.at + v.slant (y - h/2); y = a.at + a.slant (x - w/2)
        let y = (a.at + a.slant * (v.at - 0.5 * v.slant * h - 0.5 * w)) / (1.0 - a.slant * v.slant);
        (v.x(y, h), y)
    };
    let corners = [
        corner(left, top),
        corner(right, top),
        corner(right, bottom),
        corner(left, bottom),
    ];
    let [lt, rt, rb, lb] = corners;
    if rt.0.min(rb.0) - lt.0.max(lb.0) < MIN_SPAN * w
        || lb.1.min(rb.1) - lt.1.max(rt.1) < MIN_SPAN * h
    {
        return None;
    }
    let rect = Rect::from_ltrb(
        lt.0.min(lb.0).floor() as i32,
        lt.1.min(rt.1).floor() as i32,
        rt.0.max(rb.0).ceil() as i32 + 1,
        lb.1.max(rb.1).ceil() as i32 + 1,
    );
    let rect = rect.intersect(&down.rect());
    if !larger(rect) {
        return None;
    }
    // Each side: its line, its image, its ends along it.
    let checked = [
        (left, down, lt.1, lb.1),
        (top, across, lt.0, rt.0),
        (right, down, rt.1, rb.1),
        (bottom, across, lb.0, rb.0),
    ]
    .map(|(line, img, from, to)| Side::new(line, img, from, to, px));
    if checked.iter().any(|s| s.covered < MIN_COVERED || s.beyond) {
        return None;
    }
    let drawn = || {
        checked
            .iter()
            .zip(&sides)
            .filter(|(_, line)| line.is_drawn())
    };
    let mean = drawn().map(|(s, _)| s.covered).sum::<f64>() / drawn().count() as f64;
    if mean < MIN_COVERED_MEAN {
        return None;
    }
    let [l, t, r, b] = &checked;
    // Three corners are closed, or two lines go from corner to corner.
    let closed = [
        l.first && t.first,
        t.last && r.first,
        r.last && b.last,
        b.first && l.last,
    ];
    let whole = |a: &Side, b: &Side| {
        a.first && a.last && b.first && b.last && a.covered.min(b.covered) >= MIN_WHOLE
    };
    if closed.iter().filter(|&&c| c).count() < 3 && !whole(l, r) && !whole(t, b) {
        return None;
    }
    // A bowed side runs a little outside its line, and the box takes in all its thickness.
    let all = checked
        .iter()
        .zip(&sides)
        .enumerate()
        .filter(|(_, (_, line))| line.is_drawn());
    Some(all.fold(rect, |rect, (i, (s, _))| {
        let (least, most) = (s.least as i32, s.most as i32 + 1);
        match i {
            0 => Rect::from_ltrb(least, rect.y, rect.right(), rect.bottom()),
            1 => Rect::from_ltrb(rect.x, least, rect.right(), rect.bottom()),
            2 => Rect::from_ltrb(rect.x, rect.y, most, rect.bottom()),
            _ => Rect::from_ltrb(rect.x, rect.y, rect.right(), most),
        }
    }))
}

/// Whether three sides of the frame `rect` are away from the edges of the page `outline`.
fn has_margins(rect: Rect, outline: &[PointF], px: f64) -> bool {
    let page = RectF::bounding(outline);
    let margins = [
        rect.x as f64 - page.x,
        rect.y as f64 - page.y,
        page.right() - rect.right() as f64,
        page.bottom() - rect.bottom() as f64,
    ];
    margins.iter().filter(|&&m| m >= MIN_MARGIN_MM * px).count() >= 3
}

/// Whether the same paper is on both sides of each of the lines `sides` of the frame `rect`, in
/// an image of `size` pixels.
fn is_on_paper(
    sides: [Line; 4],
    rect: Rect,
    size: (u32, u32),
    gray: &GrayImage,
    outline: &[PointF],
    px: f64,
) -> bool {
    let scale = gray.width() as f64 / size.0 as f64;
    let (from, to) = (BESIDE_MM.0 * px, BESIDE_MM.1 * px);
    let steps = 4;
    // The gray of the paper beside a line, `sign` away from it; `None` where the page ends.
    let median = |i: usize, line: Line, sign: f64| -> Option<i32> {
        let down = i.is_multiple_of(2);
        let (first, last, across) = if down {
            (rect.y, rect.bottom(), size.1)
        } else {
            (rect.x, rect.right(), size.0)
        };
        let mut levels = Vec::new();
        for q in (first..last).step_by(8) {
            let p = line.x(q as f64, across as f64);
            for s in 0..=steps {
                let p = p + sign * (from + (to - from) * s as f64 / steps as f64);
                let (x, y) = if down { (p, q as f64) } else { (q as f64, p) };
                let (gx, gy) = ((x * scale) as i64, (y * scale) as i64);
                if (0..gray.width() as i64).contains(&gx)
                    && (0..gray.height() as i64).contains(&gy)
                    && is_inside(outline, x, y)
                {
                    levels.push(gray.get(gx as u32, gy as u32));
                }
            }
        }
        let needed = (last - first) as usize / 8 * (steps + 1) / 4;
        if levels.len() < needed.max(1) {
            return None;
        }
        let middle = levels.len() / 2;
        Some(*levels.select_nth_unstable(middle).1 as i32)
    };
    sides.iter().enumerate().all(|(i, &line)| {
        let outwards = if i < 2 { -1.0 } else { 1.0 };
        if !line.is_drawn() {
            return true;
        }
        match (median(i, line, outwards), median(i, line, -outwards)) {
            (Some(outside), Some(inside)) => (outside - inside).abs() <= SAME_PAPER,
            _ => true,
        }
    })
}

/// Whether the point is in the polygon `outline`, which is convex.
fn is_inside(outline: &[PointF], x: f64, y: f64) -> bool {
    let n = outline.len();
    let turns = (0..n).map(|i| {
        let (a, b) = (outline[i], outline[(i + 1) % n]);
        (b.x - a.x) * (y - a.y) - (b.y - a.y) * (x - a.x)
    });
    let (mut left, mut right) = (false, false);
    for t in turns {
        left |= t > 0.0;
        right |= t < 0.0;
    }
    !(left && right)
}

/// What there is of a side of a frame.
struct Side {
    /// The part of it that is there.
    covered: f64,
    /// Whether it reaches its first and its last corner.
    first: bool,
    last: bool,
    /// Whether it goes on beyond one of them.
    beyond: bool,
    /// The least and the most of its positions, all its thickness.
    least: f64,
    most: f64,
}

impl Side {
    fn new(line: Line, img: &BinaryImage, from: f64, to: f64, px: f64) -> Self {
        if !line.is_drawn() {
            // The lines across it tell it.
            return Self {
                covered: 1.0,
                first: false,
                last: false,
                beyond: false,
                least: 0.0,
                most: 0.0,
            };
        }
        let h = img.height() as i64;
        let bow = (BOW_MM * px).round() as i64;
        let near = (CORNER_MM * px).round() as i64;
        let rows =
            |a: i64, b: i64| (a.max(0)..b.min(h)).filter_map(|y| Some((y, line.ink(img, y, bow)?)));
        let (from, to) = (from.round() as i64, to.round() as i64);
        let thick = (THICK_MM * px).round() as i64;
        let (mut n, mut least, mut most) = (0usize, i64::MAX, i64::MIN);
        for (y, x) in rows(from, to) {
            n += 1;
            let (first, last) = stroke_at(img, x, y, thick);
            (least, most) = (least.min(first), most.max(last));
        }
        // Well beyond the corners, as much as a corner may be open.
        let on = |a: i64, b: i64| rows(a, b).count() as i64 > near / 2;
        Self {
            covered: n as f64 / (to - from).max(1) as f64,
            first: rows(from - near / 2, from + near).next().is_some(),
            last: rows(to - near, to + near / 2).next().is_some(),
            beyond: on(from - 2 * near, from - near) || on(to + near, to + 2 * near),
            least: least as f64,
            most: most as f64,
        }
    }
}

/// `img` mirrored at its diagonal: its rows as columns.
fn transposed(img: &BinaryImage) -> BinaryImage {
    let (w, h) = img.size();
    let mut t = BinaryImage::new(h, w);
    for y in 0..h {
        for (i, &word) in img.line(y).iter().enumerate() {
            let mut left = word;
            while left != 0 {
                let bit = left.leading_zeros();
                left &= !(0x8000_0000 >> bit);
                let x = i as u32 * 32 + bit;
                if x < w {
                    t.set(y, x, true);
                }
            }
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use scantailor_imageproc::despeckle::DespeckleLevel;

    use super::*;
    use crate::stages::content::{FoundContent, find_content_box};

    /// A4 at 150 DPI.
    const W: u32 = 1240;
    const H: u32 = 1754;
    /// The corners of the frame.
    const LT: (f64, f64) = (80.0, 90.0);
    const RT: (f64, f64) = (1160.0, 90.0);
    const RB: (f64, f64) = (1160.0, 1660.0);
    const LB: (f64, f64) = (80.0, 1660.0);

    fn block(g: &mut GrayImage, x: Range<i32>, y: Range<i32>, v: u8) {
        for y in y {
            for x in x.clone() {
                g.set(x as u32, y as u32, v);
            }
        }
    }

    /// A line 3 pixels wide, with a gap of `gap` pixels in every 20 of it.
    fn line(g: &mut GrayImage, a: (f64, f64), b: (f64, f64), gap: u32) {
        let n = (b.0 - a.0).hypot(b.1 - a.1) as u32;
        for i in (0..=n).filter(|i| i % 20 >= gap) {
            let t = i as f64 / n as f64;
            let x = (a.0 + t * (b.0 - a.0)).round() as i32;
            let y = (a.1 + t * (b.1 - a.1)).round() as i32;
            block(g, x - 1..x + 2, y - 1..y + 2, 30);
        }
    }

    /// Letters of 12 x 16 pixels from `x`, their top at `y`.
    fn letters(g: &mut GrayImage, x: i32, y: i32, n: i32) {
        for i in 0..n {
            block(g, x + i * 17..x + i * 17 + 12, y..y + 16, 30);
        }
    }

    /// A page with text, and nothing around it.
    fn page() -> GrayImage {
        let mut g = GrayImage::filled(W, H, 235);
        for i in 0..20 {
            letters(&mut g, 250, 300 + i * 50, 40);
        }
        g
    }

    /// The page with the frame.
    fn framed() -> GrayImage {
        let mut g = page();
        for (a, b) in [(LT, RT), (RT, RB), (LB, RB), (LT, LB)] {
            line(&mut g, a, b, 0);
        }
        g
    }

    fn found(g: &GrayImage) -> FoundContent {
        let outline = Rect::of_size(W, H).to_f().corners();
        find_content_box(g, &outline, &outline, DespeckleLevel::Normal)
    }

    /// Whether the sides of `rect` are within `by` pixels of left, top, right and bottom.
    fn is_near(rect: Option<Rect>, sides: [i32; 4], by: i32) -> bool {
        rect.is_some_and(|r| {
            [r.x, r.y, r.right(), r.bottom()]
                .iter()
                .zip(sides)
                .all(|(a, b)| (a - b).abs() <= by)
        })
    }

    /// The holes and the shadows of a spiral, specks and the dark edge of the scan are outside
    /// the frame.
    #[test]
    fn a_printed_frame_is_the_content_box() {
        let mut g = framed();
        for i in 0..4 {
            let (cx, cy) = (45, 200 + i * 430 + (i % 2) * 37);
            for y in -17..=17 {
                for x in -17i32..=17 {
                    if x * x + y * y <= 17 * 17 {
                        g.set((cx + x) as u32, (cy + y) as u32, 60);
                    }
                }
            }
        }
        block(&mut g, 0..9, 0..1400, 40);
        for (x, y) in [
            (1200, 300),
            (1190, 900),
            (600, 40),
            (300, 1700),
            (1212, 1400),
        ] {
            block(&mut g, x..x + 6, y..y + 7, 30);
        }
        let of_page = found(&g);
        let sides = [79, 89, 1162, 1662];
        assert!(is_near(of_page.frame, sides, 2), "{of_page:?}");
        assert!(is_near(of_page.content, sides, 5), "{of_page:?}");
        // All the thickness of the lines is in both.
        let frame = of_page.frame.unwrap();
        assert!(frame.x <= 79 && frame.right() >= 1162, "{frame:?}");
    }

    #[test]
    fn text_outside_a_frame_is_content() {
        // A page number under it.
        let mut g = framed();
        letters(&mut g, 600, 1684, 2);
        let sides = [79, 89, 1162, 1700];
        assert!(is_near(found(&g).content, sides, 5), "{:?}", found(&g));
        // A title over it.
        let mut g = framed();
        letters(&mut g, 400, 42, 20);
        let sides = [79, 42, 1162, 1662];
        assert!(is_near(found(&g).content, sides, 5), "{:?}", found(&g));
        // A title down the margin, beside it; fewer marks there, or marks far apart, are dirt.
        let column = |n: i32, pitch: i32| {
            let mut g = framed();
            for i in 0..n {
                block(&mut g, 1184..1204, 500 + i * pitch..516 + i * pitch, 30);
            }
            g
        };
        let g = column(8, 22);
        let sides = [79, 89, 1204, 1662];
        assert!(is_near(found(&g).content, sides, 5), "{:?}", found(&g));
        let sides = [79, 89, 1162, 1662];
        for g in [column(3, 22), column(8, 50)] {
            assert!(is_near(found(&g).content, sides, 5), "{:?}", found(&g));
        }
        // A logo on its upper line.
        let mut g = framed();
        block(&mut g, 900..1080, 66..120, 235);
        for x in (900..1080).step_by(30) {
            block(&mut g, x..x + 22, 66..120, 30);
        }
        let sides = [79, 66, 1162, 1662];
        assert!(is_near(found(&g).content, sides, 5), "{:?}", found(&g));
    }

    /// A frame a little askew to the text, not square, with broken lines; and one without its
    /// lower side.
    #[test]
    fn a_frame_may_be_askew_and_broken() {
        let corners = [
            (88.0, 86.0),
            (1164.0, 100.0),
            (1158.0, 1668.0),
            (76.0, 1656.0),
        ];
        let mut g = page();
        for i in 0..4 {
            line(&mut g, corners[i], corners[(i + 1) % 4], 8);
        }
        let sides = [75, 85, 1166, 1670];
        assert!(is_near(found(&g).frame, sides, 5), "{:?}", found(&g));
        let mut g = page();
        for (a, b) in [(LT, RT), (RT, RB), (LT, LB)] {
            line(&mut g, a, b, 0);
        }
        let sides = [79, 89, 1162, 1661];
        assert!(is_near(found(&g).frame, sides, 5), "{:?}", found(&g));
    }

    #[test]
    fn other_lines_are_no_frame() {
        assert_eq!(found(&page()).frame, None);
        // A table in the page.
        let mut g = page();
        let (lt, rt, rb, lb) = (
            (200.0, 250.0),
            (1040.0, 250.0),
            (1040.0, 1350.0),
            (200.0, 1350.0),
        );
        for (a, b) in [(lt, rt), (rt, rb), (lb, rb), (lt, lb)] {
            line(&mut g, a, b, 0);
        }
        assert_eq!(found(&g).frame, None);
        // The edges of the paper, close to those of the scan.
        let mut g = page();
        let (w, h) = (W as f64, H as f64);
        let (lt, rt, rb, lb) = (
            (9.0, 8.0),
            (w - 10.0, 8.0),
            (w - 10.0, h - 9.0),
            (9.0, h - 9.0),
        );
        for (a, b) in [(lt, rt), (rt, rb), (lb, rb), (lt, lb)] {
            line(&mut g, a, b, 0);
        }
        assert_eq!(found(&g).frame, None);
        // The outline of a gray box: what is outside it is another background.
        let mut g = framed();
        for y in 0..H {
            for x in 0..W {
                let inside = (80..=1160).contains(&x) && (90..=1660).contains(&y);
                if inside && g.get(x, y) > 200 {
                    g.set(x, y, 205);
                }
            }
        }
        assert_eq!(found(&g).frame, None);
        // Two rules that go on beyond the others.
        let mut g = page();
        line(&mut g, (80.0, 20.0), (80.0, 1740.0), 0);
        line(&mut g, (1160.0, 20.0), (1160.0, 1740.0), 0);
        line(&mut g, LT, RT, 0);
        line(&mut g, LB, RB, 0);
        assert_eq!(found(&g).frame, None);
    }
}

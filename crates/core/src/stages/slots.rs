//! Punched slots seen by their ends. Over a light background a hole is not a dark blob
//! ([`super::holes`]): the scan shows the shadow of its rim. Of the slots of a plastic comb it
//! shows the two short sides, two dark bars across the row, and between them the long sides at
//! most, or gray, or nothing.
//!
//! A row of slots is told by its measure: bars of the same width, in a line along an edge of the
//! paper, in two series with the same step (the first and the second ends of the slots) that
//! run along most of the edge. Nothing printed looks so: the rules of a table are longer, and the
//! dashes of a list make one series. A column of boxes to tick would, but has text beside it.
//! They are looked for in the page made black and white, and for its content in the gray page too,
//! where the palest shadows still show ([`super::holes::remove_pale_slots`]).
//! Slots that are all black are left to [`super::holes`], which has its own rules for them.

use scantailor_imageproc::conncomp::find_components;
use scantailor_imageproc::morphology::{close_brick, open_brick};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, Rect};

use super::holes::{Edge, HoleRow};

/// The width of a slot, across its row, millimeters.
const MIN_WIDTH_MM: f64 = 2.0;
const MAX_WIDTH_MM: f64 = 8.0;
/// Its length along the row.
const MIN_LENGTH_MM: f64 = 2.5;
const MAX_LENGTH_MM: f64 = 14.0;
/// How far from the edge of the paper the middle of a row may be.
const MAX_EDGE_MM: f64 = 16.0;
/// The place of the edge of the paper at a point is that of most of it this near, a little more
/// than half a step: a dark slot at the very edge is not the background.
const PAPER_WINDOW_MM: f64 = 7.0;
/// A mark longer than this along the row is a slot dark from one end to the other, whose ends
/// are this far inside it.
const MAX_BAR_MM: f64 = 2.2;
const HALF_BAR_MM: f64 = 0.35;
/// Gaps in a bar up to this wide are closed: a faint shadow is a broken line.
const BAR_GAP_MM: f64 = 0.7;
/// The step of a row: the comb and wire bindings have holes every 7 to 15 mm, the slots of some
/// a little farther apart.
const MIN_STEP_MM: f64 = 6.0;
const MAX_STEP_MM: f64 = 30.0;
/// The paper left between two slots.
const MIN_GAP_MM: f64 = 2.5;
/// How far a bar may be from its place in the row: across it and along it.
const ACROSS_MM: f64 = 0.8;
const ALONG_MM: f64 = 0.7;
/// The largest slant of a row, in a scan or a page turned the wrong way (a tangent).
const MAX_SLANT: f64 = 0.08;
/// A row shows at least this many bars, along at least this part of its edge, and at least this
/// part of the ones it should have between the first and the last.
const MIN_BARS: usize = 10;
const MIN_SPAN: f64 = 0.45;
const MIN_SEEN: f64 = 0.45;
/// More bars than this in a line are the lines of a page of text.
const MAX_BARS: usize = 120;
/// A bar is at most this thick. What is thicker is a slot dark inside, much longer than a letter.
const THICK_MM: f64 = 1.3;
const DARK_MM: f64 = 3.5;
/// The part of the bars that look like bars, not like letters or numbers.
const MIN_PLAIN: f64 = 0.6;
/// The marks in the line of the row that have no place in it, at most this many for every bar
/// that has one.
const MAX_STRANGE: f64 = 0.2;
/// The ink beside a slot that makes it look like a box to tick, within this distance.
const BESIDE_MM: f64 = 3.0;
/// An area with less ink than this part of it is clean.
const CLEAN: f64 = 0.02;
/// The ink inside most slots, at most this part of them.
const MAX_INSIDE: f64 = 0.8;
/// How far along the row the ink of one half of most slots may be from that of the other half,
/// across it, when more than this part of them is ink: of bare bars it says nothing.
const DARK_INSIDE: f64 = 0.4;
const MAX_SLANTED_MM: f64 = 1.5;
/// The part of the spaces between the slots that are clean.
const MIN_CLEAN: f64 = 0.7;

/// The end of a slot: its middle across the row (`p`, from the edge of the image inwards) and
/// along it (`q`), its width, and the mark it is of.
#[derive(Clone, Copy, Debug)]
struct Bar {
    p: f64,
    q: f64,
    width: f64,
    mark: usize,
}

/// The rows of slots along the edges of `bw`.
pub(super) fn slot_rows(bw: &BinaryImage, edges: [Edge; 4], px_per_mm: f64) -> Vec<HoleRow> {
    edges
        .into_iter()
        .filter_map(|edge| slot_row(bw, edge, px_per_mm))
        .collect()
}

/// A rectangle of the image from one seen from `edge`: x from the edge inwards, y along it.
fn in_image(edge: Edge, r: &Rect, (w, h): (i32, i32)) -> Rect {
    match edge {
        Edge::Left => *r,
        Edge::Right => Rect::new(w - r.right(), r.y, r.w, r.h),
        Edge::Top => Rect::new(r.y, r.x, r.h, r.w),
        Edge::Bottom => Rect::new(r.y, h - r.right(), r.h, r.w),
    }
}

fn slot_row(bw: &BinaryImage, edge: Edge, px_per_mm: f64) -> Option<HoleRow> {
    let mm = |v: f64| v * px_per_mm;
    let size = (bw.width() as i32, bw.height() as i32);
    let (across, along) = match edge {
        Edge::Left | Edge::Right => size,
        Edge::Top | Edge::Bottom => (size.1, size.0),
    };
    let black = |x: i32, y: i32| {
        let at = in_image(edge, &Rect::new(x, y, 1, 1), size);
        bw.get(at.x as u32, at.y as u32)
    };
    // Where the paper begins all along the edge: after the background of the scanner, or what
    // lies outside a page that was rotated, a wedge.
    let paper = {
        let runs: Vec<i32> = (0..along)
            .map(|y| (0..across / 2).take_while(|&x| black(x, y)).count() as i32)
            .collect();
        let around = mm(PAPER_WINDOW_MM) as usize;
        let at = |y: usize| {
            let mut near = runs[y.saturating_sub(around)..runs.len().min(y + around)].to_vec();
            near.sort_unstable();
            f64::from(near[near.len() / 4])
        };
        (0..runs.len()).map(at).collect::<Vec<f64>>()
    };
    let farthest = paper.iter().copied().fold(0.0, f64::max);
    // The strip along the edge, seen from it.
    let depth = ((farthest + mm(MAX_EDGE_MM + MAX_WIDTH_MM)).ceil() as i32).min(across / 2);
    if depth < mm(MIN_WIDTH_MM) as i32 + 2
        || along < (0.5 * MIN_BARS as f64 * mm(MIN_STEP_MM)) as i32
    {
        return None;
    }
    let mut strip = BinaryImage::new(depth as u32, along as u32);
    for y in 0..along {
        for x in 0..depth {
            if black(x, y) {
                strip.set(x as u32, y as u32, true);
            }
        }
    }

    // The slots that show whole, dark or only their outline, and then what is as wide as a slot
    // at least: the bars at their ends, and also lines and text.
    let gap = (mm(BAR_GAP_MM).round() as u32).max(2);
    let wide = (mm(0.8 * MIN_WIDTH_MM).round() as u32).max(3);
    let closed = close_brick(&strip, (gap, 1), BWColor::White);
    let opened = open_brick(&closed, (wide, 1), BWColor::White);
    let fits = |r: &Rect| {
        let p = r.x as f64 + 0.5 * r.w as f64 - paper[(r.y + r.h / 2) as usize];
        (mm(MIN_WIDTH_MM)..=mm(MAX_WIDTH_MM)).contains(&(r.w as f64))
            && r.h as f64 <= mm(MAX_LENGTH_MM)
            && (0.0..=mm(MAX_EDGE_MM)).contains(&p)
            && r.right() < depth
    };
    let rects = |img: &BinaryImage| -> Vec<Rect> {
        let (_, comps) = find_components(img, Connectivity::Conn8);
        comps.iter().map(|c| c.rect).filter(&fits).collect()
    };
    let mut marks = rects(&closed);
    marks.retain(|r| {
        let end = mm(2.0 * HALF_BAR_MM).round() as i32;
        r.h as f64 >= mm(DARK_MM)
            && crosses(&closed, Rect::new(r.x, r.y, r.w, end))
            && crosses(&closed, Rect::new(r.x, r.bottom() - end, r.w, end))
    });
    let whole = marks.clone();
    marks.extend(
        rects(&opened)
            .into_iter()
            .filter(|r| !whole.iter().any(|w| w.intersect(r) == *r)),
    );
    let mut bars = Vec::new();
    for (mark, r) in marks.iter().enumerate() {
        let (first, last) = (r.y as f64, r.bottom() as f64);
        let ends = if r.h as f64 <= mm(MAX_BAR_MM) {
            vec![0.5 * (first + last)]
        } else {
            vec![first + mm(HALF_BAR_MM), last - mm(HALF_BAR_MM)]
        };
        bars.extend(ends.into_iter().map(|q| Bar {
            p: r.x as f64 + 0.5 * r.w as f64,
            q,
            width: r.w as f64,
            mark,
        }));
    }
    // A page of text to its edge has too many marks to be looked through, and no slots.
    if !(MIN_BARS..=300).contains(&bars.len()) {
        return None;
    }
    let (bars, line) = in_line(bars, along as f64, px_per_mm)?;
    let mut widths: Vec<f64> = bars.iter().map(|b| b.width).collect();
    widths.sort_by(f64::total_cmp);
    let half = 0.5 * widths[widths.len() / 2];
    // The part of the row between `q0` and `q1`, `inset` inwards from both.
    let part = |q0: f64, q1: f64, inset: f64| {
        let p = line.at(0.5 * (q0 + q1));
        Rect::from_ltrb(
            (p - half).floor() as i32,
            (q0 + inset).floor() as i32,
            (p + half).ceil() as i32,
            (q1 - inset).ceil() as i32,
        )
        .intersect(&strip.rect())
    };
    let ink_in = |r: Rect| match r.area() {
        0 => 0.0,
        area => strip.count_black_in(r) as f64 / area as f64,
    };

    let steps = Steps::of(&bars, px_per_mm)?;
    // Which ends are the first ones? The slots show their long sides, or are dark; what lies
    // between two slots is clean. Of bare bars, more make whole slots.
    let inset = mm(ALONG_MM + 2.0 * HALF_BAR_MM);
    let row = [steps, steps.swapped()]
        .into_iter()
        .filter(|s| {
            let gap = s.step - s.length;
            (mm(MIN_LENGTH_MM)..=mm(MAX_LENGTH_MM)).contains(&s.length) && gap >= mm(MIN_GAP_MM)
        })
        .max_by_key(|s| {
            let (first, last) = s.places(&bars);
            (first..=last)
                .map(|k| {
                    let (q0, q1) = s.slot(k);
                    let whole = s.sees(&bars, q0) && s.sees(&bars, q1);
                    let dark =
                        ink_in(part(q0, q1, inset)) > ink_in(part(q1, q0 + s.step, inset)) + CLEAN;
                    usize::from(whole) + usize::from(dark)
                })
                .sum::<usize>()
        })?;

    let (first, last) = row.places(&bars);
    let places = (last - first + 1) as usize;
    let seen: Vec<&Bar> = bars.iter().filter(|b| row.explains(b)).collect();
    let (from, to) = (seen.first()?.q, seen.last()?.q);
    let span = to - from;
    // The marks in the same line that have no place in the row.
    let strange = bars.iter().filter(|b| b.q > from && b.q < to).count() + 2 - seen.len();
    let plain = seen
        .iter()
        .filter(|b| {
            let (q0, q1) = row.slot(row.place(b));
            is_plain(&strip, &marks[b.mark], b.q, px_per_mm)
                || runs_along(&strip, part(q0, q1, 0.0))
        })
        .count();
    let clean = (first..last)
        .filter(|&k| {
            let q1 = row.slot(k).1;
            ink_in(part(q1, q1 + row.step - row.length, inset)) <= CLEAN
        })
        .count();
    // Ink beside the slots, on the side of the page: boxes to tick, or numbers.
    let (rim, near) = (mm(2.0 * HALF_BAR_MM), mm(BESIDE_MM));
    let beside = (first..=last)
        .filter(|&k| {
            let (q0, q1) = row.slot(k);
            let r = part(q0, q1, 0.0);
            let side = Rect::from_ltrb(
                r.right() + rim as i32,
                r.y,
                r.right() + near as i32,
                r.bottom(),
            );
            ink_in(side.intersect(&strip.rect())) > CLEAN
        })
        .count();
    // How dark the slots are inside: a row of black ones is of dark holes, or printed.
    let inside = median((first..=last).map(|k| {
        let (q0, q1) = row.slot(k);
        ink_in(part(q0, q1, inset))
    }));
    // Slanted ones are stripes.
    let slant = median((first..=last).filter_map(|k| {
        let (q0, q1) = row.slot(k);
        slant_of(&strip, part(q0, q1, 0.0))
    }));
    log::trace!(
        "{edge:?}: {} bars of {} slots of {:.1} mm every {:.1} mm, {:.1} mm wide, {:.2} of the \
         edge; {plain} plain, {strange} more, {clean} spaces clean, ink beside {beside}, \
         {inside:.2} inside, slant {:.2} mm",
        seen.len(),
        places,
        row.length / px_per_mm,
        row.step / px_per_mm,
        2.0 * half / px_per_mm,
        span / along as f64,
        slant / px_per_mm,
    );
    if seen.len() < MIN_BARS
        || span < MIN_SPAN * along as f64
        || (seen.len() as f64) < MIN_SEEN * 2.0 * places as f64
        || (plain as f64) < MIN_PLAIN * seen.len() as f64
        || strange as f64 > MAX_STRANGE * seen.len() as f64
        || (clean as f64) < MIN_CLEAN * (places - 1) as f64
        || 2 * beside > places
        || inside > MAX_INSIDE
        || (inside > DARK_INSIDE && slant.abs() > mm(MAX_SLANTED_MM))
    {
        return None;
    }

    // All the slots of the row, to both ends of the paper: those that show too little to be
    // seen here leave their specks.
    let end = mm(HALF_BAR_MM);
    let holes = (first - places as i64..=last + places as i64)
        .map(|k| {
            let (q0, q1) = row.slot(k);
            let place = part(q0 - end, q1 + end, 0.0);
            seen.iter()
                .filter(|b| (b.q - q0).abs() <= row.tol || (b.q - q1).abs() <= row.tol)
                .fold(place, |r, b| r.unite(&marks[b.mark]))
        })
        .filter(|r| !r.is_empty())
        .map(|r| in_image(edge, &r, size))
        .collect();
    Some(HoleRow { edge, holes })
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut v: Vec<f64> = values.collect();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// How much farther along the row the ink of the inner half of the slot `r` of `strip` lies than
/// that of its outer half; `None` if one of them has none.
fn slant_of(strip: &BinaryImage, r: Rect) -> Option<f64> {
    let middle = r.x + r.w / 2;
    let mean = |from: i32, to: i32| {
        let (mut n, mut sum) = (0.0, 0.0);
        for y in r.y..r.bottom() {
            for x in from..to {
                if strip.get(x as u32, y as u32) {
                    n += 1.0;
                    sum += f64::from(y);
                }
            }
        }
        (n > 0.0).then_some(sum / n)
    };
    Some(mean(middle, r.right())? - mean(r.x, middle)?)
}

/// Whether the ink of `r`, an end of a mark of `strip`, runs across it: straight, as a slot ends,
/// not as most letters do.
fn crosses(strip: &BinaryImage, r: Rect) -> bool {
    let inked = (r.x..r.right())
        .filter(|&x| (r.y..r.bottom()).any(|y| strip.get(x as u32, y as u32)))
        .count();
    4 * inked >= 3 * r.w as usize
}

/// Whether ink runs from one end of the slot `r` of `strip` to the other: its long sides, or
/// the slot dark all over.
fn runs_along(strip: &BinaryImage, r: Rect) -> bool {
    let inked = (r.y..r.bottom())
        .filter(|&y| (r.x..r.right()).any(|x| strip.get(x as u32, y as u32)))
        .count();
    10 * inked >= 9 * r.h as usize
}

/// Whether the mark `r` of `strip`, around `q`, is a bar (or the end of a slot dark inside),
/// not a letter or a number: across it, its ink is thin, or runs a long way.
fn is_plain(strip: &BinaryImage, r: &Rect, q: f64, px_per_mm: f64) -> bool {
    let mm = |v: f64| v * px_per_mm;
    let around = Rect::from_ltrb(
        r.x,
        r.y.min((q - mm(1.5)) as i32),
        r.right(),
        r.bottom().max((q + mm(1.5)) as i32),
    )
    .intersect(&strip.rect());
    let (mut inked, mut plain) = (0, 0);
    for x in around.x..around.right() {
        let black = |y: i32| strip.get(x as u32, y as u32);
        let ink = (around.y..around.bottom()).filter(|&y| black(y)).count();
        if ink == 0 {
            continue;
        }
        let first = (around.y..around.bottom()).find(|&y| black(y)).unwrap_or(0);
        let last = (around.y..around.bottom())
            .rfind(|&y| black(y))
            .unwrap_or(0);
        let extent = (last - first + 1) as f64;
        inked += 1;
        if extent <= mm(THICK_MM)
            || (extent >= mm(DARK_MM).min(around.h as f64) && ink as f64 >= 0.9 * extent)
        {
            plain += 1;
        }
    }
    2 * plain >= inked
}

/// A line along the edge: `p = p0 + slant * q`.
#[derive(Clone, Copy, Debug)]
struct Line {
    p0: f64,
    slant: f64,
}

impl Line {
    fn at(&self, q: f64) -> f64 {
        self.p0 + self.slant * q
    }
}

/// The largest group of bars of the same width in a line along the edge, in order.
fn in_line(bars: Vec<Bar>, along: f64, px_per_mm: f64) -> Option<(Vec<Bar>, Line)> {
    let tol = ACROSS_MM * px_per_mm;
    let mut best: Option<(usize, Line, f64)> = None;
    for (i, a) in bars.iter().enumerate() {
        for b in &bars[i + 1..] {
            let dq = b.q - a.q;
            if dq.abs() < 0.3 * along || (a.width - b.width).abs() > 0.3 * a.width.min(b.width) {
                continue;
            }
            let slant = (b.p - a.p) / dq;
            if slant.abs() > MAX_SLANT {
                continue;
            }
            let line = Line {
                p0: a.p - slant * a.q,
                slant,
            };
            let width = 0.5 * (a.width + b.width);
            let n = bars.iter().filter(|c| fits(c, &line, width, tol)).count();
            if best.is_none_or(|(m, _, _)| n > m) {
                best = Some((n, line, width));
            }
        }
    }
    let (n, line, width) = best?;
    if n < MIN_BARS {
        return None;
    }
    let mut row: Vec<Bar> = bars
        .into_iter()
        .filter(|c| fits(c, &line, width, tol))
        .collect();
    row.sort_by(|a, b| a.q.total_cmp(&b.q));
    Some((row, line))
}

fn fits(b: &Bar, line: &Line, width: f64, tol: f64) -> bool {
    (b.p - line.at(b.q)).abs() <= tol && (b.width - width).abs() <= 0.35 * width
}

/// Two series of bars with the same step: the ends of the slots of a row. The slot `k` begins
/// at `origin + k * step` and is `length` long.
#[derive(Clone, Copy, Debug)]
struct Steps {
    step: f64,
    origin: f64,
    length: f64,
    tol: f64,
}

impl Steps {
    /// The two series that explain most of `bars` (in order along the row).
    fn of(bars: &[Bar], px_per_mm: f64) -> Option<Self> {
        if !(MIN_BARS..=MAX_BARS).contains(&bars.len()) {
            return None;
        }
        let (shortest, longest) = (MIN_STEP_MM * px_per_mm, MAX_STEP_MM * px_per_mm);
        let tol = ALONG_MM * px_per_mm;
        let mut best: Option<(f64, Self)> = None;
        for (i, a) in bars.iter().enumerate() {
            for b in &bars[i + 1..] {
                // Some steps apart: the farther, the better the step is known.
                let apart = b.q - a.q;
                let fewest = (apart / longest).ceil().max(3.0) as i64;
                let most = (apart / shortest).floor() as i64;
                for n in fewest..=most {
                    let step = apart / n as f64;
                    let of_first = bars.iter().filter(|c| off(c.q - a.q, step) <= tol).count();
                    if of_first < MIN_BARS / 3 || 3 * of_first < bars.len() / 2 {
                        continue;
                    }
                    if let Some(found) = Self::with(bars, a.q, step, tol)
                        && best.as_ref().is_none_or(|(score, _)| found.0 > *score)
                    {
                        best = Some(found);
                    }
                }
            }
        }
        Some(best?.1)
    }

    /// The series of `step` from `origin` and the best other one with it, and how good they are:
    /// the bars they explain, less a part of
    /// those that should be there too.
    fn with(bars: &[Bar], origin: f64, step: f64, tol: f64) -> Option<(f64, Self)> {
        let after = |b: &Bar| (b.q - origin).rem_euclid(step);
        let mut rest: Vec<f64> = bars
            .iter()
            .filter(|b| off(b.q - origin, step) > tol)
            .map(after)
            .collect();
        let of_first = bars.len() - rest.len();
        rest.sort_by(f64::total_cmp);
        let near = |at: f64| rest.iter().filter(move |r| (**r - at).abs() <= tol);
        let at = rest.iter().copied().max_by_key(|&at| near(at).count())?;
        let of_second = near(at).count();
        // Both ends of the slots show, here and there one alone.
        if 3 * of_second < of_first || 3 * of_first < of_second {
            return None;
        }
        let steps = Self {
            step,
            origin,
            length: near(at).sum::<f64>() / of_second as f64,
            tol,
        };
        let (first, last) = steps.places(bars);
        let seen = (of_first + of_second) as f64;
        let missing = 2.0 * (last - first + 1) as f64 - seen;
        Some((seen - 0.2 * missing.max(0.0), steps))
    }

    /// The same series, the second ends taken for the first ones.
    fn swapped(self) -> Self {
        Self {
            origin: self.origin + self.length,
            length: self.step - self.length,
            ..self
        }
    }

    fn slot(&self, place: i64) -> (f64, f64) {
        let q0 = self.origin + place as f64 * self.step;
        (q0, q0 + self.length)
    }

    fn explains(&self, b: &Bar) -> bool {
        off(b.q - self.origin, self.step) <= self.tol
            || off(b.q - self.origin - self.length, self.step) <= self.tol
    }

    fn sees(&self, bars: &[Bar], q: f64) -> bool {
        bars.iter().any(|b| (b.q - q).abs() <= self.tol)
    }

    /// The place of the slot of a bar the series explain.
    fn place(&self, b: &Bar) -> i64 {
        let from = (b.q - self.origin) / self.step;
        if off(b.q - self.origin, self.step) <= self.tol {
            from.round() as i64
        } else {
            from.floor() as i64
        }
    }

    /// The places of the first and the last slots of which a bar is seen.
    fn places(&self, bars: &[Bar]) -> (i64, i64) {
        let seen = || {
            bars.iter()
                .filter(|b| self.explains(b))
                .map(|b| self.place(b))
        };
        (seen().min().unwrap_or(0), seen().max().unwrap_or(0))
    }
}

/// How far `q` is from a multiple of `step`.
fn off(q: f64, step: f64) -> f64 {
    (q - (q / step).round() * step).abs()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PX_PER_MM: f64 = 150.0 / 25.4;
    const EDGES: [Edge; 4] = [Edge::Left, Edge::Top, Edge::Right, Edge::Bottom];

    fn mm(v: f64) -> i32 {
        (v * PX_PER_MM).round() as i32
    }

    fn page() -> BinaryImage {
        BinaryImage::new(mm(155.0) as u32, mm(220.0) as u32)
    }

    fn put(img: &mut BinaryImage, x: f64, y: f64, w: f64, h: f64) {
        let r = Rect::new(mm(x), mm(y), mm(w).max(1), mm(h).max(1));
        img.fill_rect(r, BWColor::Black);
    }

    /// Slots of 8 x 3 mm every 16.2 mm, 6 mm from the left edge, of which only the two ends show.
    fn comb(img: &mut BinaryImage) {
        for i in 0..13 {
            let y = 6.0 + 16.2 * f64::from(i);
            put(img, 5.0, y, 3.0, 0.5);
            put(img, 5.0, y + 7.5, 3.0, 0.5);
        }
    }

    fn rows(img: &BinaryImage) -> Vec<HoleRow> {
        slot_rows(img, EDGES, PX_PER_MM)
    }

    #[test]
    fn the_ends_of_slots_make_a_row() {
        let mut img = page();
        comb(&mut img);
        let found = rows(&img);
        assert_eq!(found.len(), 1);
        assert!(matches!(found[0].edge, Edge::Left));
        assert!(found[0].holes.len() >= 12, "{}", found[0].holes.len());
        // Also beside text, and with some of the ends missing.
        for line in 0..30 {
            put(&mut img, 22.0, 10.0 + 6.5 * f64::from(line), 110.0, 2.0);
        }
        for i in [2, 3, 7] {
            let r = Rect::new(mm(4.0), mm(5.0 + 16.2 * f64::from(i)), mm(6.0), mm(2.0));
            img.fill_rect(r, BWColor::White);
        }
        assert_eq!(rows(&img).len(), 1);
    }

    #[test]
    fn print_is_no_row_of_slots() {
        // The dashes of a list: one series, every 8 mm.
        let mut dashes = page();
        for i in 0..25 {
            put(&mut dashes, 8.0, 10.0 + 8.0 * f64::from(i), 3.0, 0.5);
            put(&mut dashes, 13.0, 9.0 + 8.0 * f64::from(i), 90.0, 2.0);
        }
        assert!(rows(&dashes).is_empty(), "dashes");
        // A band of black stripes across the page, at its foot.
        let mut stripes = page();
        for i in 0..13 {
            put(&mut stripes, 4.0 + 11.0 * f64::from(i), 210.0, 6.0, 4.0);
        }
        assert!(rows(&stripes).is_empty(), "stripes");
        // And slanted ones, as around an envelope.
        let mut slanted = page();
        for i in 0..13 {
            for line in 0..30 {
                let (x, y) = (10.0 + 11.0 * f64::from(i), 207.0 + 0.2 * f64::from(line));
                put(&mut slanted, x - 0.2 * f64::from(line), y, 3.5, 0.25);
            }
        }
        assert!(rows(&slanted).is_empty(), "slanted stripes");
        // A few slots only, in a corner of the page.
        let mut few = page();
        for i in 0..3 {
            put(&mut few, 5.0, 6.0 + 16.2 * f64::from(i), 3.0, 0.5);
            put(&mut few, 5.0, 13.5 + 16.2 * f64::from(i), 3.0, 0.5);
        }
        assert!(rows(&few).is_empty(), "few");
        // A column of numbers, as wide as slots, on every line.
        let mut numbers = page();
        for i in 0..40 {
            for d in 0..2 {
                let (x, y) = (6.0 + 1.6 * f64::from(d), 10.0 + 5.0 * f64::from(i));
                put(&mut numbers, x, y, 1.3, 0.4);
                put(&mut numbers, x, y, 0.4, 2.2);
                put(&mut numbers, x, y + 1.8, 1.3, 0.4);
            }
        }
        assert!(rows(&numbers).is_empty(), "numbers");
        assert!(rows(&page()).is_empty());
    }
}

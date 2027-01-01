//! Stage 4, "Select Content". Port of `ContentBoxFinder`: binarization, shadow and garbage
//! removal, despeckling, blocks of content between the biggest white rectangles
//! (`MaxWhitespaceFinder`), then the trimming of the blocks along the sides that are closer to
//! the garbage (shadows, the texture of the paper edge, specks) than to the rest of the
//! content.

use std::cell::LazyCell;
use std::collections::{HashSet, VecDeque};

use scantailor_imageproc::binarize::binarize_wolf;
use scantailor_imageproc::conncomp::{Component, find_components};
use scantailor_imageproc::despeckle::despeckle_in_place;
use scantailor_imageproc::influence::spread_labels;
use scantailor_imageproc::morphology::{close_brick, dilate_brick, open_brick};
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::sedm::{Borders, DistType, Sedm};
use scantailor_imageproc::seedfill::seed_fill;
use scantailor_imageproc::whitespace::{
    MaxWhitespaceFinder, ObstacleMode, by_area, prefer_horizontal, prefer_vertical,
};
use scantailor_imageproc::{
    BWColor, BinaryImage, Connectivity, DespeckleLevel, GrayImage, PointF, Rect, RectF,
};

/// Resolution the detection works at.
pub const CONTENT_DPI: u32 = 150;

/// What [`find_content_box`] finds, in pixels of its image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FoundContent {
    /// The content box; `None` if the page looks blank.
    pub content: Option<Rect>,
    /// The frame printed around the page, if it has one.
    pub frame: Option<Rect>,
}

/// Finds the content box (`ContentBoxFinder::findContentBox`), which is the frame printed around
/// the page where there is one ([`super::frame`]).
///
/// `gray150`: the deskewed page (K space) at 150 DPI, where areas outside the image are dark;
/// `outline150`: the page outline in it; `text150`: the part of it that the text of a page without
/// a frame is looked for in, all of it or what is between the dirt at its edges
/// ([`crate::stages::split::Detected::look_between`]).
pub fn find_content_box(
    gray150: &GrayImage,
    outline150: &[PointF],
    text150: &[PointF],
    level: DespeckleLevel,
) -> FoundContent {
    if gray150.width() == 0 || gray150.height() == 0 {
        return FoundContent::default();
    }
    let mut bw = page_without_holes(gray150, outline150);
    crate::debug::gray("content_gray150", gray150);
    crate::debug::binary("content_bw150", &bw);
    // Of a page that was rotated, a tab at the edge of the paper touches what lies outside; one
    // whose number the edge cuts needs it.
    let mut tabs = printed_tabs(&bw);
    let mut on_paper = bw.clone();
    fill_except(&mut on_paper, BWColor::White, outline150);
    tabs.extend(printed_tabs(&on_paper));
    let frame = super::frame::find_frame(&on_paper, gray150, outline150, CONTENT_DPI);
    let found = match frame {
        Some(frame) => Some(super::frame::content_around(&on_paper, frame, CONTENT_DPI)),
        None if text150 == outline150 => content_box_of(bw, level),
        // As on a page cut there.
        None => {
            fill_except(&mut bw, BWColor::Black, text150);
            let area = RectF::bounding(text150)
                .to_rect_outer()
                .intersect(&bw.rect());
            let found = content_box_of(bw.crop(area), level);
            found.map(|r| Rect::new(r.x + area.x, r.y + area.y, r.w, r.h))
        }
    };
    let content = tabs
        .into_iter()
        .fold(found, |all, tab| Some(all.map_or(tab, |r| r.unite(&tab))));
    FoundContent { content, frame }
}

/// The page `gray150` in black and white, black outside its outline, without its punched holes,
/// which are not content.
pub fn page_without_holes(gray150: &GrayImage, outline150: &[PointF]) -> BinaryImage {
    let mut bw = binarize_page(gray150, outline150, BWColor::Black);
    let rows = super::holes::remove_hole_rows(&mut bw, CONTENT_DPI);
    super::holes::remove_pale_slots(&mut bw, gray150, outline150, &rows, CONTENT_DPI);
    bw
}

/// The content box of the binarized page `bw`, without its holes.
fn content_box_of(bw: BinaryImage, level: DespeckleLevel) -> Option<Rect> {
    let (w, h) = bw.size();

    // Shadows: big black areas, and whatever touches them.
    let mut shadows_seed = open_brick(&bw, (200, 14), BWColor::Black);
    shadows_seed.or_assign(&open_brick(&bw, (14, 300), BWColor::Black));
    let dilated = dilate_brick(&bw, (3, 3), BWColor::White);
    let mut garbage = seed_fill(&shadows_seed, &dilated, Connectivity::Conn8);
    drop(dilated);
    garbage.and_assign(&bw);
    crate::debug::binary("content_shadows", &garbage);
    filter_shadows(&mut garbage);
    crate::debug::binary("content_filtered_shadows", &garbage);

    let mut content = bw;
    content.subtract_assign(&garbage);
    let mut despeckled = content.clone();
    despeckle_in_place(&mut despeckled, (CONTENT_DPI, CONTENT_DPI), level);
    crate::debug::binary("content_despeckled", &despeckled);

    // Blocks of content, between the biggest white rectangles.
    let mut blocks = BinaryImage::filled(w, h, BWColor::Black);
    let area_threshold = w.min(h) as i64;
    let mut hor = MaxWhitespaceFinder::new(&despeckled, prefer_horizontal, (1, 1));
    for _ in 0..80 {
        let Some(mut ws) = hor.next(ObstacleMode::Manual, 1000) else {
            break;
        };
        if ws.area() < area_threshold {
            break;
        }
        blocks.fill_rect(ws, BWColor::White);
        let fraction = ws.h / 5;
        ws = Rect::new(ws.x, ws.y + fraction, ws.w, ws.h - 2 * fraction);
        hor.add_obstacle(ws);
    }
    let mut vert = MaxWhitespaceFinder::new(&despeckled, prefer_vertical, (1, 1));
    for _ in 0..40 {
        let Some(mut ws) = vert.next(ObstacleMode::Manual, 1000) else {
            break;
        };
        if ws.area() < area_threshold {
            break;
        }
        blocks.fill_rect(ws, BWColor::White);
        let fraction = ws.w / 5;
        ws = Rect::new(ws.x + fraction, ws.y, ws.w - 2 * fraction, ws.h);
        vert.add_obstacle(ws);
    }
    crate::debug::binary("content_blocks", &blocks);
    trim_content_blocks(&despeckled, &mut blocks);

    // Some more white rectangles, to separate blocks that do not belong together.
    let mut tmp = blocks.inverted();
    tmp.or_assign(&content);
    let mut more = MaxWhitespaceFinder::new(&tmp, by_area, (4, 4));
    drop(tmp);
    for _ in 0..10 {
        let Some(ws) = more.next(ObstacleMode::Auto, 1000) else {
            break;
        };
        if ws.area() < area_threshold {
            break;
        }
        blocks.fill_rect(ws, BWColor::White);
    }
    trim_content_blocks(&despeckled, &mut blocks);
    drop(despeckled);
    remove_areas_touching_borders(&mut blocks);
    crate::debug::binary("content_blocks_final", &blocks);

    // The content pixels that are text: those of the blocks (the original estimates a text
    // mask here only when asked on its command line).
    let mut text = blocks.clone();
    text.and_assign(&content);

    let mut rect = blocks.content_bounding_box(BWColor::Black)?;
    let (hor_garbage, vert_garbage) = segment_garbage(&garbage);
    drop(garbage);
    let mut hor_garbage = Garbage::new(hor_garbage, Borders::HORIZONTAL);
    let mut vert_garbage = Garbage::new(vert_garbage, Borders::VERTICAL);
    let finder = Trimmer {
        content: &content,
        blocks: &blocks,
        text: &text,
    };

    const LEFT: u8 = 1;
    const RIGHT: u8 = 2;
    const TOP: u8 = 4;
    const BOTTOM: u8 = 8;
    let mut sides = LEFT | RIGHT | TOP | BOTTOM;
    while sides != 0 && !rect.is_empty() {
        for (side, others) in [
            (LEFT, TOP | BOTTOM),
            (RIGHT, TOP | BOTTOM),
            (TOP, LEFT | RIGHT),
            (BOTTOM, LEFT | RIGHT),
        ] {
            if sides & side == 0 {
                continue;
            }
            sides &= !side;
            let old = rect;
            let garbage = if side & (LEFT | RIGHT) != 0 {
                &mut vert_garbage
            } else {
                &mut hor_garbage
            };
            rect = finder.trim_side(side_of(side), rect, garbage);
            if rect.is_empty() {
                return None;
            }
            if rect != old {
                sides |= side | others;
            }
        }
        if rect.w < 8 || rect.h < 8 {
            return None;
        }
        // A thin vertical line is not content.
        if rect.w < 30 && rect.h > rect.w * 20 {
            return None;
        }
    }
    (!rect.is_empty() && is_written(&content, rect)).then_some(rect)
}

/// Whether the ink of `content` in `rect` is more than the dust of a blank page: specks, the
/// broken lines that dust on the glass leaves down the image, and what single holes, staples and
/// the wire of a spiral leave along the edges. An addition of this port.
fn is_written(content: &BinaryImage, rect: Rect) -> bool {
    // At 150 DPI: the digits of a page number are 1.9 mm tall or more; several marks of 1.4 mm
    // are text too.
    const TALL: i32 = 11;
    const SHORT: i32 = 8;
    const MIN_SHORT: usize = 3;
    // A spot: what is as solid as this, and no longer than so many times its width, or so close to
    // the edge of the page; with no mark beside it within so many pixels (4 mm), as a letter has.
    const SOLID: f64 = 0.62;
    const ROUND: i32 = 3;
    const AT_EDGE: i32 = 50;
    const BESIDE: i32 = 24;
    // But for a digit, which a page number may be alone: taller than wide, of up to 5 mm, in this
    // part of the page at its top or bottom, and so far (12 mm) from its sides.
    const MAX_DIGIT: i32 = 30;
    const NUMBER_AT: f64 = 0.15;
    const TO_SIDE: i32 = 75;
    let (_, mut marks) = find_components(&content.crop(rect), Connectivity::Conn8);
    let long = |r: &Rect| r.w.max(r.h);
    // A thin line across the page is a rule; one down it, most likely dust.
    marks.retain(|c| long(&c.rect) >= SHORT / 2 && c.rect.w >= 3);
    let (w, h) = (content.width() as i32, content.height() as i32);
    let is_spot = |c: &Component| {
        let r = c.rect;
        let solid = c.pixels as f64 >= SOLID * r.area() as f64 && long(&r) <= ROUND * r.w.min(r.h);
        let (x, y) = (rect.x + r.x + r.w / 2, rect.y + r.y + r.h / 2);
        let (to_side, to_end) = (x.min(w - x), y.min(h - y));
        let number = (TALL..=MAX_DIGIT).contains(&r.h)
            && (5 * r.w..=10 * r.w).contains(&(4 * r.h))
            && to_end as f64 <= NUMBER_AT * h as f64
            && to_side > TO_SIDE;
        if number {
            return false;
        }
        let at_edge = to_side.min(to_end) <= AT_EDGE;
        let area = Rect::new(r.x - BESIDE, r.y, r.w + 2 * BESIDE, r.h);
        let alone = marks
            .iter()
            .filter(|o| !o.rect.intersect(&area).is_empty())
            .count()
            == 1;
        alone && (solid || at_edge)
    };
    let sizes: Vec<i32> = marks
        .iter()
        .filter(|c| long(&c.rect) >= SHORT && !is_spot(c))
        .map(|c| long(&c.rect))
        .collect();
    let written = sizes.len() >= MIN_SHORT || sizes.iter().any(|&s| s >= TALL);
    if !written {
        log::debug!("only specks in {rect:?}: a blank page");
    }
    written
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

fn side_of(bit: u8) -> Side {
    match bit {
        1 => Side::Left,
        2 => Side::Right,
        4 => Side::Top,
        _ => Side::Bottom,
    }
}

/// What was found to be garbage along the sides, with a cached distance map to it
/// (`ContentBoxFinder::Garbage`).
struct Garbage {
    image: BinaryImage,
    borders: Borders,
    sedm: Option<Sedm>,
}

impl Garbage {
    fn new(image: BinaryImage, borders: Borders) -> Self {
        Self {
            image,
            borders,
            sedm: None,
        }
    }

    fn add(&mut self, src: &BinaryImage, rect: Rect) {
        or_rect(&mut self.image, src, rect);
        self.sedm = None;
    }

    fn sedm(&mut self) -> &Sedm {
        let (image, borders) = (&self.image, self.borders);
        self.sedm
            .get_or_insert_with(|| Sedm::new(image, DistType::ToBlack, borders))
    }
}

/// The images that `trim` decides on.
struct Trimmer<'a> {
    content: &'a BinaryImage,
    blocks: &'a BinaryImage,
    text: &'a BinaryImage,
}

impl Trimmer<'_> {
    /// `trimLeft`, `trimRight`, `trimTop`, `trimBottom`: tries to cut the outermost block on
    /// `side` off `area`, then the next ones together with it while they may be garbage.
    fn trim_side(&self, side: Side, area: Rect, garbage: &mut Garbage) -> Rect {
        let vertical = matches!(side, Side::Left | Side::Right);
        let hist = sliced_histogram(self.blocks, area, vertical);
        let n = hist.len() as i32;
        let origin = if vertical { area.x } else { area.y };
        let forward = matches!(side, Side::Left | Side::Top);
        let mut start = if forward { 0 } else { n - 1 };
        while (0..n).contains(&start) {
            let step = if forward { 1 } else { -1 };
            let mut first_ws = start;
            while (0..n).contains(&first_ws) && hist[first_ws as usize] != 0 {
                first_ws += step;
            }
            let mut first_non_ws = first_ws;
            while (0..n).contains(&first_non_ws) && hist[first_non_ws as usize] == 0 {
                first_non_ws += step;
            }
            let (ws, non_ws) = (first_ws + origin, first_non_ws + origin);
            let (new_area, removed) = match side {
                Side::Left => (
                    Rect::from_ltrb(non_ws, area.y, area.right(), area.bottom()),
                    Rect::from_ltrb(area.x, area.y, ws, area.bottom()),
                ),
                Side::Right => (
                    Rect::from_ltrb(area.x, area.y, non_ws + 1, area.bottom()),
                    Rect::from_ltrb(ws + 1, area.y, area.right(), area.bottom()),
                ),
                Side::Top => (
                    Rect::from_ltrb(area.x, non_ws, area.right(), area.bottom()),
                    Rect::from_ltrb(area.x, area.y, area.right(), ws),
                ),
                Side::Bottom => (
                    Rect::from_ltrb(area.x, area.y, area.right(), non_ws + 1),
                    Rect::from_ltrb(area.x, ws + 1, area.right(), area.bottom()),
                ),
            };
            if new_area.is_empty() {
                return area;
            }
            if removed.is_empty() {
                return new_area;
            }
            let (result, retry) = self.trim(area, new_area, removed, garbage);
            if !retry {
                return result;
            }
            start = first_non_ws;
        }
        area
    }

    /// `ContentBoxFinder::trim`: whether what lies in `removed` is closer to the garbage than
    /// to the rest of the content (`new_area`). Returns the area to keep, and whether the next
    /// block may be tried together with this one.
    fn trim(
        &self,
        area: Rect,
        new_area: Rect,
        removed: Rect,
        garbage: &mut Garbage,
    ) -> (Rect, bool) {
        // Don't trim too much, unless there is nothing but garbage on the page.
        if removed.area() as f64 > 0.3 * new_area.area() as f64 && removed.w >= 6 && removed.h >= 6
        {
            return (area, false);
        }
        let content_pixels = self.content.count_black_in(removed);
        let vertical_cut = new_area.y == area.y && new_area.bottom() == area.bottom();
        // From 0 to 1: below 0.5 objects are more likely garbage, above less likely.
        let mut bias = if vertical_cut { 0.5 } else { 0.65 };
        let text_pixels = self.text.count_black_in(removed);
        if text_pixels == 0 {
            bias = if vertical_cut { 0.4 } else { 0.5 };
        } else {
            let total = content_pixels + garbage.image.count_black_in(removed) + 1;
            let (min_influence, max_influence, upper) = (0.2, 1.0, 5000.0);
            let influence = if (text_pixels as f64) < upper {
                min_influence
                    + (max_influence - min_influence) * (text_pixels as f64).ln() / f64::ln(upper)
            } else {
                max_influence
            };
            bias += (1.0 - bias) * influence * text_pixels as f64 / total as f64;
            bias = bias.clamp(0.0, 1.0);
        }

        let mut remaining = BinaryImage::new(self.blocks.width(), self.blocks.height());
        or_rect(&mut remaining, self.content, new_area);
        let mut blocks_there =
            BinaryImage::filled(self.blocks.width(), self.blocks.height(), BWColor::White);
        or_rect(&mut blocks_there, self.blocks, new_area);
        remaining.and_assign(&blocks_there);
        drop(blocks_there);
        let to_others = Sedm::new(&remaining, DistType::ToBlack, Borders::NONE);
        drop(remaining);
        let to_garbage = garbage.sedm();

        let (mut sum_garbage, mut sum_others) = (0.0f64, 0.0f64);
        let w = self.blocks.width() as usize;
        for y in removed.y..removed.bottom() {
            let line = self.blocks.line(y as u32);
            for x in removed.x..removed.right() {
                let x = x as usize;
                if line[x >> 5] & ((1u32 << 31) >> (x & 31)) != 0 {
                    let i = y as usize * w + x;
                    sum_garbage += (to_garbage.data()[i] as f64).sqrt();
                    sum_others += (to_others.data()[i] as f64).sqrt();
                }
            }
        }
        sum_garbage *= bias;
        sum_others *= 1.0 - bias;
        if sum_garbage < sum_others {
            garbage.add(self.content, removed);
            (new_area, false)
        } else {
            (area, bias < 0.85)
        }
    }
}

/// Black pixels of each column (`vertical`) or row of `img` within `area`.
fn sliced_histogram(img: &BinaryImage, area: Rect, vertical: bool) -> Vec<u32> {
    let area = area.intersect(&img.rect());
    if area.is_empty() {
        return Vec::new();
    }
    if vertical {
        let mut hist = vec![0u32; area.w as usize];
        for y in area.y..area.bottom() {
            let line = img.line(y as u32);
            for (i, x) in (area.x..area.right()).enumerate() {
                let x = x as usize;
                hist[i] += (line[x >> 5] >> (31 - (x & 31))) & 1;
            }
        }
        hist
    } else {
        (area.y..area.bottom())
            .map(|y| img.count_black_in(Rect::new(area.x, y, area.w, 1)) as u32)
            .collect()
    }
}

/// `dst |= src` within `rect`.
fn or_rect(dst: &mut BinaryImage, src: &BinaryImage, rect: Rect) {
    let rect = rect.intersect(&dst.rect()).intersect(&src.rect());
    for y in rect.y..rect.bottom() {
        let s = src.line(y as u32).to_vec();
        let d = dst.line_mut(y as u32);
        for x in rect.x..rect.right() {
            let x = x as usize;
            let bit = (1u32 << 31) >> (x & 31);
            if s[x >> 5] & bit != 0 {
                d[x >> 5] |= bit;
            }
        }
    }
}

/// Shrinks each block (4-connected) of `blocks` to the bounding box of the `content` pixels in
/// it; blocks without content disappear (`trimContentBlocksInPlace`).
fn trim_content_blocks(content: &BinaryImage, blocks: &mut BinaryImage) {
    let (map, comps) = find_components(blocks, Connectivity::Conn4);
    let w = blocks.width() as usize;
    let n = comps.len() + 1;
    let (mut l, mut t, mut r, mut b) = (
        vec![i32::MAX; n],
        vec![i32::MAX; n],
        vec![i32::MIN; n],
        vec![i32::MIN; n],
    );
    for y in 0..blocks.height() as usize {
        let line = content.line(y as u32);
        for x in 0..w {
            let label = map.labels[y * w + x] as usize;
            if label != 0 && line[x >> 5] & ((1u32 << 31) >> (x & 31)) != 0 {
                l[label] = l[label].min(x as i32);
                r[label] = r[label].max(x as i32);
                t[label] = t[label].min(y as i32);
                b[label] = b[label].max(y as i32);
            }
        }
    }
    for y in 0..blocks.height() as usize {
        let line = blocks.line_mut(y as u32);
        for x in 0..w {
            let label = map.labels[y * w + x] as usize;
            if label == 0 {
                continue;
            }
            let (xi, yi) = (x as i32, y as i32);
            if xi < l[label] || xi > r[label] || yi < t[label] || yi > b[label] {
                line[x >> 5] &= !((1u32 << 31) >> (x & 31));
            }
        }
    }
}

/// Splits the garbage into what lies along the vertical sides and along the horizontal ones
/// (`segmentGarbage`): long lines of it, and what is closer to each.
fn segment_garbage(garbage: &BinaryImage) -> (BinaryImage, BinaryImage) {
    let (w, h) = garbage.size();
    let mut hor = open_brick(garbage, (200, 1), BWColor::White);
    or_rect(&mut hor, garbage, Rect::new(0, 0, w as i32, 1));
    or_rect(&mut hor, garbage, Rect::new(0, h as i32 - 1, w as i32, 1));
    let mut vert = open_brick(garbage, (1, 200), BWColor::White);
    or_rect(&mut vert, garbage, Rect::new(0, 0, 1, h as i32));
    or_rect(&mut vert, garbage, Rect::new(w as i32 - 1, 0, 1, h as i32));

    let (wu, hu) = (w as usize, h as usize);
    let mut labels = vec![0u32; wu * hu];
    for (img, label) in [(&vert, 1u32), (&hor, 2u32)] {
        for y in 0..hu {
            let line = img.line(y as u32);
            for x in 0..wu {
                if line[x >> 5] & ((1u32 << 31) >> (x & 31)) != 0 {
                    labels[y * wu + x] = label;
                }
            }
        }
    }
    spread_labels(&mut labels, garbage);
    let mut vert = BinaryImage::new(w, h);
    let mut hor = BinaryImage::new(w, h);
    for y in 0..hu {
        for x in 0..wu {
            match labels[y * wu + x] {
                1 => vert.set(x as u32, y as u32, true),
                2 => hor.set(x as u32, y as u32, true),
                _ => {}
            }
        }
    }
    let mut unconnected = garbage.clone();
    unconnected.subtract_assign(&hor);
    unconnected.subtract_assign(&vert);
    hor.or_assign(&unconnected);
    vert.or_assign(&unconnected);
    (hor, vert)
}

/// Takes out of `shadows` what is not a shadow along the page edges but, say, a black table
/// header with white letters (`filterShadows`).
fn filter_shadows(shadows: &mut BinaryImage) {
    let (w, h) = shadows.size();
    let mut borders = BinaryImage::filled(w, h, BWColor::Black);
    if w > 2 && h > 2 {
        borders.fill_rect(Rect::new(1, 1, w as i32 - 2, h as i32 - 2), BWColor::White);
    }
    // Shadows that touch the borders are genuine.
    let touching = seed_fill(&borders, shadows, Connectivity::Conn8);
    shadows.xor_assign(&touching);
    if shadows.count_black() != 0 {
        let inv = shadows.inverted();
        // The shadows and the holes in them.
        let mut mask = seed_fill(&borders, &inv, Connectivity::Conn8);
        mask.invert();
        mask.or_assign(shadows);
        let text = estimate_text_mask(&inv, &mask);
        let text = seed_fill(&text, shadows, Connectivity::Conn8);
        shadows.xor_assign(&text);
    }
    shadows.or_assign(&touching);
    // An addition of this port: white text on a black band that bleeds off the page (a heading)
    // is content, though the band touches the borders.
    for r in white_text_lines(shadows) {
        shadows.fill_rect(r, BWColor::White);
    }
}

/// The index tabs of the page `bw` (at 150 DPI): black blocks with a white number or letter in them, printed at an
/// edge of the paper. An addition of this port: a tab that bleeds off the page would be taken for
/// a shadow, and one far from the text for garbage.
pub(super) fn printed_tabs(bw: &BinaryImage) -> Vec<Rect> {
    // Of 5 to 30 mm, up to 12 mm from the edge.
    const MIN_SIDE: i32 = 30;
    const MAX_SIDE: i32 = 177;
    const MAX_AWAY: i32 = 71;
    // This near two edges, 2 mm, it is in a corner.
    const CORNER: i32 = 12;
    /// A white letter is at least this tall, and wide.
    const MIN_LETTER: (i32, i32) = (10, 3);
    let (w, h) = (bw.width() as i32, bw.height() as i32);
    // Without the white specks of worn ink, which would join a number to the paper, and without
    // the lines and the letters around the tabs, which may touch them.
    let bw = &close_brick(bw, (3, 3), BWColor::White);
    let solid = open_brick(bw, (9, 9), BWColor::White);
    let (_, blobs) = find_components(&solid, Connectivity::Conn8);
    let is_tab = |r: &Rect| {
        let sides = MIN_SIDE..=MAX_SIDE;
        if !sides.contains(&r.w) || !sides.contains(&r.h) {
            return false;
        }
        // At one edge, not in a corner, where the paper is often folded or torn.
        let away = [r.x, w - r.right(), r.y, h - r.bottom()];
        if away.iter().all(|&d| d > MAX_AWAY) || away.iter().filter(|&&d| d <= CORNER).count() > 1 {
            return false;
        }
        // The white areas in the block that its sides do not reach.
        let block = bw.crop(*r);
        let mut frame = BinaryImage::filled(block.width(), block.height(), BWColor::Black);
        frame.fill_rect(Rect::new(1, 1, r.w - 2, r.h - 2), BWColor::White);
        let outside = seed_fill(&frame, &block.inverted(), Connectivity::Conn4);
        let mut whole = outside.inverted();
        let area = r.area() as f64;
        if (whole.count_black() as f64) < 0.9 * area {
            return false;
        }
        whole.subtract_assign(&block);
        let (_, white) = find_components(&whole, Connectivity::Conn4);
        let letters: u64 = white
            .iter()
            .filter(|c| {
                let (short, long) = (c.rect.w.min(c.rect.h), c.rect.w.max(c.rect.h));
                long >= MIN_LETTER.0 && short >= MIN_LETTER.1
            })
            .map(|c| u64::from(c.pixels))
            .sum();
        let specks = whole.count_black() - letters;
        (0.02 * area..=0.6 * area).contains(&(letters as f64)) && specks <= letters / 2
    };
    let tabs: Vec<Rect> = blobs.iter().map(|c| c.rect).filter(is_tab).collect();
    for r in &tabs {
        log::debug!("index tab at {r:?} of {w} x {h}");
    }
    tabs
}

/// Lines of white letters in the black areas of `shadows`: rows of holes of the size of
/// letters, wider than tall. Returns their boxes with a margin of half their height.
fn white_text_lines(shadows: &BinaryImage) -> Vec<Rect> {
    // At 150 DPI: letters from about 1 to 20 mm tall.
    const MIN_H: i32 = 6;
    const MAX_H: i32 = 120;
    const MIN_LETTERS: usize = 4;
    let (w, h) = shadows.size();
    if shadows.count_black() == 0 || w < 3 || h < 3 {
        return Vec::new();
    }
    let mut frame = BinaryImage::filled(w, h, BWColor::Black);
    frame.fill_rect(Rect::new(1, 1, w as i32 - 2, h as i32 - 2), BWColor::White);
    // The white areas that the borders do not reach are the holes of the black ones.
    let mut holes = seed_fill(&frame, &shadows.inverted(), Connectivity::Conn4);
    holes.or_assign(shadows);
    holes.invert();
    let (_, comps) = find_components(&holes, Connectivity::Conn8);
    let mut letters = BinaryImage::new(w, h);
    let mut boxes = Vec::new();
    for c in comps {
        let r = c.rect;
        if (MIN_H..=MAX_H).contains(&r.h) && r.w <= 2 * MAX_H && c.pixels >= 8 {
            letters.fill_rect(r, BWColor::Black);
            boxes.push(r);
        }
    }
    if boxes.len() < MIN_LETTERS {
        return Vec::new();
    }
    // Letters of a line, joined.
    let joined = dilate_brick(&letters, (31, 1), BWColor::White);
    let (map, lines) = find_components(&joined, Connectivity::Conn8);
    let mut counts = vec![0usize; lines.len() + 1];
    for b in &boxes {
        let label = map.label(b.x as u32, b.y as u32) as usize;
        counts[label] += 1;
    }
    lines
        .iter()
        .filter(|l| counts[l.label as usize] >= MIN_LETTERS && l.rect.w >= 3 * l.rect.h)
        .map(|l| {
            let m = l.rect.h / 2;
            Rect::new(
                l.rect.x - m,
                l.rect.y - m,
                l.rect.w + 2 * m,
                l.rect.h + 2 * m,
            )
            .intersect(&shadows.rect())
        })
        .collect()
}

/// The lines of text of the blocks of `blocks` (`estimateTextMask`): rows with a fill factor
/// of text, and with enough peaks of the distance to ink (ultimate eroded points), which a
/// straight line has not.
fn estimate_text_mask(content: &BinaryImage, blocks: &BinaryImage) -> BinaryImage {
    let ueps = Sedm::new(content, DistType::ToBlack, Borders::NONE).find_peaks();
    let mut text = BinaryImage::new(content.width(), content.height());
    const MIN_TEXT_HEIGHT: i32 = 6;
    let (map, comps) = find_components(blocks, Connectivity::Conn4);
    let w = blocks.width() as usize;
    for cc in comps {
        let r = cc.rect;
        // The block, and the content in it.
        let mut cc_img = BinaryImage::new(r.w as u32, r.h as u32);
        let mut content_img = BinaryImage::new(r.w as u32, r.h as u32);
        for y in 0..r.h {
            let line = content.line((r.y + y) as u32);
            for x in 0..r.w {
                let (ax, ay) = ((r.x + x) as usize, (r.y + y) as usize);
                if map.labels[ay * w + ax] == cc.label {
                    cc_img.set(x as u32, y as u32, true);
                    if line[ax >> 5] & ((1u32 << 31) >> (ax & 31)) != 0 {
                        content_img.set(x as u32, y as u32, true);
                    }
                }
            }
        }
        let hist: Vec<i32> = content_img.row_counts().iter().map(|&c| c as i32).collect();
        let block_hist: Vec<i32> = cc_img.row_counts().iter().map(|&c| c as i32).collect();
        let n = hist.len() as i32;

        // Split into text lines.
        let mut ranges = Vec::new();
        let mut splittable = vec![(0i32, n - 1)];
        while let Some((first, last)) = splittable.pop() {
            if last - first < MIN_TEXT_HEIGHT - 1 {
                continue;
            }
            let len = (last - first + 1) as usize;
            let mut max_forward = vec![0; len];
            let mut max_backward = vec![0; len];
            let mut prev = hist[first as usize];
            for i in 0..len {
                prev = prev.max(hist[first as usize + i]);
                max_forward[i] = prev;
            }
            prev = hist[last as usize];
            for i in 0..len {
                prev = prev.max(hist[last as usize - i]);
                max_backward[i] = prev;
            }
            let mut best: Option<(i32, i32)> = None;
            for p in first + 1..last {
                let peak1 = max_forward[(p - (first + 1)) as usize];
                let peak2 = max_backward[((last - 1) - p) as usize];
                let v = hist[p as usize];
                if v as f64 * 3.5 > 0.5 * (peak1 + peak2) as f64 {
                    continue;
                }
                let (s1, s2) = (peak1 - v, peak2 - v);
                if s1 <= 0 || s2 <= 0 || s1.min(s2) * 20 < s1.max(s2) {
                    continue;
                }
                let magnitude = s1 + s2;
                if best.is_none_or(|(m, _)| magnitude > m) {
                    best = Some((magnitude, p));
                }
            }
            match best {
                Some((_, p)) => {
                    splittable.push((first, p - 1));
                    splittable.push((p + 1, last));
                }
                None => ranges.push((first, last)),
            }
        }

        for (first, last) in ranges {
            if last - first < MIN_TEXT_HEIGHT - 1 {
                continue;
            }
            let (mut weighted, mut total) = (0i64, 0i64);
            for i in first..=last {
                weighted += hist[i as usize] as i64 * i as i64;
                total += hist[i as usize] as i64;
            }
            if total == 0 {
                continue;
            }
            let (min_fill, max_fill) = (0.22, 0.65);
            let center = ((weighted + total / 2) / total) as i32;
            let mut top = center - MIN_TEXT_HEIGHT / 2;
            let mut bottom = top + MIN_TEXT_HEIGHT - 1;
            if top < first || bottom > last {
                continue;
            }
            let (mut black, mut all, mut max_width) = (0i64, 0i64, 0i32);
            for i in top..=bottom {
                black += hist[i as usize] as i64;
                all += block_hist[i as usize] as i64;
                max_width = max_width.max(block_hist[i as usize]);
            }
            if (black as f64) < all as f64 * min_fill || (black as f64) > all as f64 * max_fill {
                continue;
            }
            // Extend the line up and down.
            while (top > first || bottom < last) && ((center - top) - (bottom - center)).abs() <= 1
            {
                let new_top = if top > first { top - 1 } else { top };
                let new_bottom = if bottom < last { bottom + 1 } else { bottom };
                black += (hist[new_top as usize] + hist[new_bottom as usize]) as i64;
                all += (block_hist[new_top as usize] + block_hist[new_bottom as usize]) as i64;
                if (black as f64) < all as f64 * min_fill {
                    break;
                }
                max_width = max_width
                    .max(block_hist[new_top as usize])
                    .max(block_hist[new_bottom as usize]);
                top = new_top;
                bottom = new_bottom;
            }
            if black as f64 > all as f64 * max_fill {
                continue;
            }
            if (max_width as f64) < (bottom - top + 1) as f64 * 0.6 {
                continue;
            }
            let line_rect = Rect::new(r.x, r.y + top, r.w, bottom - top + 1);
            // Enough ultimate eroded points on the line.
            let needed = (0.4 * line_rect.w as f64 / line_rect.h as f64) as usize;
            if needed > 0 {
                let mut line_ueps = blocks.crop(line_rect);
                line_ueps.and_assign(&ueps.crop(line_rect));
                let (_, found) = find_components(&line_ueps, Connectivity::Conn4);
                if found.len() < needed {
                    continue;
                }
            }
            for y in top..=bottom {
                for x in 0..r.w {
                    if cc_img.get(x as u32, y as u32) {
                        text.set((r.x + x) as u32, (r.y + y) as u32, true);
                    }
                }
            }
        }
    }
    text
}

/// The ink of `gray150`, a deskewed page at 150 DPI, as the detection sees it; `outside`: the
/// color of what lies outside the page `outline150`.
pub fn binarize_page(gray150: &GrayImage, outline150: &[PointF], outside: BWColor) -> BinaryImage {
    let mut bw = binarize_wolf(gray150, (51, 51), 50, 254, 0.3, 0);
    fill_except(&mut bw, outside, outline150);
    bw
}

/// A column (row) belongs to a dark border when at least this fraction of it is dark.
const PAPER_DARK: f64 = 0.95;
/// A dark border ends after more than this many columns (rows) that are not dark.
const PAPER_GAP: usize = 10;
/// Narrower dark borders (pixels at 150 DPI, about 1 mm) are left out.
const PAPER_MIN_BORDER: usize = 6;
/// Wider dark borders, as a fraction of the page, are left out.
const PAPER_MAX_BORDER: f64 = 0.3;
/// A dark area along an edge is the background of a scanner, flat and close to black, when at most
/// this fraction of its pixels reaches half the threshold. In 107 bands of real scans, 90% of the
/// pixels of the backgrounds were below 0.24 of the threshold; those of what is printed dark (a
/// gray column or frame, the side of a cover) went up to 0.7 of it or more.
const MAX_LIGHT_IN_BACKGROUND: f64 = 0.1;

/// Whether `area` of `gray`, darker than `threshold` along an edge of the image, is the
/// background of the scanner rather than something printed on the page.
pub fn is_background(gray: &GrayImage, threshold: u8, area: Rect) -> bool {
    let level = threshold.div_ceil(2);
    let area = area.intersect(&Rect::of_size(gray.width(), gray.height()));
    let light: usize = (area.y..area.bottom())
        .map(|y| &gray.row(y as u32)[area.x as usize..area.right() as usize])
        .map(|row| row.iter().filter(|&&v| v >= level).count())
        .sum();
    let light = light as f64 / area.area().max(1) as f64;
    if light > MAX_LIGHT_IN_BACKGROUND {
        log::debug!("the dark area {area:?} is printed ({light:.2} of it light)");
    }
    light <= MAX_LIGHT_IN_BACKGROUND
}

/// The paper in `gray150` (a page at 150 DPI, dark outside the image), when there are dark
/// borders around it, such as the background of the scanner (`PageFinder::detectBorders`):
/// from each side, the columns or rows of which at least 95% is darker than `threshold`.
/// Borders narrower than 1 mm or wider than 30% of the page are left out, and so are those that
/// are printed on the page ([`is_background`]). `None` without such borders.
pub fn find_paper_box(gray150: &GrayImage, threshold: u8) -> Option<Rect> {
    let (w, h) = (gray150.width() as usize, gray150.height() as usize);
    if w < 3 * PAPER_GAP || h < 3 * PAPER_GAP {
        return None;
    }
    let dark = |counts: &[u32], len: usize, i: usize| counts[i] as f64 >= PAPER_DARK * len as f64;
    // The first column (row) of the paper, from one side.
    let edge = |counts: &[u32], len: usize, from_end: bool| -> usize {
        let n = counts.len();
        let mut paper = 0;
        let mut gap = 0;
        for i in 0..n {
            if dark(counts, len, if from_end { n - 1 - i } else { i }) {
                gap = 0;
                paper = i + 1;
            } else {
                gap += 1;
                if gap > PAPER_GAP {
                    break;
                }
            }
        }
        paper
    };
    // A border narrower than 1 mm is the shadow of the paper edge or of the cut; one wider
    // than 30% of the page more likely a dark picture or band printed on the paper.
    let border = |n: usize, len: usize| {
        if n < PAPER_MIN_BORDER || n as f64 > PAPER_MAX_BORDER * len as f64 {
            0
        } else {
            n
        }
    };
    // The borders whose pixels are darker than `level`: left, right, top, bottom.
    let borders = |level: u8| -> [usize; 4] {
        let mut cols = vec![0u32; w];
        let mut rows = vec![0u32; h];
        for (row, dark_in_row) in gray150.data().chunks_exact(w).zip(rows.iter_mut()) {
            for (&v, dark_in_col) in row.iter().zip(cols.iter_mut()) {
                if v < level {
                    *dark_in_col += 1;
                    *dark_in_row += 1;
                }
            }
        }
        [
            border(edge(&cols, h, false), w),
            border(edge(&cols, h, true), w),
            border(edge(&rows, w, false), h),
            border(edge(&rows, w, true), h),
        ]
    };
    let area = |side: usize, n: usize| match side {
        0 => Rect::new(0, 0, n as i32, h as i32),
        1 => Rect::new((w - n) as i32, 0, n as i32, h as i32),
        2 => Rect::new(0, 0, w as i32, n as i32),
        _ => Rect::new(0, (h - n) as i32, w as i32, n as i32),
    };
    // What is printed dark along an edge (a gray column, a frame) belongs to the paper: the
    // background is only what is black beside it, if anything is.
    let mut found = borders(threshold);
    let black = LazyCell::new(|| borders(threshold.div_ceil(2)));
    for (side, n) in found.iter_mut().enumerate() {
        if !is_background(gray150, threshold, area(side, *n)) {
            *n = black[side];
        }
    }
    let [l, r, t, b] = found;
    if l + r + t + b == 0 {
        return None;
    }
    Some(Rect::from_ltrb(
        l as i32,
        t as i32,
        (w - r) as i32,
        (h - b) as i32,
    ))
}

/// `paper` without the borders that `content` reaches into: what lies there is not the
/// background of the scanner. `None` when no border is left.
pub fn paper_around(paper: RectF, content: Option<RectF>, page: RectF) -> Option<RectF> {
    let Some(c) = content.filter(|c| !c.is_empty()) else {
        return Some(paper);
    };
    // Content boxes are found at 150 DPI: a pixel there.
    let eps = page.w.max(page.h) / 1000.0 + 1.0;
    let left = if c.x < paper.x - eps { page.x } else { paper.x };
    let top = if c.y < paper.y - eps { page.y } else { paper.y };
    let right = if c.right() > paper.right() + eps {
        page.right()
    } else {
        paper.right()
    };
    let bottom = if c.bottom() > paper.bottom() + eps {
        page.bottom()
    } else {
        paper.bottom()
    };
    let r = RectF::from_ltrb(left, top, right, bottom);
    (r != page).then_some(r)
}

/// Clears the black pixels connected (8-connectivity) to the edges of `img`.
pub fn remove_what_touches_the_edges(img: &mut BinaryImage) {
    let (w, h) = img.size();
    let mut frame = BinaryImage::filled(w, h, BWColor::Black);
    if w > 2 && h > 2 {
        frame.fill_rect(Rect::new(1, 1, w as i32 - 2, h as i32 - 2), BWColor::White);
    }
    let touching = seed_fill(&frame, img, Connectivity::Conn8);
    img.subtract_assign(&touching);
}

/// As [`ink_outside`], of the marks that are text only: for a content box that was set by hand, or
/// is a frame printed around the page, around which there is nothing to look for but text that it
/// cuts or leaves out. These are the marks that its sides go through, the letters right beside one
/// in it (their accents and dots too), and those of a line of letters outside it, across the page
/// or down it. Lone spots, holes, the edge of the paper and lines are left out.
pub fn text_outside(bw: &BinaryImage, content: Rect, skip: u32, depth: u32) -> [u32; 4] {
    // At 150 DPI: marks of up to 10 mm are letters, and those of 1 mm or more may be.
    const MAX: i32 = 60;
    const MIN: i32 = 6;
    /// The gaps between the letters of a word, and between a letter and its accent.
    const BESIDE: i32 = 12;
    const ABOVE: i32 = 8;
    /// This many letters in a row are a line of text, and so many one under the other.
    const ROW: usize = 4;
    const COLUMN: usize = 5;
    let (map, marks) = find_components(bw, Connectivity::Conn8);
    let grown = |by: i32| {
        Rect::new(
            content.x - by,
            content.y - by,
            content.w + 2 * by,
            content.h + 2 * by,
        )
    };
    let (edge, ring) = (grown(skip as i32), grown((skip + depth) as i32));
    let inner = grown(-3);
    let is_in = |r: &Rect, area: &Rect| r.intersect(area) == *r;
    let long = |r: &Rect| r.w.max(r.h);
    let letters: Vec<Rect> = marks
        .iter()
        .map(|c| c.rect)
        .filter(|r| (MIN..=MAX).contains(&long(r)) && is_in(r, &content))
        .collect();
    let out: Vec<Rect> = marks
        .iter()
        .map(|c| c.rect)
        // Letters that touch make longer marks, up to a word.
        .filter(|r| (MIN..=MAX).contains(&r.h) && (2..=4 * MAX).contains(&r.w) && !is_in(r, &edge))
        .collect();
    let mut lines = in_rows(out, BESIDE, ROW, 3);
    let out: Vec<Rect> = marks
        .iter()
        .map(|c| c.rect)
        .filter(|r| (8..=MAX).contains(&r.w) && r.h <= MAX && !is_in(r, &edge))
        .collect();
    lines.extend(in_columns(&out, BESIDE - 3, COLUMN));
    let mut text = BinaryImage::new(bw.width(), bw.height());
    for c in &marks {
        let r = c.rect;
        if is_in(&r, &edge) || r.intersect(&ring).is_empty() {
            continue;
        }
        let of_a_line = lines.contains(&r);
        let close = |dx: i32, dy: i32| {
            let area = Rect::new(r.x - dx, r.y - dy, r.w + 2 * dx, r.h + 2 * dy);
            letters.iter().any(|l| !l.intersect(&area).is_empty())
        };
        let by_a_letter = long(&r) <= MAX && (close(BESIDE, 0) || close(0, ABOVE));
        let solid = c.pixels as f64 >= 0.62 * r.area() as f64;
        let crossed = !r.intersect(&inner).is_empty() && !(solid && long(&r) <= MAX / 3);
        if !of_a_line && !by_a_letter && !crossed {
            continue;
        }
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                if map.label(x as u32, y as u32) == c.label {
                    text.set(x as u32, y as u32, true);
                }
            }
        }
    }
    ink_outside(&text, content, skip, depth)
}

/// The marks that are in a column of `least` or more, each up to `gap` pixels from the next, one
/// under the other and of about the same width, as the letters of a line down the page are.
pub(super) fn in_columns(marks: &[Rect], gap: i32, least: usize) -> Vec<Rect> {
    let turned = |r: &Rect| Rect::new(r.y, r.x, r.h, r.w);
    let found = in_rows(marks.iter().map(turned).collect(), gap, least, 2);
    found.iter().map(turned).collect()
}

/// The marks that are in a row of `least` or more, each up to `gap` pixels from the next, side by
/// side and at most `times` as high as the next, as the letters of a line are.
fn in_rows(mut marks: Vec<Rect>, gap: i32, least: usize, times: i32) -> HashSet<Rect> {
    marks.sort_by_key(|r| (r.x, r.y));
    // The row each mark is in, by its first mark.
    let mut row: Vec<usize> = (0..marks.len()).collect();
    fn first(row: &mut [usize], mut i: usize) -> usize {
        while row[i] != i {
            row[i] = row[row[i]];
            i = row[i];
        }
        i
    }
    for (i, a) in marks.iter().enumerate() {
        for (j, b) in marks.iter().enumerate().skip(i + 1) {
            if b.x > a.right() + gap {
                break;
            }
            let (low, high) = (a.h.min(b.h), a.h.max(b.h));
            let shared = a.bottom().min(b.bottom()) - a.y.max(b.y);
            if 2 * shared >= low && high <= times * low {
                let (p, q) = (first(&mut row, i), first(&mut row, j));
                row[p.max(q)] = p.min(q);
            }
        }
    }
    let firsts: Vec<usize> = (0..marks.len()).map(|i| first(&mut row, i)).collect();
    let mut sizes = vec![0; marks.len()];
    for &f in &firsts {
        sizes[f] += 1;
    }
    let in_row = marks
        .iter()
        .zip(&firsts)
        .filter(|(_, f)| sizes[**f] >= least);
    in_row.map(|(r, _)| *r).collect()
}

/// For each side of `content` (left, top, right, bottom), the number of pixels along it that
/// have black pixels of `bw` outside it, at a distance from `skip` to `skip + depth` pixels.
pub fn ink_outside(bw: &BinaryImage, content: Rect, skip: u32, depth: u32) -> [u32; 4] {
    let (w, h) = (bw.width() as i32, bw.height() as i32);
    let c = content.intersect(&Rect::of_size(w as u32, h as u32));
    if c.is_empty() || depth == 0 {
        return [0; 4];
    }
    let (skip, depth) = (skip as i32, depth as i32);
    let black = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < h && bw.get(x as u32, y as u32);
    // The band outside one side: positions along the side, and distances out of it.
    let count = |along: std::ops::Range<i32>, at: &dyn Fn(i32, i32) -> (i32, i32)| {
        along
            .filter(|&t| {
                (skip..skip + depth).any(|d| {
                    let (x, y) = at(t, d);
                    black(x, y)
                })
            })
            .count() as u32
    };
    let (l, t, r, b) = (c.x, c.y, c.right(), c.bottom());
    [
        count(t..b, &|y, d| (l - 1 - d, y)),
        count(l..r, &|x, d| (x, t - 1 - d)),
        count(t..b, &|y, d| (r + d, y)),
        count(l..r, &|x, d| (x, b + d)),
    ]
}

/// Clears black pixels connected (4-connectivity) to the image border, up to a distance of a
/// quarter of the smaller dimension (`inPlaceRemoveAreasTouchingBorders`).
fn remove_areas_touching_borders(img: &mut BinaryImage) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let max_dist = (w.min(h) / 4).min(u16::MAX as usize) as u16;
    if max_dist < 2 {
        return;
    }
    // 0: not reached; otherwise the remaining spread distance.
    let mut dist = vec![0u16; w * h];
    let mut queue = VecDeque::new();
    {
        let mut seed = |x: usize, y: usize| {
            let i = y * w + x;
            if dist[i] == 0 && img.get(x as u32, y as u32) {
                dist[i] = max_dist;
                queue.push_back(i);
            }
        };
        for x in 0..w {
            seed(x, 0);
            seed(x, h - 1);
        }
        for y in 0..h {
            seed(0, y);
            seed(w - 1, y);
        }
    }
    while let Some(i) = queue.pop_front() {
        let nd = dist[i] - 1;
        if nd == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let mut visit = |j: usize, jx: usize, jy: usize| {
            if nd > dist[j] && img.get(jx as u32, jy as u32) {
                dist[j] = nd;
                queue.push_back(j);
            }
        };
        if y > 0 {
            visit(i - w, x, y - 1);
        }
        if x > 0 {
            visit(i - 1, x - 1, y);
        }
        if x + 1 < w {
            visit(i + 1, x + 1, y);
        }
        if y + 1 < h {
            visit(i + w, x, y + 1);
        }
    }
    for y in 0..h {
        let line = img.line_mut(y as u32);
        for x in 0..w {
            if dist[y * w + x] != 0 {
                line[x >> 5] &= !((1u32 << 31) >> (x & 31));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content_of(g: &GrayImage, outline: &[PointF], level: DespeckleLevel) -> Option<Rect> {
        find_content_box(g, outline, outline, level).content
    }

    #[test]
    fn finds_text_and_ignores_border_shadow() {
        let (w, h) = (1200u32, 1700u32);
        let mut g = GrayImage::filled(w, h, 230);
        // Scanner shadow along the left edge.
        for y in 0..h {
            for x in 0..40 {
                g.set(x, y, 30);
            }
        }
        // Text block.
        for line in 0..20 {
            let y0 = 300 + line * 50;
            for y in y0..y0 + 20 {
                let mut x = 200;
                while x + 18 < 1000 {
                    for xx in x..x + 18 {
                        g.set(xx, y, 20);
                    }
                    x += 26;
                }
            }
        }
        // A speck far from the text.
        g.set(1100, 100, 0);
        let outline = [
            PointF::new(0.0, 0.0),
            PointF::new(w as f64, 0.0),
            PointF::new(w as f64, h as f64),
            PointF::new(0.0, h as f64),
        ];
        let r = content_of(&g, &outline, DespeckleLevel::Normal).expect("content");
        assert!((r.x - 200).abs() <= 2 && (r.y - 300).abs() <= 2, "{r:?}");
        assert!(
            (r.right() - 998).abs() <= 4 && (r.bottom() - 1270).abs() <= 2,
            "{r:?}"
        );
    }

    #[test]
    fn paper_box_between_dark_borders() {
        let mut g = GrayImage::filled(400, 600, 10);
        for y in 40..560 {
            for x in 30..380 {
                g.set(x, y, 230);
            }
        }
        // Text on the paper is not a border.
        for y in 100..110 {
            for x in 30..380 {
                g.set(x, y, 0);
            }
        }
        assert_eq!(
            find_paper_box(&g, 128),
            Some(Rect::from_ltrb(30, 40, 380, 560))
        );
        assert_eq!(find_paper_box(&GrayImage::filled(400, 600, 230), 128), None);
        // A border under 1 mm is left out, and so is one over 30% of the page.
        let mut g = GrayImage::filled(400, 600, 230);
        for y in 0..600 {
            for x in (0..4).chain(250..400) {
                g.set(x, y, 10);
            }
        }
        assert_eq!(find_paper_box(&g, 128), None);
        // A dark cover with a lighter panel in the middle: its printed dark sides are not
        // borders.
        let mut g = GrayImage::filled(400, 600, 20);
        for y in 0..600 {
            for x in 0..400 {
                if (110..290).contains(&x) && (100..250).contains(&y) {
                    g.set(x, y, 200);
                } else if (x + y) % 3 == 0 {
                    g.set(x, y, 80);
                }
            }
        }
        assert_eq!(find_paper_box(&g, 128), None);
        // A gray frame printed around a light page, on the black background of the scanner at the
        // bottom.
        let mut g = GrayImage::filled(400, 600, 100);
        for y in 0..600 {
            for x in 0..400 {
                if y >= 560 {
                    g.set(x, y, 10);
                } else if (30..370).contains(&x) && (40..500).contains(&y) {
                    g.set(x, y, 230);
                }
            }
        }
        assert_eq!(
            find_paper_box(&g, 128),
            Some(Rect::from_ltrb(0, 0, 400, 560))
        );
        // A dark cover on a flat dark background has its paper.
        let mut g = GrayImage::filled(400, 600, 5);
        for y in 30..570 {
            for x in 40..360 {
                let light = (x / 20 + y / 20) % 3 == 0;
                g.set(x, y, if light { 220 } else { 60 });
            }
        }
        assert_eq!(
            find_paper_box(&g, 128),
            Some(Rect::from_ltrb(40, 30, 360, 570))
        );
    }

    #[test]
    fn the_paper_does_not_cut_the_content() {
        let page = RectF::new(0.0, 0.0, 1000.0, 1500.0);
        let paper = RectF::new(50.0, 300.0, 900.0, 1150.0);
        let inside = RectF::new(100.0, 400.0, 700.0, 900.0);
        assert_eq!(paper_around(paper, Some(inside), page), Some(paper));
        // Content above the "paper": that dark band was printed.
        let tall = RectF::new(100.0, 100.0, 700.0, 1200.0);
        assert_eq!(
            paper_around(paper, Some(tall), page),
            Some(RectF::new(50.0, 0.0, 900.0, 1450.0))
        );
        let all = RectF::new(0.0, 0.0, 1000.0, 1500.0);
        assert_eq!(paper_around(paper, Some(all), page), None);
    }

    #[test]
    fn ink_outside_counts_each_side() {
        let mut bw = BinaryImage::new(100, 100);
        let content = Rect::new(20, 20, 60, 60);
        // A stroke crossing the bottom edge, 3 pixels wide, and a speck far above the top.
        for y in 70..90 {
            for x in 40..43 {
                bw.set(x, y, true);
            }
        }
        bw.set(50, 2, true);
        assert_eq!(ink_outside(&bw, content, 0, 5), [0, 0, 0, 3]);
        // Ink just beyond the edge is skipped.
        assert_eq!(ink_outside(&bw, content, 11, 5), [0, 0, 0, 0]);
        assert_eq!(ink_outside(&bw, content, 0, 20), [0, 1, 0, 3]);
    }

    #[test]
    fn blank_page_has_no_content() {
        let g = GrayImage::filled(600, 800, 225);
        let outline = [
            PointF::new(0.0, 0.0),
            PointF::new(600.0, 0.0),
            PointF::new(600.0, 800.0),
            PointF::new(0.0, 800.0),
        ];
        assert_eq!(content_of(&g, &outline, DespeckleLevel::Normal), None);
    }

    fn outline_of(g: &GrayImage) -> [PointF; 4] {
        let (w, h) = (g.width() as f64, g.height() as f64);
        [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)].map(|(x, y)| PointF::new(x, y))
    }

    fn block(g: &mut GrayImage, r: Rect, v: u8) {
        for y in r.y..r.bottom() {
            for x in r.x..r.right() {
                g.set(x as u32, y as u32, v);
            }
        }
    }

    /// Lines of words in a page of 1200 x 1700 pixels, from (200, 300) to (998, 1270).
    fn text_page() -> GrayImage {
        let mut g = GrayImage::filled(1200, 1700, 230);
        for line in 0..20 {
            for x in (200..982).step_by(26) {
                block(&mut g, Rect::new(x, 300 + line * 50, 18, 20), 20);
            }
        }
        g
    }

    /// A black block with a white number at the edge of the paper is of the content, and one
    /// without a number is not.
    #[test]
    fn index_tabs_are_content() {
        let mut g = text_page();
        block(&mut g, Rect::new(1120, 500, 80, 90), 15);
        let shadow = content_of(&g, &outline_of(&g), DespeckleLevel::Normal).unwrap();
        assert!((shadow.right() - 998).abs() <= 4, "{shadow:?}");
        // A "2": two strokes and a line.
        for r in [
            Rect::new(1145, 520, 22, 6),
            Rect::new(1161, 526, 6, 20),
            Rect::new(1145, 546, 22, 6),
        ] {
            block(&mut g, r, 235);
        }
        let tab = content_of(&g, &outline_of(&g), DespeckleLevel::Normal).unwrap();
        assert!((tab.right() - 1200).abs() <= 2, "{tab:?}");
        assert!((tab.x - 200).abs() <= 2, "{tab:?}");
    }

    /// Dust is not the content of a blank page; a page number is.
    #[test]
    fn a_page_with_specks_only_is_blank() {
        let mut g = GrayImage::filled(1200, 1700, 230);
        for (x, y) in [(400, 500), (700, 900), (820, 1200)] {
            block(&mut g, Rect::new(x, y, 5, 5), 20);
        }
        block(&mut g, Rect::new(600, 300, 2, 60), 20);
        let found = content_of(&g, &outline_of(&g), DespeckleLevel::Cautious);
        assert_eq!(found, None);
        block(&mut g, Rect::new(600, 1600, 8, 14), 20);
        let found = content_of(&g, &outline_of(&g), DespeckleLevel::Cautious);
        assert!(found.is_some());
    }

    /// What holes and the wire of a spiral leave on a blank page is not its content: solid spots,
    /// larger than a page number, and marks at the edge. A word is.
    #[test]
    fn spots_of_holes_are_not_content() {
        let mut g = GrayImage::filled(1200, 1700, 230);
        for (cx, cy) in [(60i32, 420i32), (62, 900), (58, 1350), (300, 700)] {
            for y in -9i32..=9 {
                for x in -9i32..=9 {
                    if x * x + y * y <= 81 {
                        block(&mut g, Rect::new(cx + x, cy + y, 1, 1), 40);
                    }
                }
            }
        }
        // A hook at the edge, not solid, and what is left of a hole at the foot of the page.
        block(&mut g, Rect::new(20, 1100, 4, 30), 40);
        block(&mut g, Rect::new(20, 1126, 22, 4), 40);
        block(&mut g, Rect::new(52, 1600, 15, 25), 40);
        let found = content_of(&g, &outline_of(&g), DespeckleLevel::Cautious);
        assert_eq!(found, None);
        for i in 0..5 {
            block(&mut g, Rect::new(500 + i * 20, 800, 12, 16), 30);
        }
        let found = content_of(&g, &outline_of(&g), DespeckleLevel::Cautious);
        assert!(found.is_some());
    }

    /// The dirt at the edge of the paper is left out where the text is looked for between lines.
    #[test]
    fn text_is_looked_for_between_lines() {
        let mut g = text_page();
        for y in (330..1250).step_by(44) {
            block(&mut g, Rect::new(8, y, 14, 30), 30);
        }
        let outline = outline_of(&g);
        let between = [(60.0, 0.0), (1200.0, 0.0), (1200.0, 1700.0), (60.0, 1700.0)]
            .map(|(x, y)| PointF::new(x, y));
        let found = find_content_box(&g, &outline, &between, DespeckleLevel::Normal);
        let r = found.content.expect("content");
        assert!((r.x - 200).abs() <= 3 && (r.y - 300).abs() <= 3, "{r:?}");
        assert!(
            (r.right() - 998).abs() <= 4 && (r.bottom() - 1270).abs() <= 4,
            "{r:?}"
        );
    }

    /// Around a box set by hand, letters that it cuts or leaves beside others count; holes, specks
    /// and lines beside it do not.
    #[test]
    fn text_outside_is_what_the_box_cuts() {
        let content = Rect::new(100, 100, 400, 600);
        let mut g = GrayImage::filled(600, 800, 255);
        for i in 0..12 {
            block(&mut g, Rect::new(120 + i * 20, 300, 12, 16), 0);
        }
        let outside = |g: &GrayImage| text_outside(&BinaryImage::from_gray(g, 128), content, 2, 30);
        assert_eq!(outside(&g), [0; 4]);
        // A hole at the left, a speck above, a rule at the right, a hole on the lower side.
        block(&mut g, Rect::new(72, 400, 18, 18), 0);
        block(&mut g, Rect::new(300, 84, 5, 5), 0);
        block(&mut g, Rect::new(522, 120, 3, 500), 0);
        block(&mut g, Rect::new(300, 692, 17, 17), 0);
        assert_eq!(outside(&g), [0; 4]);
        // A line of letters under the box, and fewer marks that are none.
        let mut line = g.clone();
        for i in 0..5 {
            block(&mut line, Rect::new(250 + i * 20, 712, 12, 16), 0);
        }
        assert_eq!(outside(&line), [0, 0, 0, 60]);
        let mut dirt = g.clone();
        for i in 0..3 {
            block(&mut dirt, Rect::new(250 + i * 20, 712, 12, 16), 0);
            block(&mut dirt, Rect::new(400 + i * 40, 712, 12, 16), 0);
        }
        assert_eq!(outside(&dirt), [0; 4]);
        // Letters one under the other beside it.
        let mut column = g.clone();
        for i in 0..6 {
            block(&mut column, Rect::new(505, 200 + i * 20, 14, 14), 0);
        }
        assert_eq!(outside(&column), [0, 0, 84, 0]);
        // The last letters of a line, outside.
        let mut cut = g.clone();
        for i in 0..5 {
            block(&mut cut, Rect::new(420 + i * 20, 500, 12, 16), 0);
        }
        assert_eq!(outside(&cut), [0, 0, 16, 0]);
        // A tall letter cut by the lower side.
        block(&mut g, Rect::new(200, 680, 4, 40), 0);
        block(&mut g, Rect::new(200, 716, 24, 4), 0);
        assert_eq!(outside(&g), [0, 0, 0, 24]);
    }

    /// Slots over a light background, too pale to be ink but for a speck here and there, are found
    /// in the gray page, and do not make the box larger.
    #[test]
    fn pale_slots_are_not_content() {
        // At 150 DPI: slots of 48 x 17 pixels every 96, 35 pixels from the right edge.
        let mut g = GrayImage::filled(900, 1260, 252);
        for line in 0..20 {
            for x in (120..760).step_by(26) {
                block(&mut g, Rect::new(x, 150 + line * 40, 18, 16), 20);
            }
        }
        for i in 0..13 {
            let y = 15 + i * 96;
            block(&mut g, Rect::new(848, y, 17, 48), 247);
            block(&mut g, Rect::new(848, y, 17, 4), 205);
            block(&mut g, Rect::new(848, y + 44, 17, 4), 205);
        }
        for y in [16, 60, 400, 1168] {
            block(&mut g, Rect::new(850, y, 12, 3), 90);
        }
        let page = page_without_holes(&g, &outline_of(&g));
        assert_eq!(page.count_black_in(Rect::new(800, 0, 100, 1260)), 0);
        let found = content_of(&g, &outline_of(&g), DespeckleLevel::Cautious).unwrap();
        assert!(found.right() < 790 && found.y > 140, "{found:?}");
    }
}

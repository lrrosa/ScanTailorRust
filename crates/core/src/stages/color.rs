//! Which color mode suits a page: black and white, grayscale, mixed (text with pictures) or
//! color. A port of the detector of ScanTailor Spectre (`LeptonicaDetector`), with the parts of
//! Leptonica it uses (`pixColorFraction`, `pixBackgroundNormSimple`) written here.
//!
//! The page is looked at in its content box, reduced to about 1200 pixels on its long side
//! ([`analysis_scale`]):
//!
//! - It is in color when more than 3% of the pixels that are neither near black nor near white
//!   have channels 50 or more apart. When the paper itself is tinted (yellowed, cream), the
//!   page is white-balanced against it and looked at again: only colors that survive count.
//! - Otherwise its gray is looked at with the background evened out (the paper at 200). A
//!   document, mostly paper with few midtones, is black and white; with areas of continuous
//!   tone (photographs, halftones), found in 81 overlapping tiles, it is mixed; a page whose
//!   tones are spread over it, or that is not a document, is grayscale.
//! - Unlike Spectre, the pictures of a document are looked for in a second way too, which
//!   finds the halftone photographs of magazines and manuals that the tiles miss: areas where
//!   no pixel within about a millimeter is as light as paper, mostly in midtones, unlike text
//!   (thin strokes) and bold titles or banners (black).

use std::collections::VecDeque;

use scantailor_imageproc::conncomp::{Component, find_components};
use scantailor_imageproc::gauss::gauss_blur;
use scantailor_imageproc::morphology::{erode_gray, open_brick};
use scantailor_imageproc::{BWColor, BinaryImage, Connectivity, GrayImage, Rect, RgbImage};
use serde::Serialize;

/// The colors of a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PageColors {
    BlackAndWhite,
    Grayscale,
    /// Text with pictures (in gray).
    Mixed,
    Color,
}

/// What the colors of a page were found from.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct ColorEvidence {
    /// The part of the pixels looked at (neither near black nor near white) that are colored.
    pub color_fraction: f32,
    /// The parts of the gray page, its background evened out, that are dark (up to 79),
    /// midtones (80 to 129) and light.
    pub dark: f32,
    pub midtone: f32,
    pub light: f32,
    /// The tiles of continuous tone, of 81.
    pub tone_tiles: u32,
    /// The part of the page they cover.
    pub tone_coverage: f32,
    /// The tiles of the largest area of continuous tone, and the part of the page it covers.
    pub largest_region_tiles: u32,
    pub largest_region_coverage: f32,
    /// The areas of continuous tone, pixels of the image looked at.
    pub regions: Vec<Rect>,
    /// The part of the page covered by pictures ([`picture_area`]).
    pub picture_area: f32,
    /// The paper was tinted, and the page was looked at again white-balanced.
    pub tinted_paper: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ColorDetection {
    pub colors: PageColors,
    pub evidence: ColorEvidence,
}

/// The longest side of the image looked at, pixels, and its shortest side at least.
const LONG_SIDE: f64 = 1200.0;
const SHORT_SIDE: f64 = 300.0;

/// The scale of the image to look at for a page content of `w x h` pixels: its long side at
/// about 1200 pixels, its short side at 300 at least; never enlarged.
pub fn analysis_scale(w: u32, h: u32) -> f64 {
    let (long, short) = (w.max(h) as f64, w.min(h) as f64);
    if long <= LONG_SIDE || short <= 0.0 {
        return 1.0;
    }
    (LONG_SIDE / long).max(SHORT_SIDE / short).min(1.0)
}

/// The colors of a page, from its image `rgb` (`None` for a gray scan) and its gray `gray`, of
/// the same size, at about [`analysis_scale`].
pub fn detect(rgb: Option<&RgbImage>, gray: &GrayImage) -> ColorDetection {
    let first = detect_once(rgb, gray);
    let Some(rgb) = rgb.filter(|_| first.colors == PageColors::Color) else {
        return first;
    };
    let Some(paper) = paper_color(rgb).filter(|p| has_cast(*p)) else {
        return first;
    };
    // The paper is tinted: what is left of the color once it is white-balanced.
    let balanced = white_balance(rgb, paper);
    let mut again = detect_once(Some(&balanced), &balanced.to_gray());
    if again.colors == PageColors::Color && color_fraction(&balanced) < 0.20 {
        // A little color left may be a tint that varies with the brightness of the paper
        // (shadows, a scanner's gradient): neutralize the colors of the paper's hue only.
        let neutral = neutralize_cast(rgb, paper);
        again = detect_once(Some(&neutral), &neutral.to_gray());
    }
    again.evidence.tinted_paper = true;
    again
}

fn detect_once(rgb: Option<&RgbImage>, gray: &GrayImage) -> ColorDetection {
    let mut e = ColorEvidence {
        color_fraction: rgb.map_or(0.0, color_fraction),
        ..Default::default()
    };
    let normalized = normalize_background(gray);
    tone_evidence(&normalized, &mut e);
    e.picture_area = picture_area(gray);
    ColorDetection {
        colors: classify(&e),
        evidence: e,
    }
}

/// Below this part of colored pixels a page is gray.
const COLOR_FRACTION: f32 = 0.03;
/// From this part of the page covered by pictures a document is mixed.
const PICTURE_AREA: f32 = 0.03;

fn classify(e: &ColorEvidence) -> PageColors {
    if e.color_fraction >= COLOR_FRACTION {
        return PageColors::Color;
    }
    let ink_and_paper = e.dark > 0.10 && e.light > 0.30;
    let document = e.midtone < 0.45 && (ink_and_paper || e.light > 0.70);
    let spread_tones = e.midtone >= 0.10
        || e.tone_coverage >= 0.70
        || e.largest_region_coverage >= 0.70
        || e.tone_tiles >= 45;
    if !document || spread_tones {
        return PageColors::Grayscale;
    }
    let tone_region = e.largest_region_tiles >= 2
        && (e.dark >= 0.08 || e.largest_region_tiles >= 3)
        && e.largest_region_coverage >= 0.06;
    if tone_region || e.picture_area >= PICTURE_AREA {
        return PageColors::Mixed;
    }
    PageColors::BlackAndWhite
}

/// `pixColorFraction(pix, 10, 240, 50, 4)`: of every 4th pixel of every 4th row that is
/// neither near black nor near white, the part whose channels are 50 or more apart.
fn color_fraction(rgb: &RgbImage) -> f32 {
    let h = rgb.height();
    let (mut looked, mut colored) = (0u32, 0u32);
    for y in (0..h).step_by(4) {
        for p in rgb.row(y).as_chunks::<3>().0.iter().step_by(4) {
            let (lo, hi) = (p[0].min(p[1]).min(p[2]), p[0].max(p[1]).max(p[2]));
            if lo > 240 || hi < 10 {
                continue;
            }
            looked += 1;
            if hi - lo >= 50 {
                colored += 1;
            }
        }
    }
    if looked == 0 {
        0.0
    } else {
        colored as f32 / looked as f32
    }
}

/// The color of the paper: the median of the brightest quarter of the pixels that are light
/// enough to be paper; `None` when too few are, or when it is too dark to be paper.
fn paper_color(rgb: &RgbImage) -> Option<[u8; 3]> {
    let (w, h) = rgb.size();
    if w < 16 || h < 16 {
        return None;
    }
    let step = ((w as f64 * h as f64 / 32768.0).sqrt() as u32).max(1) as usize;
    let mut samples: Vec<([u8; 3], u32)> = (0..h)
        .step_by(step)
        .flat_map(|y| rgb.row(y).as_chunks::<3>().0.iter().step_by(step))
        .map(|p| (*p, (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3))
        .filter(|(_, b)| *b >= 96)
        .collect();
    if samples.len() < 64 {
        return None;
    }
    let keep = (samples.len() / 4).max(32);
    samples.select_nth_unstable_by(keep - 1, |a, b| b.1.cmp(&a.1));
    samples.truncate(keep);
    let median = |c: usize| {
        let mut v: Vec<u8> = samples.iter().map(|s| s.0[c]).collect();
        v.sort_unstable();
        v[v.len() / 2]
    };
    let paper = [median(0), median(1), median(2)];
    let brightness = paper.iter().map(|&c| c as u32).sum::<u32>() / 3;
    (brightness >= 120).then_some(paper)
}

/// Whether the paper is tinted: a channel 5 or more away from the gray of the three.
fn has_cast(paper: [u8; 3]) -> bool {
    let avg = paper.iter().map(|&c| c as i32).sum::<i32>() / 3;
    paper.iter().any(|&c| (c as i32 - avg).abs() >= 5)
}

/// Every channel multiplied so that the paper comes out a near-white gray.
fn white_balance(rgb: &RgbImage, paper: [u8; 3]) -> RgbImage {
    let gain = paper.map(|c| (245.0 / c.max(1) as f32).clamp(0.2, 6.0));
    let data = rgb
        .data()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|p| std::array::from_fn::<u8, 3, _>(|c| (p[c] as f32 * gain[c]).min(255.0) as u8))
        .collect();
    RgbImage::from_raw(rgb.width(), rgb.height(), data)
}

/// The pixels whose color has the hue of the paper's tint (within about 25 degrees), and is
/// at most three times as strong, made gray: the tint goes, saturated inks and pictures stay.
fn neutralize_cast(rgb: &RgbImage, paper: [u8; 3]) -> RgbImage {
    let cast = |p: [u8; 3]| {
        let avg = p.iter().map(|&c| c as i64).sum::<i64>() / 3;
        (avg, p.map(|c| c as i64 - avg))
    };
    let (_, paper_cast) = cast(paper);
    let paper_norm: i64 = paper_cast.iter().map(|c| c * c).sum();
    if paper_norm < 25 {
        return rgb.clone();
    }
    let data = rgb
        .data()
        .as_chunks::<3>()
        .0
        .iter()
        .flat_map(|&p| {
            let (avg, c) = cast(p);
            let norm: i64 = c.iter().map(|v| v * v).sum();
            if norm == 0 || norm > paper_norm * 9 {
                return p;
            }
            let dot: i64 = c.iter().zip(paper_cast).map(|(a, b)| a * b).sum();
            if dot > 0 && dot * dot * 100 >= norm * paper_norm * 81 {
                [avg as u8; 3]
            } else {
                p
            }
        })
        .collect();
    RgbImage::from_raw(rgb.width(), rgb.height(), data)
}

/// `pixBackgroundNormSimple`: the background of `gray` brought to 200. It is the mean of the
/// pixels of 10 x 15 tiles away from ink (darker than 100, grown by 3 pixels), where there are
/// at least 50 of them; the other tiles take it from their neighbors; it is then smoothed over
/// 5 x 3 tiles. `gray` itself when no tile has paper.
fn normalize_background(gray: &GrayImage) -> GrayImage {
    const TILE: (usize, usize) = (10, 15);
    const INK: u8 = 100;
    const MIN_COUNT: u32 = 50;
    const LEVEL: u32 = 200;
    let (w, h) = (gray.width() as usize, gray.height() as usize);
    if w == 0 || h == 0 {
        return gray.clone();
    }
    let ink = grow(
        &gray.data().iter().map(|&v| v < INK).collect::<Vec<_>>(),
        w,
        h,
        3,
    );
    let (nx, ny) = (w.div_ceil(TILE.0), h.div_ceil(TILE.1));
    let mut map: Vec<Option<f64>> = vec![None; nx * ny];
    for ty in 0..ny {
        for tx in 0..nx {
            let (mut sum, mut n) = (0u64, 0u32);
            for y in ty * TILE.1..((ty + 1) * TILE.1).min(h) {
                for x in tx * TILE.0..((tx + 1) * TILE.0).min(w) {
                    if !ink[y * w + x] {
                        sum += gray.data()[y * w + x] as u64;
                        n += 1;
                    }
                }
            }
            if n >= MIN_COUNT {
                map[ty * nx + tx] = Some(sum as f64 / n as f64);
            }
        }
    }
    if map.iter().all(Option::is_none) {
        return gray.clone();
    }
    // The tiles without paper take the mean of their neighbors that have it, ring by ring.
    while map.iter().any(Option::is_none) {
        let before = map.clone();
        for ty in 0..ny {
            for tx in 0..nx {
                if before[ty * nx + tx].is_some() {
                    continue;
                }
                let near: Vec<f64> = [(-1, 0), (1, 0), (0, -1), (0, 1)]
                    .iter()
                    .filter_map(|(dx, dy)| {
                        let (x, y) = (tx as i64 + dx, ty as i64 + dy);
                        (x >= 0 && y >= 0 && x < nx as i64 && y < ny as i64)
                            .then(|| before[y as usize * nx + x as usize])
                            .flatten()
                    })
                    .collect();
                if !near.is_empty() {
                    map[ty * nx + tx] = Some(near.iter().sum::<f64>() / near.len() as f64);
                }
            }
        }
    }
    let map: Vec<f64> = map.into_iter().map(|v| v.unwrap_or(LEVEL as f64)).collect();
    let smooth: Vec<f64> = (0..ny)
        .flat_map(|ty| (0..nx).map(move |tx| (tx, ty)))
        .map(|(tx, ty)| {
            let (x0, x1) = (tx.saturating_sub(2), (tx + 2).min(nx - 1));
            let (y0, y1) = (ty.saturating_sub(1), (ty + 1).min(ny - 1));
            let (mut sum, mut n) = (0.0, 0.0);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    sum += map[y * nx + x];
                    n += 1.0;
                }
            }
            sum / n
        })
        .collect();
    let mut out = gray.clone();
    for (i, v) in out.data_mut().iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let bg = smooth[(y / TILE.1) * nx + x / TILE.0].max(1.0);
        *v = (*v as f64 * LEVEL as f64 / bg).min(255.0) as u8;
    }
    out
}

/// The part of `gray` covered by pictures. With the paper brought to 230 (its level taken as
/// the lightest pixel within a centimeter, smoothed), the pictures are the areas, of 1% of the
/// image at least, where no pixel within about a millimeter comes near paper (180), and whose
/// pixels are midtones (40 to 190) for half of them at least, of tones that vary (unlike a
/// flat tint). The sizes are for an image of 1200 pixels on its long side, as
/// [`analysis_scale`] gives.
fn picture_area(gray: &GrayImage) -> f32 {
    const PAPER: u32 = 230;
    /// The standard deviation of the tones of a picture at least.
    const MIN_DEVIATION: f64 = 12.0;
    let (w, h) = gray.size();
    if w < 16 || h < 16 {
        return 0.0;
    }
    let k = w.max(h) as f64 / LONG_SIDE;
    let brick = |n: f64| {
        let s = ((n * k).round() as u32).max(3) | 1;
        (s, s)
    };
    let paper = gauss_blur(
        &erode_gray(gray, brick(41.0), 0),
        (20.0 * k) as f32,
        (20.0 * k) as f32,
    );
    let normalized: Vec<u8> = gray
        .data()
        .iter()
        .zip(paper.data())
        .map(|(&v, &p)| (v as u32 * PAPER / p.max(1) as u32).min(255) as u8)
        .collect();
    let normalized = GrayImage::from_raw(w, h, normalized);
    // Black where every pixel around is darker than paper.
    let lightest = erode_gray(&normalized, brick(9.0), 0);
    let dark = open_brick(
        &BinaryImage::from_gray(&lightest, 180),
        brick(5.0),
        BWColor::White,
    );
    let (map, components) = find_components(&dark, Connectivity::Conn4);
    let min_pixels = (w as f64 * h as f64 * 0.01) as u32;
    let is_picture = |c: &Component| {
        let (mut midtones, mut sum, mut sum2) = (0u32, 0f64, 0f64);
        for y in c.rect.y..c.rect.bottom() {
            for x in c.rect.x..c.rect.right() {
                let (x, y) = (x as u32, y as u32);
                if map.label(x, y) == c.label {
                    let v = normalized.get(x, y);
                    midtones += (41..190).contains(&v) as u32;
                    sum += v as f64;
                    sum2 += (v as f64) * (v as f64);
                }
            }
        }
        let n = c.pixels as f64;
        let deviation = (sum2 / n - (sum / n).powi(2)).max(0.0).sqrt();
        midtones * 2 >= c.pixels && deviation >= MIN_DEVIATION
    };
    let pixels: u32 = components
        .iter()
        .filter(|c| c.pixels >= min_pixels && is_picture(c))
        .map(|c| c.pixels)
        .sum();
    pixels as f32 / (w as f64 * h as f64) as f32
}

/// `mask` grown by `r` pixels in every direction (a square).
fn grow(mask: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    let mut rows = vec![false; w * h];
    for y in 0..h {
        let line = &mask[y * w..(y + 1) * w];
        for x in 0..w {
            rows[y * w + x] = line[x.saturating_sub(r)..(x + r + 1).min(w)]
                .iter()
                .any(|&m| m);
        }
    }
    let mut out = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = (y.saturating_sub(r)..(y + r + 1).min(h)).any(|yy| rows[yy * w + x]);
        }
    }
    out
}

/// A tile of the page looked at for continuous tone.
#[derive(Clone, Copy, Debug, Default)]
struct ToneTile {
    rect: Rect,
    continuous: bool,
}

/// The tones of the gray page `gray`, its background evened out: its dark, midtone and light
/// parts, then its areas of continuous tone.
fn tone_evidence(gray: &GrayImage, e: &mut ColorEvidence) {
    let hist = gray.histogram();
    let total: u32 = hist.iter().sum();
    if total == 0 {
        return;
    }
    let part = |r: std::ops::Range<usize>| hist[r].iter().sum::<u32>() as f32 / total as f32;
    e.dark = part(0..80);
    e.midtone = part(80..130);
    e.light = part(130..256);
    continuous_tone(gray, e);
}

/// Overlapping tiles of a fifth of the page, 9 by 9 on a tenth of it, 4% in from its edges
/// (scanner margins, the binding): those of continuous tone, which keep a broad spread of tones
/// once blurred, unlike line art; then the areas they make together.
fn continuous_tone(gray: &GrayImage, e: &mut ColorEvidence) {
    let (w, h) = (gray.width() as i32, gray.height() as i32);
    if w < 100 || h < 100 {
        return;
    }
    let (mx, my) = ((w * 4 / 100).max(2), (h * 4 / 100).max(2));
    let (cw, ch) = (w - 2 * mx, h - 2 * my);
    let (tw, th) = ((cw / 5).max(40), (ch / 5).max(40));
    let (sx, sy) = (((cw - tw) / 8).max(1), ((ch - th) / 8).max(1));
    let px = |x: i32, y: i32| gray.data()[(y * w + x) as usize] as i32;
    let mut tiles = [ToneTile::default(); 81];
    for gy in 0..9 {
        for gx in 0..9 {
            let (x, y) = (mx + gx * sx, my + gy * sy);
            let rect = Rect::new(x, y, tw.min(w - mx - x), th.min(h - my - y));
            let mut hist = [0u32; 16];
            let mut blurred = [0u32; 16];
            let (mut n, mut broad, mut edges, mut halo) = (0u32, 0u32, 0u32, 0u32);
            for yy in (rect.y + 1..rect.bottom() - 1).step_by(2) {
                for xx in (rect.x + 1..rect.right() - 1).step_by(2) {
                    let v = px(xx, yy);
                    let gradient = (v - px(xx + 1, yy)).abs() + (v - px(xx, yy + 1)).abs();
                    hist[(v / 16) as usize] += 1;
                    n += 1;
                    if v > 40 && v < 216 {
                        broad += 1;
                        if gradient > 55 {
                            halo += 1;
                        }
                    }
                    if gradient > 70 {
                        edges += 1;
                    }
                }
            }
            let (mut blocks, mut sum, mut sum2) = (0u32, 0.0f64, 0.0f64);
            let mut by = rect.y;
            while by + 8 <= rect.bottom() {
                let mut bx = rect.x;
                while bx + 8 <= rect.right() {
                    let mut s = 0;
                    for yy in (0..8).step_by(2) {
                        for xx in (0..8).step_by(2) {
                            s += px(bx + xx, by + yy);
                        }
                    }
                    let avg = s / 16;
                    blurred[(avg / 16) as usize] += 1;
                    sum += avg as f64;
                    sum2 += (avg * avg) as f64;
                    blocks += 1;
                    bx += 8;
                }
                by += 8;
            }
            let ratio = |a: u32, b: u32| if b == 0 { 0.0 } else { a as f32 / b as f32 };
            let broad_ratio = ratio(broad, n);
            let tone_entropy = entropy(&hist, n);
            let blurred_entropy = entropy(&blurred, blocks);
            let edge_density = ratio(edges, n);
            let halo_ratio = ratio(halo, broad);
            let occupied = blurred
                .iter()
                .filter(|&&c| c >= (blocks / 200).max(2))
                .count();
            let variance = if blocks == 0 {
                0.0
            } else {
                let mean = sum / blocks as f64;
                ((sum2 / blocks as f64 - mean * mean).max(0.0) / (255.0 * 255.0)) as f32
            };
            // A photograph keeps a broad spread of tones once blurred; line art has few, or
            // has its middle tones in the halos of sharp edges; a flat fill has none.
            let line_art = occupied < 7
                || blurred_entropy < 0.55
                || variance < 0.012
                || broad_ratio > 0.76
                || (edge_density > 0.18 && halo_ratio > 0.30);
            let continuous = broad_ratio >= 0.05
                && tone_entropy >= 0.62
                && blurred_entropy >= 0.55
                && occupied >= 7
                && !line_art;
            tiles[(gy * 9 + gx) as usize] = ToneTile { rect, continuous };
            e.tone_tiles += continuous as u32;
        }
    }

    // The areas: tiles of continuous tone next to each other. Each tile covers 2 x 2 of the 10
    // x 10 cells that the strides make of the page.
    let mut seen = [false; 81];
    let mut covered = [false; 100];
    for start in 0..81 {
        if seen[start] || !tiles[start].continuous {
            continue;
        }
        let mut cells = [false; 100];
        let mut count = 0u32;
        let mut bounds: Option<Rect> = None;
        let mut queue = VecDeque::from([start]);
        seen[start] = true;
        while let Some(i) = queue.pop_front() {
            count += 1;
            let r = tiles[i].rect;
            bounds = Some(bounds.map_or(r, |b| union(b, r)));
            let (x, y) = (i % 9, i / 9);
            for (cx, cy) in [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)] {
                cells[cy * 10 + cx] = true;
                covered[cy * 10 + cx] = true;
            }
            for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                if !(0..9).contains(&nx) || !(0..9).contains(&ny) {
                    continue;
                }
                let n = (ny * 9 + nx) as usize;
                if !seen[n] && tiles[n].continuous {
                    seen[n] = true;
                    queue.push_back(n);
                }
            }
        }
        let bounds = bounds.unwrap_or_default();
        e.regions.push(bounds);
        if count > e.largest_region_tiles {
            e.largest_region_tiles = count;
            e.largest_region_coverage = cells.iter().filter(|&&c| c).count() as f32 / 100.0;
        }
    }
    e.tone_coverage = covered.iter().filter(|&&c| c).count() as f32 / 100.0;
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// The entropy of a histogram of 16 bins, from 0 to 1.
fn entropy(hist: &[u32; 16], total: u32) -> f32 {
    if total == 0 {
        return 0.0;
    }
    let bits: f32 = hist
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = c as f32 / total as f32;
            -p * p.log2()
        })
        .sum();
    bits / 4.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 850;
    const H: u32 = 1200;

    /// A page of paper `paper` with lines of black text.
    fn text_page(paper: [u8; 3]) -> RgbImage {
        let mut img = RgbImage::filled(W, H, paper);
        for line in 0..40 {
            let y0 = 60 + line * 27;
            for y in y0..y0 + 9 {
                let row = img.row_mut(y);
                for x in 60..W - 60 {
                    // Words of 40 pixels with gaps of 12.
                    if (x - 60) % 52 < 40 && (x / 3 + y) % 4 != 0 {
                        row[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&[20, 20, 20]);
                    }
                }
            }
        }
        img
    }

    /// A smooth picture of tones from black to white in `rect`.
    fn picture(img: &mut RgbImage, rect: Rect, tint: [f64; 3]) {
        for y in rect.y..rect.bottom() {
            let row = img.row_mut(y as u32);
            for x in rect.x..rect.right() {
                let v = 128.0 + 127.0 * (x as f64 / 13.0).sin() * (y as f64 / 17.0).cos();
                let p = &mut row[x as usize * 3..x as usize * 3 + 3];
                for c in 0..3 {
                    p[c] = (v * tint[c]).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    fn colors(img: &RgbImage) -> ColorDetection {
        detect(Some(img), &img.to_gray())
    }

    #[test]
    fn text_is_black_and_white() {
        let d = colors(&text_page([235; 3]));
        assert_eq!(d.colors, PageColors::BlackAndWhite, "{:?}", d.evidence);
        // A gray scan reads the same.
        let gray = text_page([235; 3]).to_gray();
        assert_eq!(detect(None, &gray).colors, PageColors::BlackAndWhite);
    }

    #[test]
    fn yellowed_paper_is_not_color() {
        let d = colors(&text_page([236, 222, 186]));
        assert_eq!(d.colors, PageColors::BlackAndWhite, "{:?}", d.evidence);
        assert!(d.evidence.tinted_paper || d.evidence.color_fraction < COLOR_FRACTION);
    }

    #[test]
    fn a_picture_in_the_text_is_mixed() {
        let mut img = text_page([235; 3]);
        // A quarter of the page.
        picture(&mut img, Rect::new(220, 300, 420, 500), [1.0; 3]);
        let d = colors(&img);
        assert_eq!(d.colors, PageColors::Mixed, "{:?}", d.evidence);
        let r = d.evidence.regions[0];
        assert!(
            r.x < 300 && r.right() > 560 && r.y < 400 && r.bottom() > 700,
            "{r:?}"
        );
    }

    #[test]
    fn a_photograph_is_grayscale() {
        let mut img = RgbImage::filled(W, H, [235; 3]);
        picture(&mut img, Rect::new(0, 0, W as i32, H as i32), [1.0; 3]);
        let d = colors(&img);
        assert_eq!(d.colors, PageColors::Grayscale, "{:?}", d.evidence);
    }

    /// A halftone in `rect` as a scan at about 100 DPI shows it: the tones of a photograph, a
    /// wave between highlights and shadows, with the texture of the screen's dots.
    fn halftone(img: &mut RgbImage, rect: Rect) {
        for y in rect.y..rect.bottom() {
            let row = img.row_mut(y as u32);
            for x in rect.x..rect.right() {
                let tone = 0.5 + 0.4 * (x as f64 / 9.0).sin() * (y as f64 / 13.0).cos();
                let dots = (x as f64 * 1.6).cos() * (y as f64 * 1.6).cos();
                let v = 200.0 - 150.0 * tone + 18.0 * dots;
                row[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&[v as u8; 3]);
            }
        }
    }

    #[test]
    fn a_halftone_photograph_in_the_text_is_mixed() {
        let mut img = text_page([235; 3]);
        // A sixth of the page.
        let rect = Rect::new(60, 600, 380, 300);
        for y in rect.y..rect.bottom() {
            img.row_mut(y as u32)[rect.x as usize * 3..rect.right() as usize * 3].fill(235);
        }
        halftone(&mut img, rect);
        let gray = img.to_gray();
        let area = picture_area(&gray);
        assert!(area > PICTURE_AREA, "{area}");
        let d = colors(&img);
        assert_eq!(d.colors, PageColors::Mixed, "{:?}", d.evidence);
    }

    #[test]
    fn tints_banners_and_bold_titles_are_not_pictures() {
        let mut img = text_page([235; 3]);
        let mut fill = |rect: Rect, v: u8| {
            for y in rect.y..rect.bottom() {
                img.row_mut(y as u32)[rect.x as usize * 3..rect.right() as usize * 3].fill(v);
            }
        };
        // A gray box behind text, a black banner, and a bold title of thick strokes.
        fill(Rect::new(60, 600, 380, 300), 170);
        fill(Rect::new(60, 20, 730, 30), 15);
        for i in 0..12 {
            fill(Rect::new(80 + i * 55, 1100, 30, 60), 15);
        }
        let area = picture_area(&img.to_gray());
        assert!(area < PICTURE_AREA, "{area}");
    }

    #[test]
    fn colored_pictures_are_color() {
        let mut img = text_page([235; 3]);
        picture(&mut img, Rect::new(220, 300, 420, 500), [1.0, 0.45, 0.2]);
        let d = colors(&img);
        assert_eq!(d.colors, PageColors::Color, "{:?}", d.evidence);
        // On yellowed paper too.
        let mut img = text_page([236, 222, 186]);
        picture(&mut img, Rect::new(220, 300, 420, 500), [0.2, 0.5, 1.0]);
        assert_eq!(colors(&img).colors, PageColors::Color);
    }

    #[test]
    fn scales() {
        assert_eq!(analysis_scale(800, 1100), 1.0);
        assert!((analysis_scale(4800, 6000) - 0.2).abs() < 1e-9);
        // A long strip keeps 300 pixels across.
        assert!((analysis_scale(600, 12000) - 0.5).abs() < 1e-9);
    }
}

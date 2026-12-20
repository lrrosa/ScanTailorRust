//! Colored text: the black of a black-and-white page in the colors it has on the color page.
//!
//! - [`segment`]: ScanTailor Advanced's `ColorSegmenter`. The text is cut into segments of one
//!   color (black, yellow, magenta, cyan, red, green, blue: the channels that are dark under
//!   their Otsu thresholds), small segments are dropped, what they leave is spread from the
//!   nearest segments, and each segment takes the average color of its pixels.
//! - [`posterize`]: Advanced's `Posterizer`, the colors in groups of `levels` steps a channel,
//!   each group the color of its most frequent member; grays can be made black or white.
//! - [`reduce_text_colors`]: the k-means of ScanTailor OCR (an idea of ScanTailor Experimental),
//!   the text in a few colors found in CIE Lab, black fixed among them.
//!
//! Pixels outside the text are white in the results.

use std::collections::HashMap;

use crate::binarize::otsu_threshold;
use crate::conncomp::ConnectivityMap;
use crate::influence::spread_labels;
use crate::{BinaryImage, Connectivity, GrayImage, RgbImage};

/// The default noise reduction of [`segment`] (Advanced's).
pub const DEFAULT_NOISE_REDUCTION: u32 = 7;
/// The default number of colors of [`reduce_text_colors`], and its bounds.
pub const DEFAULT_KMEANS_COLORS: u8 = 6;
pub const MIN_KMEANS_COLORS: u8 = 2;
pub const MAX_KMEANS_COLORS: u8 = 16;

const WHITE: [u8; 3] = [0xff; 3];
const BLACK: [u8; 3] = [0; 3];

/// The segments of the text `text` (black) of a color page `rgb`: one label for each pixel,
/// row by row, 0 outside the text. `dpi` and `noise` decide which segments are noise.
pub fn segment_labels(text: &BinaryImage, rgb: &RgbImage, dpi: (u32, u32), noise: u32) -> Vec<u32> {
    assert_eq!(text.size(), rgb.size());
    let (w, h) = text.size();
    // The page with everything but the text white.
    let bytes = text.to_bytes();
    let channel = |c: usize| {
        let data = rgb
            .data()
            .as_chunks::<3>()
            .0
            .iter()
            .zip(&bytes)
            .map(|(px, &b)| if b == 1 { px[c] } else { 0xff })
            .collect();
        let gray = GrayImage::from_raw(w, h, data);
        BinaryImage::from_gray(&gray, otsu_threshold(&gray.histogram()))
    };
    let (mut red, mut green, mut blue) = (channel(0), channel(1), channel(2));
    let and = |a: &BinaryImage, b: &BinaryImage| {
        let mut r = a.clone();
        r.and_assign(b);
        r
    };
    let mut yellow = and(&red, &green);
    let mut magenta = and(&red, &blue);
    let mut cyan = and(&green, &blue);
    let black = and(&blue, &yellow);
    for img in [
        &mut red,
        &mut green,
        &mut blue,
        &mut yellow,
        &mut magenta,
        &mut cyan,
    ] {
        subtract(img, &black);
    }
    subtract(&mut red, &yellow);
    subtract(&mut red, &magenta);
    subtract(&mut green, &yellow);
    subtract(&mut green, &cyan);
    subtract(&mut blue, &magenta);
    subtract(&mut blue, &cyan);

    let mut labels = vec![0u32; (w * h) as usize];
    let mut next = 0;
    for img in [&black, &yellow, &magenta, &cyan, &red, &green, &blue] {
        add_components(&mut labels, img, &mut next);
    }
    reduce_noise(&mut labels, w, dpi, noise);
    spread_labels(&mut labels, text);
    // Text that no segment reached is segmented on its own.
    let rest = BinaryImage::from_bytes(
        w,
        h,
        &bytes
            .iter()
            .zip(&labels)
            .map(|(&b, &l)| u8::from(b == 1 && l == 0))
            .collect::<Vec<_>>(),
    );
    add_components(&mut labels, &rest, &mut next);
    labels
}

/// The text `text` of `rgb` in the average colors of its [`segment_labels`].
pub fn segment(text: &BinaryImage, rgb: &RgbImage, dpi: (u32, u32), noise: u32) -> RgbImage {
    let labels = segment_labels(text, rgb, dpi, noise);
    average_colors(&labels, rgb)
}

/// The text `text` of a gray page `gray`, each of its connected areas in its average gray.
pub fn segment_gray(text: &BinaryImage, gray: &GrayImage) -> GrayImage {
    let labels = ConnectivityMap::new(text, Connectivity::Conn8).labels;
    let n = labels.iter().max().copied().unwrap_or(0) as usize + 1;
    let (mut sums, mut counts) = (vec![0u64; n], vec![0u64; n]);
    for (&l, &v) in labels.iter().zip(gray.data()) {
        if l != 0 {
            sums[l as usize] += v as u64;
            counts[l as usize] += 1;
        }
    }
    let levels: Vec<u8> = sums
        .iter()
        .zip(&counts)
        .map(|(&s, &c)| {
            if c == 0 {
                0
            } else {
                ((s as f64 / c as f64).round()) as u8
            }
        })
        .collect();
    let (w, h) = gray.size();
    GrayImage::from_raw(
        w,
        h,
        labels
            .iter()
            .map(|&l| if l == 0 { 0xff } else { levels[l as usize] })
            .collect(),
    )
}

fn subtract(a: &mut BinaryImage, b: &BinaryImage) {
    for (x, y) in a.data_mut().iter_mut().zip(b.data()) {
        *x &= !*y;
    }
}

/// Labels the connected areas of `img` (8-connected) after `next`, where `labels` has none.
fn add_components(labels: &mut [u32], img: &BinaryImage, next: &mut u32) {
    let map = ConnectivityMap::new(img, Connectivity::Conn8);
    let base = *next;
    for (l, &m) in labels.iter_mut().zip(&map.labels) {
        if m != 0 && *l == 0 {
            *l = base + m;
        }
    }
    *next += map.count;
}

/// Drops the segments that are noise: of `noise`^√2 pixels or fewer (at 300 DPI), or thinner
/// on average than 1.5 pixels (at 300 DPI).
fn reduce_noise(labels: &mut [u32], w: u32, dpi: (u32, u32), noise: u32) {
    let n = labels.iter().max().copied().unwrap_or(0) as usize + 1;
    let factor = ((dpi.0 + dpi.1) / 2) as f64 / 300.0;
    let min_width = 1.5 * factor;
    let big = ((noise as f64).powf(std::f64::consts::SQRT_2) * factor).round() as u64;
    let mut size = vec![0u64; n];
    let mut boxes = vec![(u32::MAX, u32::MAX, 0u32, 0u32); n];
    for (i, &l) in labels.iter().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let b = &mut boxes[l as usize];
        size[l as usize] += 1;
        *b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
    }
    let noise: Vec<bool> = (0..n)
        .map(|l| {
            if l == 0 || size[l] == 0 {
                return false;
            }
            if size[l] <= big {
                return true;
            }
            let (x0, y0, x1, y1) = boxes[l];
            let (bw, bh) = ((x1 - x0 + 1) as f64, (y1 - y0 + 1) as f64);
            let fill = size[l] as f64 / (bw * bh);
            bw.min(bh) * fill <= min_width
        })
        .collect();
    for l in labels.iter_mut() {
        if noise[*l as usize] {
            *l = 0;
        }
    }
}

/// Each labeled pixel in the average color of its label (rounded half up), the rest white.
fn average_colors(labels: &[u32], rgb: &RgbImage) -> RgbImage {
    let n = labels.iter().max().copied().unwrap_or(0) as usize + 1;
    let mut sums = vec![[0u64; 4]; n];
    for (&l, px) in labels.iter().zip(rgb.data().as_chunks::<3>().0) {
        if l != 0 {
            let s = &mut sums[l as usize];
            for c in 0..3 {
                s[c] += px[c] as u64;
            }
            s[3] += 1;
        }
    }
    let average = |sum: u64, n: u64| {
        let (a, r) = (sum / n, sum % n);
        (a + u64::from(r >= n - r)) as u8
    };
    let colors: Vec<[u8; 3]> = sums
        .iter()
        .map(|s| {
            if s[3] == 0 {
                WHITE
            } else {
                std::array::from_fn(|c| average(s[c], s[3]))
            }
        })
        .collect();
    let (w, h) = rgb.size();
    RgbImage::from_raw(
        w,
        h,
        labels
            .iter()
            .flat_map(|&l| if l == 0 { WHITE } else { colors[l as usize] })
            .collect(),
    )
}

// ---- posterizing ----------------------------------------------------------------------------

/// Posterizing ([`posterize`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Posterize {
    /// Steps a channel, 2 to 255.
    pub levels: u8,
    /// The colors are stretched to the full range first (pure black and white aside).
    pub normalize: bool,
    /// Grayish groups are made black (lightness up to a half) or white (from 0.8).
    pub black_and_white: bool,
}

impl Default for Posterize {
    fn default() -> Self {
        Self {
            levels: 4,
            normalize: false,
            black_and_white: true,
        }
    }
}

/// `rgb` posterized: its colors in groups of `levels` steps a channel (of the normalized colors
/// with `normalize`), each group taking the color of its most frequent member.
pub fn posterize(rgb: &mut RgbImage, p: Posterize) {
    let levels = p.levels.max(2);
    if levels == 255 && !p.normalize && !p.black_and_white {
        return;
    }
    let mut counts: HashMap<[u8; 3], u64> = HashMap::new();
    for px in rgb.data().as_chunks::<3>().0 {
        *counts.entry(*px).or_default() += 1;
    }
    let mut normalized = normalize_palette(&counts, rgb.width() as u64 * rgb.height() as u64);
    let stride = 255.0 / levels as f64;
    let mut groups: HashMap<[u8; 3], Vec<[u8; 3]>> = HashMap::new();
    for &color in counts.keys() {
        let n = normalized[&color];
        let group = n.map(|v| (v as f64 / stride) as u8);
        groups.entry(group).or_default().push(color);
    }
    if p.black_and_white && p.normalize {
        normalized.insert(BLACK, BLACK);
        normalized.insert(WHITE, WHITE);
    }
    let mut map: HashMap<[u8; 3], [u8; 3]> = HashMap::with_capacity(counts.len());
    for colors in groups.values() {
        // The most frequent; of equals, the smallest, so that the result does not depend on
        // the order of the hash map.
        let mut often = colors[0];
        for &c in &colors[1..] {
            if (counts[&c], std::cmp::Reverse(c)) > (counts[&often], std::cmp::Reverse(often)) {
                often = c;
            }
        }
        if p.black_and_white {
            let n = normalized[&often];
            gray_to_black_or_white(&mut often, n);
        }
        let to = if p.normalize {
            normalized[&often]
        } else {
            often
        };
        for &c in colors {
            map.insert(c, to);
        }
    }
    for px in rgb.data_mut().as_chunks_mut::<3>().0 {
        *px = map[&*px];
    }
}

/// The colors of a palette stretched so that the channel levels that 1 pixel in 2000 has span
/// 0 to 255 (pure black and white stay).
fn normalize_palette(counts: &HashMap<[u8; 3], u64>, pixels: u64) -> HashMap<[u8; 3], [u8; 3]> {
    let mut hist = [[0u64; 256]; 3];
    for (&color, &n) in counts {
        for c in 0..3 {
            hist[c][color[c] as usize] += n;
        }
    }
    let threshold = 0.0005;
    let (mut min, mut max) = (255usize, 0usize);
    for level in 0..256 {
        if hist
            .iter()
            .any(|h| h[level] as f64 / pixels.max(1) as f64 >= threshold)
        {
            min = min.min(level);
            max = max.max(level);
        }
    }
    counts
        .keys()
        .map(|&color| {
            let to = if max <= min || color == BLACK || color == WHITE {
                color
            } else {
                color.map(|v| {
                    let n = (v as f64 - min as f64) / (max - min) as f64 * 255.0;
                    n.round().clamp(0.0, 255.0) as u8
                })
            };
            (color, to)
        })
        .collect()
}

/// A color of little saturation or value is gray (Advanced's `isGray`).
fn is_gray(rgb: [u8; 3]) -> bool {
    let max = *rgb.iter().max().unwrap() as f64;
    let min = *rgb.iter().min().unwrap() as f64;
    let value = max / 255.0;
    let saturation = if max == 0.0 { 0.0 } else { (max - min) / max };
    let coefficient = ((saturation.max(value) - 0.28) / 0.72).max(0.0) + 1.0;
    saturation * value < 0.1 * coefficient
}

fn gray_to_black_or_white(color: &mut [u8; 3], normalized: [u8; 3]) {
    if is_gray(normalized) {
        let lightness =
            crate::gray::qgray(normalized[0], normalized[1], normalized[2]) as f64 / 255.0;
        if lightness <= 0.5 {
            *color = BLACK;
        } else if lightness >= 0.8 {
            *color = WHITE;
        }
    }
}

// ---- k-means --------------------------------------------------------------------------------

type Lab = [f64; 3];

/// CIE Lab of an sRGB color (D65).
fn to_lab(rgb: [u8; 3]) -> Lab {
    let linear = |c: u8| {
        let v = c as f64 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = (linear(rgb[0]), linear(rgb[1]), linear(rgb[2]));
    let x = (0.4124 * r + 0.3576 * g + 0.1805 * b) / 0.95047;
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let z = (0.0193 * r + 0.1192 * g + 0.9505 * b) / 1.08883;
    let f = |t: f64| {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    [
        116.0 * f(y) - 16.0,
        500.0 * (f(x) - f(y)),
        200.0 * (f(y) - f(z)),
    ]
}

fn distance2(a: &Lab, b: &Lab) -> f64 {
    (0..3).map(|i| (a[i] - b[i]) * (a[i] - b[i])).sum()
}

fn nearest(lab: &Lab, centers: &[Lab]) -> usize {
    let mut best = 0;
    for g in 1..centers.len() {
        if distance2(lab, &centers[g]) < distance2(lab, &centers[best]) {
            best = g;
        }
    }
    best
}

/// The groups found by k-means: their centers in Lab, and their colors, the average of their
/// members in RGB (a fixed black stays black).
struct Palette {
    centers: Vec<Lab>,
    colors: Vec<[u8; 3]>,
}

impl Palette {
    fn group_of(&self, rgb: [u8; 3]) -> usize {
        nearest(&to_lab(rgb), &self.centers)
    }

    fn find(counts: &HashMap<[u8; 3], u64>, colors: usize, fix_black: bool) -> Self {
        struct Entry {
            rgb: [u8; 3],
            count: u64,
            lab: Lab,
            group: usize,
        }
        let mut entries: Vec<Entry> = counts
            .iter()
            .map(|(&rgb, &count)| Entry {
                rgb,
                count,
                lab: to_lab(rgb),
                group: 0,
            })
            .collect();
        entries.sort_by(|a, b| b.count.cmp(&a.count).then(a.rgb.cmp(&b.rgb)));
        // The start: black or the most frequent color, then each time the color farthest from
        // the groups so far, weighted a little by frequency, so that single odd colors don't
        // become a group.
        let mut centers = vec![if fix_black {
            to_lab(BLACK)
        } else {
            entries[0].lab
        }];
        let wanted = colors.min(entries.len() + usize::from(fix_black));
        while centers.len() < wanted {
            let (mut farthest, mut next) = (-1.0, [0.0; 3]);
            for e in &entries {
                let near = centers
                    .iter()
                    .map(|c| distance2(&e.lab, c))
                    .fold(f64::INFINITY, f64::min);
                let score = near * (e.count as f64).sqrt();
                if score > farthest {
                    farthest = score;
                    next = e.lab;
                }
            }
            if farthest <= 0.0 {
                break; // Fewer different colors than groups.
            }
            centers.push(next);
        }
        let groups = centers.len();
        let first = usize::from(fix_black);
        for iteration in 0..50 {
            let mut changed = iteration == 0;
            for e in &mut entries {
                let g = nearest(&e.lab, &centers);
                changed |= g != e.group;
                e.group = g;
            }
            if !changed {
                break;
            }
            let mut sums = vec![[0.0; 3]; groups];
            let mut weights = vec![0.0; groups];
            for e in &entries {
                for i in 0..3 {
                    sums[e.group][i] += e.lab[i] * e.count as f64;
                }
                weights[e.group] += e.count as f64;
            }
            for g in first..groups {
                if weights[g] > 0.0 {
                    centers[g] = sums[g].map(|s| s / weights[g]);
                }
            }
        }
        let mut sums = vec![[0.0; 3]; groups];
        let mut weights = vec![0.0; groups];
        for e in &entries {
            for i in 0..3 {
                sums[e.group][i] += e.rgb[i] as f64 * e.count as f64;
            }
            weights[e.group] += e.count as f64;
        }
        let colors = (0..groups)
            .map(|g| {
                if g < first || weights[g] == 0.0 {
                    BLACK
                } else {
                    sums[g].map(|s| (s / weights[g]).round() as u8)
                }
            })
            .collect();
        Self { centers, colors }
    }
}

/// The text `text` of `rgb` in `colors` colors found by k-means (black one of them with
/// `fix_black`). Letters, the connected areas of the text of up to `max_letter_pixels`, get one
/// color for each of their `segments` (labels as [`segment_labels`] gives them), from its
/// average color; larger areas keep a color for each pixel, and so their shading.
pub fn reduce_text_colors(
    rgb: &RgbImage,
    text: &BinaryImage,
    segments: &[u32],
    colors: u8,
    fix_black: bool,
    max_letter_pixels: u64,
) -> RgbImage {
    let (w, h) = rgb.size();
    assert_eq!(text.size(), (w, h));
    let bytes = text.to_bytes();
    let pixels = rgb.data().as_chunks::<3>().0;
    let mut counts: HashMap<[u8; 3], u64> = HashMap::new();
    for (px, &b) in pixels.iter().zip(&bytes) {
        if b == 1 {
            *counts.entry(*px).or_default() += 1;
        }
    }
    let mut out = RgbImage::filled(w, h, WHITE);
    if counts.is_empty() {
        return out;
    }
    let palette = Palette::find(&counts, colors.max(1) as usize, fix_black);
    let group_of: HashMap<[u8; 3], usize> =
        counts.keys().map(|&c| (c, palette.group_of(c))).collect();
    let components = ConnectivityMap::new(text, Connectivity::Conn8);
    let mut component_size = vec![0u64; components.count as usize + 1];
    for &l in &components.labels {
        component_size[l as usize] += 1;
    }
    let n = segments.iter().max().copied().unwrap_or(0) as usize + 1;
    let mut sums = vec![[0u64; 4]; n];
    for (&s, px) in segments.iter().zip(pixels) {
        if s != 0 {
            let sum = &mut sums[s as usize];
            for c in 0..3 {
                sum[c] += px[c] as u64;
            }
            sum[3] += 1;
        }
    }
    let segment_group: Vec<usize> = sums
        .iter()
        .map(|s| {
            if s[3] == 0 {
                0
            } else {
                palette.group_of(std::array::from_fn(|c| {
                    (s[c] as f64 / s[3] as f64).round() as u8
                }))
            }
        })
        .collect();
    for (i, out) in out.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
        let label = components.labels[i];
        if label == 0 {
            continue;
        }
        let segment = segments[i];
        // A text pixel outside every segment is colored on its own.
        let letter = component_size[label as usize] <= max_letter_pixels && segment != 0;
        let group = if letter {
            segment_group[segment as usize]
        } else {
            group_of[&pixels[i]]
        };
        *out = palette.colors[group];
    }
    out
}

/// A quarter of an inch squared at `dpi`: the largest letter of [`reduce_text_colors`].
pub fn max_letter_pixels(dpi: (u32, u32)) -> u64 {
    let quarter = (dpi.0 as u64 + dpi.1 as u64) / 8;
    quarter * quarter
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BWColor, Rect};

    /// Two red letters and a blue one on a page that is a little shaded.
    fn page() -> (BinaryImage, RgbImage) {
        let (w, h) = (300, 120);
        let mut text = BinaryImage::new(w, h);
        let mut rgb = RgbImage::filled(w, h, [235, 230, 220]);
        let letters = [
            (Rect::new(20, 30, 40, 60), [200, 30, 40]),
            (Rect::new(90, 30, 40, 60), [190, 40, 30]),
            (Rect::new(160, 30, 40, 60), [30, 40, 180]),
            (Rect::new(230, 30, 40, 60), [20, 20, 25]),
        ];
        for (r, c) in letters {
            text.fill_rect(r, BWColor::Black);
            for y in r.y..r.y + r.h {
                for x in r.x..r.x + r.w {
                    let d = ((x + y) % 7) as u8;
                    let px = rgb.row_mut(y as u32);
                    px[x as usize * 3..x as usize * 3 + 3].copy_from_slice(&c.map(|v| v + d));
                }
            }
        }
        (text, rgb)
    }

    #[test]
    fn segments_take_the_colors_of_their_letters() {
        let (text, rgb) = page();
        let out = segment(&text, &rgb, (300, 300), DEFAULT_NOISE_REDUCTION);
        assert_eq!(out.get(5, 5), WHITE);
        let red = out.get(40, 60);
        assert!(red[0] > 180 && red[1] < 60 && red[2] < 60, "{red:?}");
        let blue = out.get(180, 60);
        assert!(blue[2] > 170 && blue[0] < 60, "{blue:?}");
        let black = out.get(250, 60);
        assert!(black.iter().all(|&v| v < 40), "{black:?}");
        // One color for each letter.
        assert_eq!(out.get(21, 31), out.get(58, 88));
    }

    #[test]
    fn gray_letters_take_their_average() {
        let (text, rgb) = page();
        let out = segment_gray(&text, &rgb.to_gray());
        assert_eq!(out.get(5, 5), 0xff);
        assert_eq!(out.get(21, 31), out.get(58, 88));
        assert!(out.get(250, 60) < 30);
    }

    #[test]
    fn kmeans_gives_few_colors_and_black() {
        let (text, rgb) = page();
        let segments = segment_labels(&text, &rgb, (300, 300), DEFAULT_NOISE_REDUCTION);
        let out = reduce_text_colors(
            &rgb,
            &text,
            &segments,
            3,
            true,
            max_letter_pixels((300, 300)),
        );
        let mut colors: Vec<[u8; 3]> = out.data().as_chunks::<3>().0.to_vec();
        colors.sort();
        colors.dedup();
        // White, black, a red and a blue.
        assert_eq!(colors.len(), 4, "{colors:?}");
        assert!(colors.contains(&BLACK));
        assert_eq!(out.get(40, 60), out.get(110, 60), "the two reds are one");
    }

    #[test]
    fn posterizing_groups_colors_and_makes_grays_black_or_white() {
        let mut img = RgbImage::from_raw(
            6,
            1,
            [
                [200, 30, 40],
                [205, 35, 45],
                [30, 30, 32],
                [240, 240, 238],
                [255, 255, 255],
                [0, 0, 0],
            ]
            .concat(),
        );
        posterize(&mut img, Posterize::default());
        assert_eq!(img.get(0, 0), img.get(1, 0));
        assert_eq!(img.get(2, 0), BLACK);
        assert_eq!(img.get(3, 0), WHITE);
        let mut plain = img.clone();
        posterize(
            &mut plain,
            Posterize {
                levels: 255,
                normalize: false,
                black_and_white: false,
            },
        );
        assert_eq!(plain, img);
    }
}

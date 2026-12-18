//! Speck removal of the output: a port of the despeckling of ScanTailor OCR
//! (2ndmax/scantailor-ocr, `core/base/Despeckle.cpp`), which replaces the original's there. The
//! content detection keeps the original's ([`crate::despeckle`]), part of its port.
//!
//! It removes small 8-connected components that are not near text:
//! - a component at least `big_size` wide or high is kept for sure;
//! - a component of fewer than `min_area` pixels is removed for sure;
//! - any other component `c` is kept if it is near a kept component `n`: their gap, the distance
//!   between their nearest pixels, is at most `min(k * sqrt(area(c)), max_reach)`, and
//!   `area(n) >= min_parent_ratio * area(c)`. This spreads from the big components over
//!   neighbouring ones, so chains such as dot leaders are kept as a whole;
//! - next to a big component outside the area of the lines of text and on no line itself, such
//!   as a clump of dirt at the edge of the page, the reach is shorter;
//!
//! ScanTailor OCR also removes small components next to letters that do not sit where marks of
//! text sit on the line; that rule is left off here ([`remove_specks_at`]).
//!
//! Neighbours are components whose Voronoi regions touch. A component cut off from the kept ones
//! by others (a row of specks) looks up the nearest pixel of a big and of any kept component
//! instead; from what that keeps, the spreading goes on.
//!
//! The sizes are in millimeters; the factors `k` and `min_parent_ratio` have no unit. The values
//! of the levels are those of ScanTailor OCR, chosen there with a benchmark of generated pages.

use std::collections::{HashMap, VecDeque};

use crate::binary::{BinaryImage, Connectivity};
use crate::conncomp::ConnectivityMap;
use crate::despeckle::DespeckleLevel;

/// The vectors to the nearest pixels are kept in `i16`: larger images are left as they are.
const MAX_SIDE: u32 = 32767;
const MAX_PIXELS: f64 = 600_000_000.0;

/// A level of despeckling, in millimeters: cautious, normal and aggressive are 1, 2 and 3.
/// Between and beyond the rows the values are linear in the level.
struct LevelRow {
    level: f64,
    big_size_mm: f64,
    min_area_mm2: f64,
    reach_per_sqrt_area: f64,
    max_reach_mm: f64,
    min_parent_ratio: f64,
}

const LEVELS: [LevelRow; 3] = [
    LevelRow {
        level: 1.0,
        big_size_mm: 0.593,
        min_area_mm2: 0.008,
        reach_per_sqrt_area: 10.0,
        max_reach_mm: 4.5,
        min_parent_ratio: 0.125,
    },
    LevelRow {
        level: 2.0,
        big_size_mm: 1.016,
        min_area_mm2: 0.015,
        reach_per_sqrt_area: 8.0,
        max_reach_mm: 3.5,
        min_parent_ratio: 0.35,
    },
    LevelRow {
        level: 3.0,
        big_size_mm: 1.439,
        min_area_mm2: 0.02,
        reach_per_sqrt_area: 7.0,
        max_reach_mm: 3.0,
        min_parent_ratio: 0.4,
    },
];

/// A big component outside the text and on no line of text keeps specks only up to this part of
/// the usual reach.
const OFF_TEXT_REACH: f64 = 0.4;

struct Settings {
    big_size: i32,
    min_area: u32,
    reach_per_sqrt_area: f64,
    max_reach: f64,
    min_parent_ratio: f64,
}

impl Settings {
    fn get(level: f64, dpi: (u32, u32)) -> Self {
        let level = if level.is_finite() {
            level.clamp(0.0, 10.0)
        } else {
            1.0
        };
        let (a, b) = if level < LEVELS[1].level {
            (&LEVELS[0], &LEVELS[1])
        } else {
            (&LEVELS[1], &LEVELS[2])
        };
        let t = (level - a.level) / (b.level - a.level);
        let lerp = |from: f64, to: f64| (from + t * (to - from)).max(0.0);
        let px_per_mm = (dpi.0.min(dpi.1) as f64 / 25.4).clamp(0.0, MAX_SIDE as f64);
        let big_size = (lerp(a.big_size_mm, b.big_size_mm) * px_per_mm).clamp(1.0, MAX_SIDE as f64);
        let min_area =
            (lerp(a.min_area_mm2, b.min_area_mm2) * px_per_mm * px_per_mm).clamp(0.0, MAX_PIXELS);
        Settings {
            big_size: (big_size.round() as i32).max(1),
            min_area: min_area.round() as u32,
            reach_per_sqrt_area: lerp(a.reach_per_sqrt_area, b.reach_per_sqrt_area),
            max_reach: lerp(a.max_reach_mm, b.max_reach_mm) * px_per_mm,
            min_parent_ratio: lerp(a.min_parent_ratio, b.min_parent_ratio),
        }
    }
}

fn level_value(level: DespeckleLevel) -> f64 {
    match level {
        DespeckleLevel::Cautious => 1.0,
        DespeckleLevel::Normal => 2.0,
        DespeckleLevel::Aggressive => 3.0,
    }
}

/// Removes specks in place. `dpi` gives the sizes in millimeters; without it (0) the image is
/// left as it is.
pub fn remove_specks(image: &mut BinaryImage, dpi: (u32, u32), level: DespeckleLevel) {
    remove_specks_at(image, dpi, level_value(level), false);
}

/// [`remove_specks`] at a level between and beyond those of [`DespeckleLevel`] (1, 2 and 3).
/// With `judge_marks`, small components next to letters are also judged by their place in the
/// line of text ([`Despeckler::sits_like_a_mark`]), as in ScanTailor OCR. That rule is made for
/// lowercase Latin text: in the test books it removed dots of the letters of dot-matrix print,
/// quotes next to capitals and strokes of kana. So it is off; it is kept so that the port can be
/// checked against the results of ScanTailor OCR.
fn remove_specks_at(image: &mut BinaryImage, dpi: (u32, u32), level: f64, judge_marks: bool) {
    if dpi.0 == 0 || dpi.1 == 0 {
        return;
    }
    let (w, h) = image.size();
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return;
    }
    let settings = Settings::get(level, dpi);
    let cmap = ConnectivityMap::new(image, Connectivity::Conn8);
    if cmap.count == 0 {
        return;
    }
    let mut d = Despeckler::new(settings, cmap, judge_marks);
    d.run();
    d.remove_unkept(image);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Candidate,
    Kept,
    Removed,
}

#[derive(Clone, Copy)]
struct Component {
    area: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    state: State,
}

impl Default for Component {
    fn default() -> Self {
        Self {
            area: 0,
            left: i32::MAX,
            top: i32::MAX,
            right: i32::MIN,
            bottom: i32::MIN,
            state: State::Candidate,
        }
    }
}

impl Component {
    fn width(&self) -> i32 {
        self.right - self.left + 1
    }

    fn height(&self) -> i32 {
        self.bottom - self.top + 1
    }

    fn is_big(&self, big_size: i32) -> bool {
        self.width() >= big_size || self.height() >= big_size
    }

    fn centre(&self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }
}

/// The line of text a letter stands on: its baseline and x-height. `x_height == 0`: unknown.
#[derive(Clone, Copy, Default)]
struct TextLine {
    baseline: i32,
    x_height: i32,
}

/// A rectangle with inclusive edges.
#[derive(Clone, Copy)]
struct Area {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

impl Area {
    fn contains(&self, (x, y): (i32, i32)) -> bool {
        (self.left..=self.right).contains(&x) && (self.top..=self.bottom).contains(&y)
    }
}

/// For every pixel, the nearest pixel of a component (its seed): the seed's label and the vector
/// to it. Two passes over the image, each scanning every line both ways (8SSEDT after
/// Danielsson): nearly exact; in rare configurations a pixel gets a seed a fraction of a pixel
/// farther than the nearest one. A padding of one pixel, without seeds, saves border checks.
struct NearestSeeds {
    width: usize,
    stride: usize,
    cells: Vec<Cell>,
}

#[derive(Clone, Copy, Default)]
struct Cell {
    /// 0: no seed found.
    label: u32,
    /// Seed minus pixel.
    dx: i16,
    dy: i16,
}

impl Cell {
    fn dist_sq(&self) -> u32 {
        let (dx, dy) = (self.dx as i32, self.dy as i32);
        (dx * dx) as u32 + (dy * dy) as u32
    }

    /// Without a seed, farther than any.
    fn dist_sq_or_max(&self) -> u32 {
        if self.label == 0 {
            u32::MAX
        } else {
            self.dist_sq()
        }
    }
}

impl NearestSeeds {
    /// The pixels of `labels` whose label passes `is_seed` are the seeds.
    fn new(labels: &[u32], width: usize, height: usize, is_seed: impl Fn(u32) -> bool) -> Self {
        let stride = width + 2;
        let mut cells = vec![Cell::default(); stride * (height + 2)];
        let origin = stride + 1;
        for y in 0..height {
            for x in 0..width {
                let label = labels[y * width + x];
                if label != 0 && is_seed(label) {
                    cells[origin + y * stride + x] = Cell {
                        label,
                        dx: 0,
                        dy: 0,
                    };
                }
            }
        }
        let s = stride;
        for y in 0..height {
            let row = origin + y * s;
            for i in row..row + width {
                let mut best = cells[i].dist_sq_or_max();
                offer(&mut cells, i, &mut best, i - 1, -1, 0);
                offer(&mut cells, i, &mut best, i - s - 1, -1, -1);
                offer(&mut cells, i, &mut best, i - s, 0, -1);
                offer(&mut cells, i, &mut best, i - s + 1, 1, -1);
            }
            for i in (row..row + width).rev() {
                let mut best = cells[i].dist_sq_or_max();
                offer(&mut cells, i, &mut best, i + 1, 1, 0);
            }
        }
        for y in (0..height).rev() {
            let row = origin + y * s;
            for i in (row..row + width).rev() {
                let mut best = cells[i].dist_sq_or_max();
                offer(&mut cells, i, &mut best, i + 1, 1, 0);
                offer(&mut cells, i, &mut best, i + s + 1, 1, 1);
                offer(&mut cells, i, &mut best, i + s, 0, 1);
                offer(&mut cells, i, &mut best, i + s - 1, -1, 1);
            }
            for i in row..row + width {
                let mut best = cells[i].dist_sq_or_max();
                offer(&mut cells, i, &mut best, i - 1, -1, 0);
            }
        }
        Self {
            width,
            stride,
            cells,
        }
    }

    fn at(&self, x: usize, y: usize) -> Cell {
        self.cells[(y + 1) * self.stride + x + 1]
    }
}

/// Cell `i` takes the seed of its neighbour `from`, (`ox`, `oy`) pixels away, if that one is
/// nearer. `best` is the cell's squared distance, kept over the offers to one pixel.
#[inline]
fn offer(cells: &mut [Cell], i: usize, best: &mut u32, from: usize, ox: i32, oy: i32) {
    let f = cells[from];
    if f.label == 0 {
        return;
    }
    let (dx, dy) = (f.dx as i32 + ox, f.dy as i32 + oy);
    let sq = (dx * dx) as u32 + (dy * dy) as u32;
    if sq < *best {
        cells[i] = Cell {
            label: f.label,
            dx: dx as i16,
            dy: dy as i16,
        };
        *best = sq;
    }
}

struct Edge {
    neighbour: u32,
    gap_sq: u32,
}

struct Despeckler {
    settings: Settings,
    judge_marks: bool,
    width: usize,
    height: usize,
    /// Labels of the components; the removed ones leave it (0).
    labels: Vec<u32>,
    components: Vec<Component>,
    /// The neighbours of label `l` are `edges[first_edge[l]..first_edge[l + 1]]`.
    first_edge: Vec<usize>,
    edges: Vec<Edge>,
    newly_kept: VecDeque<u32>,
    /// Letter-like components by the cell of a coarse grid their centre falls in.
    grid_cell: i32,
    grid_columns: i32,
    letter_grid: Vec<Vec<u32>>,
    /// Per letter-like component, once estimated.
    lines: Vec<Option<TextLine>>,
    /// Where the lines of text are; `None` if there are too few.
    text_area: Option<Area>,
}

impl Despeckler {
    fn new(settings: Settings, cmap: ConnectivityMap, judge_marks: bool) -> Self {
        let mut components = vec![Component::default(); cmap.count as usize + 1];
        let (width, height) = (cmap.width as usize, cmap.height as usize);
        for y in 0..height {
            for x in 0..width {
                let label = cmap.labels[y * width + x];
                if label != 0 {
                    let c = &mut components[label as usize];
                    c.area += 1;
                    c.left = c.left.min(x as i32);
                    c.top = c.top.min(y as i32);
                    c.right = c.right.max(x as i32);
                    c.bottom = c.bottom.max(y as i32);
                }
            }
        }
        let n = components.len();
        Self {
            settings,
            judge_marks,
            width,
            height,
            labels: cmap.labels,
            components,
            first_edge: Vec::new(),
            edges: Vec::new(),
            newly_kept: VecDeque::new(),
            grid_cell: 1,
            grid_columns: 0,
            letter_grid: Vec::new(),
            lines: vec![None; n],
            text_area: None,
        }
    }

    fn run(&mut self) {
        self.sort_out_big_and_tiny();
        self.build_letter_grid();
        self.find_text_area();
        self.find_neighbours();
        self.spread();
        if self.keep_nearest_to_kept(true) {
            self.spread();
        }
        // Each round costs a distance map of the page; a chain cut off more than three times is
        // rare.
        for _ in 0..3 {
            if !self.keep_nearest_to_kept(false) {
                break;
            }
            self.spread();
        }
    }

    /// Big components are kept, tiny ones removed. The tiny ones also leave the map, so that
    /// they do not stand between other components when looking for neighbours.
    fn sort_out_big_and_tiny(&mut self) {
        for label in 1..self.components.len() {
            let c = self.components[label];
            if c.is_big(self.settings.big_size) {
                self.keep(label as u32);
            } else if c.area < self.settings.min_area {
                self.components[label].state = State::Removed;
            }
        }
        for l in self.labels.iter_mut() {
            if *l != 0 && self.components[*l as usize].state == State::Removed {
                *l = 0;
            }
        }
    }

    /// Neighbours are components whose Voronoi regions touch. The gap between them is the
    /// smallest distance between the seeds (nearest component pixels) of two touching cells of
    /// their regions.
    fn find_neighbours(&mut self) {
        let (w, h) = (self.width, self.height);
        // (lesser label, greater label) -> squared gap.
        let mut gaps: HashMap<(u32, u32), u32> = HashMap::new();
        {
            let seeds = NearestSeeds::new(&self.labels, w, h, |_| true);
            for y in 0..h {
                for x in 0..w {
                    let cell = seeds.at(x, y);
                    // The right and the lower neighbour; the other two see this cell as theirs.
                    if x + 1 < w {
                        self.record_gap(cell, seeds.at(x + 1, y), 1, 0, &mut gaps);
                    }
                    if y + 1 < h {
                        self.record_gap(cell, seeds.at(x, y + 1), 0, 1, &mut gaps);
                    }
                }
            }
            debug_assert_eq!(seeds.width, w);
        }
        // Into adjacency lists, both directions.
        let n = self.components.len();
        let mut first = vec![0usize; n + 1];
        for &(a, b) in gaps.keys() {
            first[a as usize] += 1;
            first[b as usize] += 1;
        }
        let mut total = 0;
        for f in first.iter_mut() {
            let count = *f;
            *f = total;
            total += count;
        }
        let mut next = first[..n].to_vec();
        let mut edges: Vec<Edge> = (0..total)
            .map(|_| Edge {
                neighbour: 0,
                gap_sq: 0,
            })
            .collect();
        for (&(a, b), &gap_sq) in &gaps {
            edges[next[a as usize]] = Edge {
                neighbour: b,
                gap_sq,
            };
            next[a as usize] += 1;
            edges[next[b as usize]] = Edge {
                neighbour: a,
                gap_sq,
            };
            next[b as usize] += 1;
        }
        self.first_edge = first;
        self.edges = edges;
    }

    fn record_gap(
        &self,
        cell: Cell,
        other: Cell,
        dx: i64,
        dy: i64,
        gaps: &mut HashMap<(u32, u32), u32>,
    ) {
        if cell.label == other.label || cell.label == 0 || other.label == 0 {
            return;
        }
        let kept = |l: u32| self.components[l as usize].state == State::Kept;
        if kept(cell.label) && kept(other.label) {
            return;
        }
        let sx = cell.dx as i64 - (dx + other.dx as i64);
        let sy = cell.dy as i64 - (dy + other.dy as i64);
        let gap_sq = (sx * sx + sy * sy).min(u32::MAX as i64) as u32;
        let key = (cell.label.min(other.label), cell.label.max(other.label));
        gaps.entry(key)
            .and_modify(|g| *g = (*g).min(gap_sq))
            .or_insert(gap_sq);
    }

    /// Letters as far as the line estimate goes: a component of about the height of letters,
    /// from the x-height of small print up to a few big ones.
    fn is_letter_like(&self, c: &Component) -> bool {
        let big = self.settings.big_size;
        c.state != State::Removed
            && c.height() * 5 >= big * 3
            && c.height() <= 8 * big
            && c.width() <= 8 * big
    }

    fn build_letter_grid(&mut self) {
        self.grid_cell = (4 * self.settings.big_size).max(1);
        self.grid_columns = self.width as i32 / self.grid_cell + 1;
        let rows = self.height as i32 / self.grid_cell + 1;
        self.letter_grid = vec![Vec::new(); (self.grid_columns * rows) as usize];
        for label in 1..self.components.len() {
            let c = self.components[label];
            if self.is_letter_like(&c) {
                let (cx, cy) = c.centre();
                let cell = (cy / self.grid_cell) * self.grid_columns + cx / self.grid_cell;
                self.letter_grid[cell as usize].push(label as u32);
            }
        }
    }

    /// The area of the lines of text: the letters on lines, without the outermost percent on
    /// each side (a few specks may line up by chance), widened by a little.
    fn find_text_area(&mut self) {
        let (mut lefts, mut tops, mut rights, mut bottoms) = (vec![], vec![], vec![], vec![]);
        for label in 1..self.components.len() {
            let c = self.components[label];
            if self.is_letter_like(&c) && self.line_of(label as u32).x_height > 0 {
                lefts.push(c.left);
                tops.push(c.top);
                rights.push(c.right);
                bottoms.push(c.bottom);
            }
        }
        if lefts.len() < 20 {
            return;
        }
        let percentile = |values: &mut Vec<i32>, fraction: f64| {
            let k = (fraction * (values.len() - 1) as f64) as usize;
            *values.select_nth_unstable(k).1
        };
        let margin = 3 * self.settings.big_size;
        let area = Area {
            left: percentile(&mut lefts, 0.01) - margin,
            top: percentile(&mut tops, 0.01) - margin,
            right: percentile(&mut rights, 0.99) + margin,
            bottom: percentile(&mut bottoms, 0.99) + margin,
        };
        if area.left <= area.right && area.top <= area.bottom {
            self.text_area = Some(area);
        }
    }

    /// The line a letter-like component stands on, from the letter-like components within about
    /// a centimeter to the left and right and a few millimeters up and down: grouped by their
    /// bottoms, a group of at least three with nearly the same bottom is a line. Its baseline is
    /// their median bottom, its x-height a low percentile of their heights, as more letters have
    /// the x-height than ascenders or descenders. The letter's line is the largest one whose
    /// baseline runs through the letter or along its bottom (so a j or p finds it too).
    fn line_of(&mut self, letter: u32) -> TextLine {
        if let Some(line) = self.lines[letter as usize] {
            return line;
        }
        let line = self.estimate_line(letter);
        self.lines[letter as usize] = Some(line);
        line
    }

    fn estimate_line(&self, letter: u32) -> TextLine {
        let anchor = self.components[letter as usize];
        if !self.is_letter_like(&anchor) {
            return TextLine::default();
        }
        let big = self.settings.big_size;
        let (reach_x, reach_y) = (10 * big, 4 * big);
        let window = Area {
            left: anchor.left - reach_x,
            top: anchor.top - reach_y,
            right: anchor.right + reach_x,
            bottom: anchor.bottom + reach_y,
        };
        let (cell, columns) = (self.grid_cell, self.grid_columns);
        let rows = self.letter_grid.len() as i32 / columns;
        let mut letters = Vec::new();
        for row in (window.top / cell).max(0)..=(window.bottom / cell).min(rows - 1) {
            for column in (window.left / cell).max(0)..=(window.right / cell).min(columns - 1) {
                for &label in &self.letter_grid[(row * columns + column) as usize] {
                    if window.contains(self.components[label as usize].centre()) {
                        letters.push(label);
                    }
                }
            }
        }
        if letters.len() < 3 {
            return TextLine::default();
        }
        let c = |label: u32| &self.components[label as usize];
        letters.sort_by_key(|&l| c(l).bottom);
        let mut heights: Vec<i32> = letters.iter().map(|&l| c(l).height()).collect();
        let middle = heights.len() / 2;
        let tolerance = (*heights.select_nth_unstable(middle).1 / 5).max(1);

        let mut best_size = 0;
        let mut result = TextLine::default();
        let mut first = 0;
        while first < letters.len() {
            let mut end = first + 1;
            while end < letters.len()
                && c(letters[end]).bottom - c(letters[first]).bottom <= tolerance
            {
                end += 1;
            }
            let size = end - first;
            let baseline = c(letters[first + size / 2]).bottom;
            if size >= 3
                && size > best_size
                && anchor.top < baseline
                && baseline <= anchor.bottom + tolerance
            {
                best_size = size;
                let mut line_heights: Vec<i32> =
                    letters[first..end].iter().map(|&l| c(l).height()).collect();
                line_heights.sort_unstable();
                result = TextLine {
                    baseline,
                    x_height: line_heights[line_heights.len() * 2 / 5],
                };
            }
            first = end;
        }
        result
    }

    /// Whether a small component sits where marks of the text sit next to the letter `parent`:
    /// - on the baseline (period, dot leader) or across it (comma, low quote);
    /// - above it, if wide (hyphen, dash) or over a dot on the baseline (colon, semicolon);
    /// - higher than mid-height, also above the letter or beside its upper part (dot of an i or
    ///   j, umlaut, quote, superscript).
    ///
    /// A speck at mid-height beside the letter, below its line or far above it does not.
    /// Without a line (the parent is no letter, such as the dot before in a leader) or for a
    /// component of about the size of a letter, there is nothing to judge by.
    fn sits_like_a_mark(&mut self, label: u32, parent: u32) -> bool {
        let line = self.line_of(parent);
        let c = self.components[label as usize];
        let base = line.baseline as f64;
        let x_height = line.x_height as f64;
        let (top, bottom) = (c.top as f64, c.bottom as f64);
        if line.x_height == 0 || c.height() as f64 >= 0.5 * x_height {
            return true;
        }
        if bottom > base + 0.6 * x_height || top < base - 1.9 * x_height {
            return false;
        }
        let on_baseline = bottom <= base + 0.1 * x_height + 1.0;
        let across_baseline = top <= base + 1.0;
        if bottom >= base - 0.15 * x_height - 1.0 {
            return on_baseline || across_baseline;
        }
        if 2 * c.width() >= 3 * c.height() || self.has_dot_below(label, line) {
            return true;
        }
        if bottom > base - 0.55 * x_height {
            return false;
        }
        // Above the letter: the letter itself, not just its bounding box, lies below (letters
        // may touch, such as f and ä). Beside it: the letter does not reach higher.
        let letter = self.components[parent as usize];
        let centre = (c.left + c.right) / 2;
        let margin = (0.5 * x_height) as i32 + c.width();
        let beside = centre >= letter.left - margin
            && centre <= letter.right + margin
            && (centre < letter.left || centre > letter.right)
            && letter.top > c.top;
        beside || self.has_pixels_below(parent, &c, x_height as i32)
    }

    /// Whether the component `letter` has pixels right below `c`, at most `depth` pixels down.
    /// The columns are widened by the width of `c`, as the dots of an ü sit about over the stems,
    /// not exactly.
    fn has_pixels_below(&self, letter: u32, c: &Component, depth: i32) -> bool {
        let left = (c.left - c.width()).max(0) as usize;
        let right = (c.right + c.width()).min(self.width as i32 - 1) as usize;
        let bottom = (c.bottom + depth).min(self.height as i32 - 1);
        (c.bottom + 1..=bottom).any(|y| {
            let row = &self.labels[y as usize * self.width..][..self.width];
            row[left..=right].contains(&letter)
        })
    }

    /// Whether a dot of a similar size sits on the baseline right below `label`, as the lower
    /// dot of a colon or the comma of a semicolon.
    fn has_dot_below(&self, label: u32, line: TextLine) -> bool {
        let c = &self.components[label as usize];
        let (base, x_height) = (line.baseline as f64, line.x_height as f64);
        self.edges[self.first_edge[label as usize]..self.first_edge[label as usize + 1]]
            .iter()
            .any(|e| {
                let o = &self.components[e.neighbour as usize];
                let similar =
                    o.area as u64 * 3 >= c.area as u64 && o.area as u64 <= 3 * c.area as u64;
                let below = o.left <= c.right
                    && o.right >= c.left
                    && o.top > c.bottom
                    && o.top - c.bottom <= line.x_height;
                let on_baseline = o.bottom as f64 >= base - 0.3 * x_height
                    && o.bottom as f64 <= base + 0.6 * x_height;
                o.state != State::Removed && similar && below && on_baseline
            })
    }

    /// A big component outside the text and on no line of text, such as a clump of dirt at the
    /// edge of the page.
    fn is_off_text(&mut self, label: u32) -> bool {
        let c = self.components[label as usize];
        c.is_big(self.settings.big_size)
            && self.text_area.is_some_and(|a| !a.contains(c.centre()))
            && self.line_of(label).x_height == 0
    }

    /// Whether a candidate may be kept for being near the kept component `parent`.
    fn may_keep(&mut self, label: u32, parent: u32, gap_sq: u64) -> bool {
        let c = self.components[label as usize];
        let p = self.components[parent as usize];
        let mut reach_per_sqrt_area = self.settings.reach_per_sqrt_area;
        if self.is_off_text(parent) {
            reach_per_sqrt_area *= OFF_TEXT_REACH;
        }
        let reach = (reach_per_sqrt_area * (c.area as f64).sqrt()).min(self.settings.max_reach);
        if gap_sq as f64 > reach * reach {
            return false;
        }
        // Big components count as large enough for anything.
        let large_enough = p.is_big(self.settings.big_size)
            || p.area as f64 >= self.settings.min_parent_ratio * c.area as f64;
        large_enough && (!self.judge_marks || self.sits_like_a_mark(label, parent))
    }

    fn keep(&mut self, label: u32) {
        self.components[label as usize].state = State::Kept;
        self.newly_kept.push_back(label);
    }

    /// Breadth first from the newly kept components over their neighbours.
    fn spread(&mut self) {
        while let Some(label) = self.newly_kept.pop_front() {
            for i in self.first_edge[label as usize]..self.first_edge[label as usize + 1] {
                let (neighbour, gap_sq) = (self.edges[i].neighbour, self.edges[i].gap_sq);
                if self.components[neighbour as usize].state == State::Candidate
                    && self.may_keep(neighbour, label, gap_sq as u64)
                {
                    self.keep(neighbour);
                }
            }
        }
    }

    /// Candidates whose way to a kept component is blocked by others: looks up, for each, the
    /// nearest pixel of a kept component (of a big one with `only_big`) and keeps the candidate
    /// if that is near enough. Returns whether any was kept.
    ///
    /// Both lookups are needed: the nearest kept component may be a speck too small to keep the
    /// candidate, while a big one is a bit farther; and a dot of a leader may be cut off from
    /// the kept dots next to it, with no big component in reach.
    fn keep_nearest_to_kept(&mut self, only_big: bool) -> bool {
        if !self.components[1..]
            .iter()
            .any(|c| c.state == State::Candidate)
        {
            return false;
        }
        let (w, h) = (self.width, self.height);
        let mut nearest = vec![(0u32, u32::MAX); self.components.len()];
        {
            let (components, big) = (&self.components, self.settings.big_size);
            let seeds = NearestSeeds::new(&self.labels, w, h, |l| {
                let c = &components[l as usize];
                c.state == State::Kept && (!only_big || c.is_big(big))
            });
            for y in 0..h {
                for x in 0..w {
                    let label = self.labels[y * w + x];
                    if label == 0 || components[label as usize].state != State::Candidate {
                        continue;
                    }
                    let cell = seeds.at(x, y);
                    if cell.label != 0 && cell.dist_sq() < nearest[label as usize].1 {
                        nearest[label as usize] = (cell.label, cell.dist_sq());
                    }
                }
            }
        }
        let mut any_kept = false;
        for label in 1..self.components.len() {
            let (parent, dist_sq) = nearest[label];
            if self.components[label].state == State::Candidate
                && parent != 0
                && self.may_keep(label as u32, parent, dist_sq as u64)
            {
                self.keep(label as u32);
                any_kept = true;
            }
        }
        any_kept
    }

    fn remove_unkept(&self, image: &mut BinaryImage) {
        for y in 0..self.height {
            let labels = &self.labels[y * self.width..][..self.width];
            let line = image.line_mut(y as u32);
            for (word_index, word) in line.iter_mut().enumerate() {
                let mut bits = *word;
                while bits != 0 {
                    let bit = bits.leading_zeros();
                    bits &= !(0x8000_0000u32 >> bit);
                    let x = word_index * 32 + bit as usize;
                    if x >= self.width {
                        break;
                    }
                    // Tiny components already left the map, as label 0.
                    let label = labels[x];
                    if label == 0 || self.components[label as usize].state != State::Kept {
                        *word &= !(0x8000_0000u32 >> bit);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::BWColor;
    use crate::geom::Rect;

    // At normal and 300 DPI: components of 12 px width or height are kept for sure, those of
    // fewer than 2 px removed for sure. Any other reaches 8 * sqrt(area), at most 41.3 px, and
    // needs a neighbour of at least 0.35 times its area.
    fn despeckled(image: &BinaryImage) -> BinaryImage {
        let mut out = image.clone();
        remove_specks(&mut out, (300, 300), DespeckleLevel::Normal);
        out
    }

    fn fill(image: &mut BinaryImage, x: i32, y: i32, w: i32, h: i32) {
        image.fill_rect(Rect::new(x, y, w, h), BWColor::Black);
    }

    fn text(image: &BinaryImage) -> String {
        let mut s = String::new();
        for y in 0..image.height() {
            for x in 0..image.width() {
                s.push(if image.get(x, y) { '#' } else { '.' });
            }
            s.push('/');
        }
        s
    }

    fn despeckled_judging_marks(image: &BinaryImage) -> BinaryImage {
        let mut out = image.clone();
        remove_specks_at(&mut out, (300, 300), 2.0, true);
        out
    }

    /// FNV-1a over the pixels (1 for black), as in ScanTailor OCR's tests.
    fn pixel_hash(image: &BinaryImage) -> u64 {
        let mut hash = 14695981039346656037u64;
        for y in 0..image.height() {
            for x in 0..image.width() {
                hash = (hash ^ image.get(x, y) as u64).wrapping_mul(1099511628211);
            }
        }
        hash
    }

    /// A page-like test image of ScanTailor OCR's tests: blocks of various sizes (some large
    /// enough to be kept for sure), and specks of one or a few pixels around them.
    fn speckled_page(width: i32, height: i32, seed: u32) -> BinaryImage {
        let mut state = seed;
        let mut next = |range: i32| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) % range as u32) as i32
        };
        let mut image = BinaryImage::new(width as u32, height as u32);
        let area = width * height;
        for _ in 0..area / 400 {
            let wr = if next(4) == 0 { 30 } else { 8 };
            let w = 1 + next(wr);
            let hr = if next(4) == 0 { 30 } else { 8 };
            let h = 1 + next(hr);
            let y = next(height);
            let x = next(width);
            fill(&mut image, x, y, w, h);
        }
        for _ in 0..area / 150 {
            let y = next(height);
            let x = next(width);
            image.set(x as u32, y as u32, true);
        }
        image
    }

    /// The results on generated pages are those of ScanTailor OCR, bit for bit.
    #[test]
    fn same_results_as_scantailor_ocr() {
        let cases: [(i32, i32, u32, [u64; 5]); 3] = [
            (
                97,
                61,
                1,
                [
                    17881253642145317734,
                    8956172799035862734,
                    776708475556728212,
                    18355458573948367603,
                    776708475556728212,
                ],
            ),
            (
                256,
                193,
                2,
                [
                    4066094122314015042,
                    9507686487759242760,
                    10685311043735323495,
                    5497798018484983095,
                    10685311043735323495,
                ],
            ),
            (
                400,
                300,
                3,
                [
                    2172329608748404732,
                    18168882280203925951,
                    10603863443824478450,
                    1467042386336497495,
                    11239362042837949490,
                ],
            ),
        ];
        for (w, h, seed, expected) in cases {
            let page = speckled_page(w, h, seed);
            for (i, level) in [1.0, 2.0, 3.0, 0.5, 3.5].into_iter().enumerate() {
                let mut out = page.clone();
                remove_specks_at(&mut out, (300, 300), level, true);
                assert_eq!(pixel_hash(&out), expected[i], "{w} x {h}, level {level}");
            }
        }
    }

    #[test]
    fn a_lone_speck_is_removed() {
        let mut image = BinaryImage::new(3, 1);
        image.set(0, 0, true);
        assert_eq!(text(&despeckled(&image)), ".../");
    }

    #[test]
    fn nothing_big_means_nothing_is_kept() {
        let mut image = BinaryImage::new(10, 3);
        fill(&mut image, 0, 0, 3, 3);
        fill(&mut image, 6, 1, 2, 1);
        assert_eq!(despeckled(&image).count_black(), 0);
    }

    #[test]
    fn white_and_black_pages_stay_as_they_are() {
        let white = BinaryImage::new(50, 20);
        assert!(despeckled(&white) == white);
        let mut black = BinaryImage::new(50, 20);
        fill(&mut black, 0, 0, 50, 20);
        assert!(despeckled(&black) == black);
    }

    #[test]
    fn an_image_without_resolution_is_not_changed() {
        let mut image = BinaryImage::new(10, 3);
        image.set(5, 1, true);
        let mut out = image.clone();
        remove_specks(&mut out, (0, 0), DespeckleLevel::Normal);
        assert!(out == image);
    }

    #[test]
    fn dots_above_a_letter_are_kept() {
        let mut image = BinaryImage::new(80, 30);
        fill(&mut image, 10, 10, 3, 12);
        fill(&mut image, 6, 4, 3, 3);
        fill(&mut image, 14, 4, 3, 3);
        fill(&mut image, 60, 10, 3, 3);
        let out = despeckled(&image);
        assert!(out.get(7, 5) && out.get(15, 5));
        assert!(!out.get(61, 11));
    }

    #[test]
    fn a_dot_leader_after_text_is_kept() {
        let mut image = BinaryImage::new(200, 70);
        fill(&mut image, 0, 0, 12, 12);
        for x in (22..200).step_by(12) {
            fill(&mut image, x, 8, 3, 3);
            fill(&mut image, x, 60, 3, 3);
        }
        let out = despeckled(&image);
        for x in (22..200).step_by(12) {
            assert!(out.get(x as u32, 8), "leader dot at x = {x}");
            assert!(!out.get(x as u32, 60), "lone dot at x = {x}");
        }
    }

    #[test]
    fn a_leader_dot_behind_a_large_speck_is_kept() {
        let mut image = BinaryImage::new(200, 19);
        fill(&mut image, 0, 0, 12, 12);
        for x in (22..200).step_by(12) {
            fill(&mut image, x, 8, 3, 3);
        }
        fill(&mut image, 64, 4, 3, 11);
        let out = despeckled(&image);
        assert!(!out.get(65, 8));
        for x in (22..200).step_by(12) {
            assert!(out.get(x as u32, 8), "leader dot at x = {x}");
        }
    }

    #[test]
    fn a_component_behind_a_wall_of_small_specks_is_kept() {
        let mut image = BinaryImage::new(40, 101);
        fill(&mut image, 0, 0, 40, 1);
        fill(&mut image, 0, 100, 40, 1);
        fill(&mut image, 0, 30, 20, 41);
        for y in (2..=97).step_by(3) {
            fill(&mut image, 24, y, 1, 2);
        }
        fill(&mut image, 30, 46, 5, 8);
        let out = despeckled(&image);
        assert!(out.get(24, 50) && out.get(32, 50));
    }

    #[test]
    fn the_reach_grows_with_the_size_and_is_capped() {
        for gap in [16, 17] {
            let mut image = BinaryImage::new(60, 20);
            fill(&mut image, 0, 0, 20, 20);
            fill(&mut image, 19 + gap, 9, 2, 2);
            assert_eq!(
                despeckled(&image).get(19 + gap as u32, 9),
                gap == 16,
                "gap {gap}"
            );
        }
        for gap in [41, 42] {
            let mut image = BinaryImage::new(80, 20);
            fill(&mut image, 0, 0, 20, 20);
            fill(&mut image, 19 + gap, 6, 8, 8);
            assert_eq!(
                despeckled(&image).get(19 + gap as u32, 6),
                gap == 41,
                "gap {gap}"
            );
        }
    }

    #[test]
    fn the_sizes_are_in_millimeters() {
        // The reach is capped at 3.5 mm: 20.7 px at 150 DPI, 82.7 px at 600 DPI.
        for (dpi, block, speck, last_kept) in [(150, 20, 5, 20), (600, 30, 12, 82)] {
            for gap in [last_kept, last_kept + 1] {
                let mut image = BinaryImage::new((block + gap + speck + 5) as u32, block as u32);
                fill(&mut image, 0, 0, block, block);
                fill(&mut image, block - 1 + gap, 0, speck, speck);
                remove_specks(&mut image, (dpi, dpi), DespeckleLevel::Normal);
                assert_eq!(
                    image.get((block - 1 + gap) as u32, 0),
                    gap == last_kept,
                    "{dpi} DPI, gap {gap}"
                );
            }
        }
    }

    /// ScanTailor OCR's rule, off by default.
    #[test]
    fn marks_next_to_letters_stay_where_text_has_them() {
        let mut image = BinaryImage::new(220, 70);
        for x in (10..200).step_by(20) {
            if x != 170 {
                fill(&mut image, x, 36, 7, 14);
            }
        }
        let marks = [
            ((19, 48, 2, 2), true, "period"),
            ((39, 41, 2, 2), false, "speck at mid-height"),
            ((59, 53, 2, 2), false, "speck below the baseline"),
            ((80, 41, 6, 2), true, "hyphen"),
            ((100, 40, 2, 2), true, "upper dot of the colon"),
            ((100, 47, 2, 2), true, "lower dot of the colon"),
            ((120, 48, 2, 5), true, "comma"),
            ((152, 31, 2, 2), true, "dot above a letter"),
            ((172, 31, 2, 2), false, "speck above a gap"),
        ];
        for ((x, y, w, h), _, _) in marks {
            fill(&mut image, x, y, w, h);
        }
        let out = despeckled_judging_marks(&image);
        for ((x, y, _, _), kept, name) in marks {
            assert_eq!(out.get(x as u32, y as u32), kept, "{name}");
        }
        // Without the rule, small components next to letters are kept wherever they sit, as the
        // strokes of kana or the quotes of typewritten capitals. The speck above the gap is out
        // of reach of the letters.
        let out = despeckled(&image);
        for ((x, y, _, _), _, name) in marks {
            assert_eq!(out.get(x as u32, y as u32), x != 172, "{name}");
        }
    }

    #[test]
    fn a_clump_off_the_text_keeps_specks_only_close_by() {
        let mut image = BinaryImage::new(500, 120);
        for baseline in [30, 60, 90] {
            for x in (20..140).step_by(12) {
                fill(&mut image, x, baseline - 13, 7, 14);
            }
        }
        fill(&mut image, 420, 50, 14, 14);
        fill(&mut image, 442, 55, 3, 3);
        fill(&mut image, 398, 55, 3, 3);
        let out = despeckled(&image);
        assert!(out.get(420, 50) && out.get(442, 55));
        assert!(!out.get(398, 55));
    }
}

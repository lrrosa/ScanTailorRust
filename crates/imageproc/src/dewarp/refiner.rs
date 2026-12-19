//! `TextLineRefiner`: moves each traced line onto the middle of its text. A line becomes a snake of
//! nodes about 20 pixels apart, each with a rib across the line whose ends are drawn to the top
//! and the bottom edge of the letters (the gradient across the line); dynamic programming moves
//! the ribs, then the nodes along and across the line, until nothing changes.

use super::geom::V2;
use super::grid::{Grid, directional_derivative};
use crate::gray::GrayImage;

/// A point in single precision, as the original computes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct P {
    x: f32,
    y: f32,
}

impl P {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    fn of(v: V2) -> Self {
        Self::new(v.x as f32, v.y as f32)
    }
    fn add(self, o: P) -> P {
        P::new(self.x + o.x, self.y + o.y)
    }
    fn sub(self, o: P) -> P {
        P::new(self.x - o.x, self.y - o.y)
    }
    fn mul(self, k: f32) -> P {
        P::new(self.x * k, self.y * k)
    }
    fn dot(self, o: P) -> f32 {
        self.x * o.x + self.y * o.y
    }
    fn sq(self) -> f32 {
        self.dot(self)
    }
    fn v2(self) -> V2 {
        V2::new(self.x as f64, self.y as f64)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Node {
    center: P,
    rib_half_length: f32,
}

struct Snake {
    nodes: Vec<Node>,
    iterations_remaining: u32,
}

#[derive(Clone, Copy, Default)]
struct Frame {
    unit_tangent: P,
    unit_down_normal: P,
}

const ELASTICITY_WEIGHT: f32 = 0.2;
const BENDING_WEIGHT: f32 = 1.8;
const TOP_EXTERNAL_WEIGHT: f32 = 1.0;
const BOTTOM_EXTERNAL_WEIGHT: f32 = 1.0;
const NONE: u32 = u32::MAX;

struct SnakeLength {
    integral: Vec<f32>,
    reciprocal_total: f32,
    avg_segment: f32,
}

impl SnakeLength {
    fn new(snake: &Snake) -> Self {
        let n = snake.nodes.len();
        let mut integral = vec![0.0f32; n];
        let mut accum = 0.0f32;
        for i in 1..n {
            accum += snake.nodes[i]
                .center
                .sub(snake.nodes[i - 1].center)
                .sq()
                .sqrt();
            integral[i] = accum;
        }
        Self {
            integral,
            reciprocal_total: if accum > f32::EPSILON {
                1.0 / accum
            } else {
                0.0
            },
            avg_segment: if n > 1 { accum / (n - 1) as f32 } else { 0.0 },
        }
    }

    fn fraction_at(&self, i: usize) -> f32 {
        self.integral[i] * self.reciprocal_total
    }

    fn between(&self, a: usize, b: usize) -> f32 {
        self.integral[b] - self.integral[a]
    }
}

fn frenet_frames(snake: &Snake, len: &SnakeLength, down: P) -> Vec<Frame> {
    let n = snake.nodes.len();
    let mut frames = vec![Frame::default(); n];
    if n < 2 {
        return frames;
    }
    let unit_or_zero = |v: P, l: f32| {
        if l > f32::EPSILON {
            v.mul(1.0 / l)
        } else {
            P::default()
        }
    };
    let first = unit_or_zero(
        snake.nodes[1].center.sub(snake.nodes[0].center),
        len.integral[1],
    );
    frames[0].unit_tangent = first;
    let mut prev = first;
    for i in 1..n - 1 {
        let next = unit_or_zero(
            snake.nodes[i + 1].center.sub(snake.nodes[i].center),
            len.between(i, i + 1),
        );
        let t = prev.add(next).mul(0.5);
        frames[i].unit_tangent = unit_or_zero(t, t.sq().sqrt());
        prev = next;
    }
    let last = snake.nodes[n - 1].center.sub(snake.nodes[n - 2].center);
    let last_len = len.between(n - 2, n - 1);
    if last_len > f32::EPSILON {
        frames[n - 1].unit_tangent = last.mul(1.0 / last_len);
    }
    for i in (1..n).rev() {
        if frames[i - 1].unit_tangent.sq() == 0.0 {
            frames[i - 1].unit_tangent = frames[i].unit_tangent;
        }
    }
    for i in 1..n {
        if frames[i].unit_tangent.sq() == 0.0 {
            frames[i].unit_tangent = frames[i - 1].unit_tangent;
        }
    }
    for f in &mut frames {
        if f.unit_tangent.sq() > 0.0 {
            f.unit_down_normal = P::new(f.unit_tangent.y, -f.unit_tangent.x);
            if f.unit_down_normal.dot(down) < 0.0 {
                f.unit_down_normal = f.unit_down_normal.mul(-1.0);
            }
        } else {
            f.unit_down_normal = P::default();
        }
    }
    frames
}

fn external_energy(gradient: &Grid, node: &Node, down: P) -> f32 {
    let top = node.center.sub(down.mul(node.rib_half_length));
    let bottom = node.center.add(down.mul(node.rib_half_length));
    let top_grad = gradient.sample_bilinear(top.v2(), 0.0);
    let bottom_grad = gradient.sample_bilinear(bottom.v2(), 0.0);
    TOP_EXTERNAL_WEIGHT * top_grad.min(0.0) - BOTTOM_EXTERNAL_WEIGHT * bottom_grad.max(0.0)
}

fn elasticity_energy(a: &Node, b: &Node, avg_dist: f32) -> f32 {
    let len = a.center.sub(b.center).sq().sqrt();
    if len < 1.0 {
        return 1000.0;
    }
    ELASTICITY_WEIGHT * ((avg_dist - len).abs() / avg_dist)
}

fn bending_energy(node: &Node, prev: &Node, prev_prev: &Node) -> f32 {
    let v = node.center.sub(prev.center);
    let len = v.sq().sqrt();
    if len < 1.0 {
        return 1000.0;
    }
    let pv = prev.center.sub(prev_prev.center);
    let plen = pv.sq().sqrt();
    if plen < 1.0 {
        return 1000.0;
    }
    BENDING_WEIGHT * v.mul(1.0 / len).sub(pv.mul(1.0 / plen)).sq()
}

#[derive(Clone, Copy)]
struct Step {
    node: Node,
    prev: u32,
    cost: f32,
}

struct Optimizer {
    factor: f32,
    len: SnakeLength,
    frames: Vec<Frame>,
}

impl Optimizer {
    fn new(snake: &Snake, down: P, factor: f32) -> Self {
        let len = SnakeLength::new(snake);
        let frames = frenet_frames(snake, &len, down);
        Self {
            factor,
            len,
            frames,
        }
    }

    fn thickness_adjustment(&self, snake: &mut Snake, gradient: &Grid) -> bool {
        let n = snake.nodes.len();
        let adj = [0.0, 0.5 * self.factor, -0.5 * self.factor];
        let (mut best_i, mut best_j, mut best_cost) = (0, 0, f32::MAX);
        let head = snake.nodes[0].rib_half_length;
        let tail = snake.nodes[n - 1].rib_half_length;
        for (i, &ai) in adj.iter().enumerate() {
            let head_rib = head + ai;
            if head_rib <= f32::EPSILON {
                continue;
            }
            for (j, &aj) in adj.iter().enumerate() {
                let tail_rib = tail + aj;
                if tail_rib <= f32::EPSILON {
                    continue;
                }
                let mut cost = 0.0;
                for k in 0..n {
                    let t = self.len.fraction_at(k);
                    let mut node = snake.nodes[k];
                    node.rib_half_length = head_rib + t * (tail_rib - head_rib);
                    cost += external_energy(gradient, &node, self.frames[k].unit_down_normal);
                }
                if cost < best_cost {
                    (best_cost, best_i, best_j) = (cost, i, j);
                }
            }
        }
        let head_rib = head + adj[best_i];
        let tail_rib = tail + adj[best_j];
        for (k, node) in snake.nodes.iter_mut().enumerate() {
            let t = self.len.fraction_at(k);
            node.rib_half_length = head_rib + t * (tail_rib - head_rib);
        }
        adj[best_i] != 0.0 || adj[best_j] != 0.0
    }

    /// Follows the best path back and puts its nodes in place of `range` of the snake; whether
    /// any moved.
    fn apply_path(
        snake: &mut Snake,
        storage: &[Step],
        paths: &[u32],
        range: std::ops::RangeInclusive<usize>,
    ) -> bool {
        let mut best = NONE;
        let mut best_cost = f32::MAX;
        for &p in paths {
            if storage[p as usize].cost < best_cost {
                best_cost = storage[p as usize].cost;
                best = p;
            }
        }
        if best == NONE {
            return false;
        }
        let mut max_sq = 0.0f32;
        let mut idx = best;
        for k in range.rev() {
            let step = storage[idx as usize];
            let node = &mut snake.nodes[k];
            max_sq = max_sq.max(node.center.sub(step.node.center).sq());
            *node = step.node;
            idx = step.prev;
        }
        max_sq > f32::EPSILON
    }

    fn tangent_movement(&self, snake: &mut Snake, gradient: &Grid) -> bool {
        let n = snake.nodes.len();
        if n < 3 {
            return false;
        }
        let moves = [0.0, self.factor, -self.factor];
        let avg = self.len.avg_segment;
        let mut storage = vec![Step {
            node: snake.nodes[0],
            prev: NONE,
            cost: 0.0,
        }];
        let mut paths = vec![0u32];
        for k in 1..n - 1 {
            let initial = snake.nodes[k].center;
            let rib = snake.nodes[k].rib_half_length;
            let frame = self.frames[k];
            let mut new_paths = Vec::with_capacity(3);
            for &m in &moves {
                let node = Node {
                    center: initial.add(frame.unit_tangent.mul(m)),
                    rib_half_length: rib,
                };
                let mut base = external_energy(gradient, &node, frame.unit_down_normal);
                if k == n - 2 {
                    base += elasticity_energy(&node, &snake.nodes[n - 1], avg);
                }
                let mut step = Step {
                    node,
                    prev: NONE,
                    cost: f32::MAX,
                };
                for &p in &paths {
                    let prev = &storage[p as usize];
                    let cost = base + prev.cost + elasticity_energy(&node, &prev.node, avg);
                    if cost < step.cost {
                        step.cost = cost;
                        step.prev = p;
                    }
                }
                new_paths.push(storage.len() as u32);
                storage.push(step);
            }
            paths = new_paths;
        }
        Self::apply_path(snake, &storage, &paths, 1..=n - 2)
    }

    fn normal_movement(&self, snake: &mut Snake, gradient: &Grid) -> bool {
        let n = snake.nodes.len();
        if n < 3 {
            return false;
        }
        let moves = [0.0, self.factor, -self.factor];
        let mut storage: Vec<Step> = Vec::new();
        let mut paths = Vec::new();
        for &m0 in &moves {
            let prev_idx = storage.len() as u32;
            let down0 = self.frames[0].unit_down_normal;
            let node0 = Node {
                center: snake.nodes[0].center.add(down0.mul(m0)),
                rib_half_length: snake.nodes[0].rib_half_length,
            };
            storage.push(Step {
                node: node0,
                prev: NONE,
                cost: external_energy(gradient, &node0, down0),
            });
            for &m1 in &moves {
                let down1 = self.frames[1].unit_down_normal;
                let node1 = Node {
                    center: snake.nodes[1].center.add(down1.mul(m1)),
                    rib_half_length: snake.nodes[1].rib_half_length,
                };
                let cost =
                    storage[prev_idx as usize].cost + external_energy(gradient, &node1, down1);
                paths.push(storage.len() as u32);
                storage.push(Step {
                    node: node1,
                    prev: prev_idx,
                    cost,
                });
            }
        }
        for k in 2..n {
            let base_node = snake.nodes[k];
            let down = self.frames[k].unit_down_normal;
            let mut new_paths = Vec::with_capacity(3);
            for &m in &moves {
                let node = Node {
                    center: base_node.center.add(down.mul(m)),
                    rib_half_length: base_node.rib_half_length,
                };
                let base = external_energy(gradient, &node, down);
                let mut step = Step {
                    node,
                    prev: NONE,
                    cost: f32::MAX,
                };
                for &p in &paths {
                    let prev = &storage[p as usize];
                    let prev_prev = &storage[prev.prev as usize];
                    let cost =
                        base + prev.cost + bending_energy(&node, &prev.node, &prev_prev.node);
                    if cost < step.cost {
                        step.cost = cost;
                        step.prev = p;
                    }
                }
                new_paths.push(storage.len() as u32);
                storage.push(step);
            }
            paths = new_paths;
        }
        Self::apply_path(snake, &storage, &paths, 0..=n - 1)
    }
}

/// A snake of nodes about 20 pixels apart along the polyline (at least two).
fn make_snake(polyline: &[V2], iterations: u32) -> Snake {
    let pts: Vec<P> = polyline.iter().map(|&p| P::of(p)).collect();
    let total: f32 = pts.windows(2).map(|w| w[1].sub(w[0]).sq().sqrt()).sum();
    let points_in_snake = 2.max((total / 20.0) as i32);
    let mut nodes = Vec::new();
    let mut inserted = 0;
    let mut base_t = 0.0f32;
    let mut next_insert_t = 0.0f32;
    for w in pts.windows(2) {
        let base = w[0];
        let vec = w[1].sub(base);
        let next_t = base_t + vec.sq().sqrt();
        if next_t == base_t {
            continue;
        }
        while next_t >= next_insert_t {
            let fraction = (next_insert_t - base_t) / (next_t - base_t);
            nodes.push(Node {
                center: base.add(vec.mul(fraction)),
                rib_half_length: 4.0,
            });
            inserted += 1;
            next_insert_t = total * inserted as f32 / (points_in_snake - 1) as f32;
        }
        base_t = next_t;
    }
    if !nodes.is_empty() && inserted < points_in_snake {
        nodes.push(Node {
            center: *pts.last().unwrap(),
            rib_half_length: 4.0,
        });
    }
    Snake {
        nodes,
        iterations_remaining: iterations,
    }
}

fn evolve(snake: &mut Snake, gradient: &Grid, down: P, go_finer: bool) {
    if snake.nodes.len() < 2 {
        return;
    }
    let mut factor = 1.0f32;
    while snake.iterations_remaining > 0 {
        snake.iterations_remaining -= 1;
        let opt = Optimizer::new(snake, down, factor);
        let mut changed = opt.thickness_adjustment(snake, gradient);
        changed |= opt.tangent_movement(snake, gradient);
        changed |= opt.normal_movement(snake, gradient);
        if !changed {
            if go_finer {
                factor *= 0.5;
            } else {
                break;
            }
        }
    }
}

/// The gradient of `image` along `down`, blurred.
fn blurred_gradient(image: &GrayImage, down: V2, h_sigma: f32, v_sigma: f32) -> Grid {
    let src = Grid::from_gray(image, 1.0 / (255.0 * 8.0));
    directional_derivative(&src, down).blurred(h_sigma, v_sigma)
}

/// Refines the polylines (traced on `image` at 200 DPI) in place, in at most `iterations` steps
/// each. `down` points down the page.
pub fn refine(image: &GrayImage, down: V2, polylines: &mut [Vec<V2>], iterations: u32) {
    if polylines.is_empty() {
        return;
    }
    let down_p = P::of(down);
    let mut snakes: Vec<Snake> = polylines
        .iter()
        .map(|p| make_snake(p, iterations))
        .collect();
    // 4 pixels at 200 DPI, then 2.
    let gradient = blurred_gradient(image, down, 4.0, 4.0);
    use rayon::prelude::*;
    snakes
        .par_iter_mut()
        .for_each(|s| evolve(s, &gradient, down_p, false));
    let gradient = blurred_gradient(image, down, 2.0, 2.0);
    snakes
        .par_iter_mut()
        .for_each(|s| evolve(s, &gradient, down_p, true));
    for (polyline, snake) in polylines.iter_mut().zip(snakes) {
        *polyline = snake.nodes.iter().map(|n| n.center.v2()).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snakes_settle_on_the_text() {
        // A dark band (a line of text) from y = 50 to 62; the traced line starts 5 pixels above
        // its middle and moves onto it.
        let mut img = GrayImage::filled(300, 120, 255);
        for y in 50..62 {
            for x in 20..280 {
                img.set(x, y, 0);
            }
        }
        let mut lines = vec![vec![V2::new(30.0, 51.0), V2::new(270.0, 51.0)]];
        refine(&img, V2::new(0.0, 1.0), &mut lines, 100);
        let line = &lines[0];
        assert!(line.len() >= 10);
        for p in line {
            assert!((p.y - 55.5).abs() < 2.5, "{p:?}");
        }
    }

    #[test]
    fn snakes_are_spaced_evenly() {
        let s = make_snake(
            &[V2::new(0.0, 0.0), V2::new(100.0, 0.0), V2::new(100.0, 0.0)],
            5,
        );
        let xs: Vec<f32> = s.nodes.iter().map(|n| n.center.x).collect();
        assert_eq!(xs, vec![0.0, 25.0, 50.0, 75.0, 100.0]);
    }
}

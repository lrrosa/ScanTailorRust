//! Zoom and pan of the main view, and drawing of images and shapes under a transform.

use eframe::egui::{
    self, Color32, Mesh, MouseWheelUnit, Painter, PointerButton, Pos2, Rect, Response, Shape,
    Stroke, Ui, pos2, vec2,
};
use scantailor_core::imageproc::{Affine2, PointF, RectF};

/// Scene to screen: `screen = scene * scale + (dx, dy)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xf {
    pub scale: f64,
    pub dx: f64,
    pub dy: f64,
}

impl Xf {
    /// Fits `scene` into `into`, centered, leaving `margin` points around it.
    pub fn fit(scene: &RectF, into: Rect, margin: f32) -> Xf {
        let scale = fit_scale(scene, into, margin);
        Self::centered(scale, scene.center(), into)
    }

    /// `center` (scene) at the center of `into`.
    fn centered(scale: f64, center: PointF, into: Rect) -> Xf {
        let c = into.center();
        Xf {
            scale,
            dx: c.x as f64 - center.x * scale,
            dy: c.y as f64 - center.y * scale,
        }
    }

    pub fn pos(&self, p: PointF) -> Pos2 {
        pos2(
            (p.x * self.scale + self.dx) as f32,
            (p.y * self.scale + self.dy) as f32,
        )
    }

    pub fn point(&self, p: Pos2) -> PointF {
        PointF::new(
            (p.x as f64 - self.dx) / self.scale,
            (p.y as f64 - self.dy) / self.scale,
        )
    }

    pub fn affine(&self) -> Affine2 {
        Affine2::scale(self.scale, self.scale).then(&Affine2::translate(self.dx, self.dy))
    }

    pub fn rect(&self, r: &RectF) -> Rect {
        Rect::from_two_pos(
            self.pos(PointF::new(r.x, r.y)),
            self.pos(PointF::new(r.right(), r.bottom())),
        )
    }
}

fn fit_scale(scene: &RectF, into: Rect, margin: f32) -> f64 {
    let w = (into.width() - 2.0 * margin).max(8.0) as f64;
    let h = (into.height() - 2.0 * margin).max(8.0) as f64;
    (w / scene.w.max(1e-6)).min(h / scene.h.max(1e-6))
}

/// Zoom and pan of the main view. It fits the scene until the user zooms or pans, and again
/// when something else is shown.
#[derive(Clone, Debug)]
pub struct ViewState {
    scale: f64,
    center: PointF,
    fit: bool,
    key: String,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            scale: 1.0,
            center: PointF::new(0.0, 0.0),
            fit: true,
            key: String::new(),
        }
    }
}

pub const FIT_MARGIN: f32 = 16.0;

impl ViewState {
    /// Fits the view when `key` (what is shown) changes.
    pub fn show(&mut self, key: String) {
        if self.key != key {
            self.key = key;
            self.fit = true;
        }
    }

    pub fn fit(&mut self) {
        self.fit = true;
    }

    /// Applies the mouse wheel (zoom around the pointer), dragging the background with the
    /// primary (without Ctrl, which draws fill zones) or middle button (pan) and double clicks
    /// (fit), and returns the transform.
    pub fn update(&mut self, ui: &Ui, bg: &Response, viewport: Rect, scene: &RectF) -> Xf {
        let fit = fit_scale(scene, viewport, FIT_MARGIN);
        if self.fit {
            self.scale = fit;
            self.center = scene.center();
        }
        if bg.contains_pointer()
            && let Some(p) = ui.input(|i| i.pointer.hover_pos())
        {
            let notches: f64 = ui.input(|i| {
                i.events
                    .iter()
                    .map(|e| match e {
                        egui::Event::MouseWheel { unit, delta, .. } => match unit {
                            MouseWheelUnit::Line => delta.y as f64,
                            MouseWheelUnit::Point => delta.y as f64 / 50.0,
                            MouseWheelUnit::Page => delta.y as f64 * 10.0,
                        },
                        _ => 0.0,
                    })
                    .sum()
            });
            if notches != 0.0 {
                let anchor = Xf::centered(self.scale, self.center, viewport).point(p);
                let scale =
                    (self.scale * 1.2f64.powf(notches)).clamp(fit * 0.25, (fit * 64.0).max(16.0));
                let c = viewport.center();
                self.center = PointF::new(
                    anchor.x - (p.x - c.x) as f64 / scale,
                    anchor.y - (p.y - c.y) as f64 / scale,
                );
                self.scale = scale;
                self.fit = false;
            }
        }
        let command = ui.input(|i| i.modifiers.command);
        if (bg.dragged_by(PointerButton::Primary) && !command)
            || bg.dragged_by(PointerButton::Middle)
        {
            let d = bg.drag_delta();
            if d != egui::Vec2::ZERO {
                self.center = PointF::new(
                    self.center.x - d.x as f64 / self.scale,
                    self.center.y - d.y as f64 / self.scale,
                );
                self.fit = false;
            }
        }
        if bg.double_clicked() {
            self.fit = true;
            self.scale = fit;
            self.center = scene.center();
        }
        Xf::centered(self.scale, self.center, viewport)
    }
}

/// Draws the part of an image texture inside `poly`, a convex polygon in pixels of the image
/// (`image_size`), mapped to the screen by `to_screen`.
pub fn paint_image(
    painter: &Painter,
    tex: egui::TextureId,
    image_size: (u32, u32),
    poly: &[PointF],
    to_screen: &Affine2,
    tint: Color32,
) {
    if poly.len() < 3 {
        return;
    }
    let (w, h) = (image_size.0.max(1) as f64, image_size.1.max(1) as f64);
    let mut mesh = Mesh::with_texture(tex);
    for &p in poly {
        let s = to_screen.map(p);
        mesh.vertices.push(egui::epaint::Vertex {
            pos: pos2(s.x as f32, s.y as f32),
            uv: pos2((p.x / w) as f32, (p.y / h) as f32),
            color: tint,
        });
    }
    for k in 1..poly.len() as u32 - 1 {
        mesh.add_triangle(0, k, k + 1);
    }
    painter.add(Shape::mesh(mesh));
}

/// A polygon (or polyline) given in scene coordinates.
pub fn paint_poly(painter: &Painter, pts: &[PointF], xf: &Affine2, stroke: Stroke, closed: bool) {
    let pts: Vec<Pos2> = pts
        .iter()
        .map(|&p| {
            let s = xf.map(p);
            pos2(s.x as f32, s.y as f32)
        })
        .collect();
    if closed {
        painter.add(Shape::closed_line(pts, stroke));
    } else {
        painter.add(Shape::line(pts, stroke));
    }
}

/// Diagonal lines `step` points apart over the inside of the polygon `pts` (on the screen), so
/// that what is under it still shows; only those that cross `clip` are drawn.
pub fn paint_hatch(painter: &Painter, pts: &[Pos2], clip: Rect, step: f32, stroke: Stroke) {
    for line in hatch(pts, clip, step) {
        painter.line_segment(line, stroke);
    }
}

/// The lines of [`paint_hatch`], along `x + y = k * step`.
fn hatch(pts: &[Pos2], clip: Rect, step: f32) -> Vec<[Pos2; 2]> {
    let shown = Rect::from_points(pts).intersect(clip);
    let mut lines = Vec::new();
    if pts.len() < 3 || !shown.is_positive() {
        return lines;
    }
    let first = ((shown.min.x + shown.min.y) / step).ceil() as i64;
    let last = ((shown.max.x + shown.max.y) / step).floor() as i64;
    for k in first..=last {
        let c = k as f32 * step;
        // Where the line crosses the sides of the polygon: inside between each two of them.
        let mut xs: Vec<f32> = Vec::new();
        for (i, a) in pts.iter().enumerate() {
            let b = pts[(i + 1) % pts.len()];
            let (da, db) = (a.x + a.y - c, b.x + b.y - c);
            if (da < 0.0) != (db < 0.0) {
                xs.push(a.x + (b.x - a.x) * (da / (da - db)));
            }
        }
        xs.sort_by(f32::total_cmp);
        let (pairs, _) = xs.as_chunks::<2>();
        lines.extend(pairs.iter().map(|x| x.map(|x| pos2(x, c - x))));
    }
    lines
}

/// The texts of a frame, and where they are on the screen, the topmost last.
#[cfg(test)]
pub fn texts_in(out: &egui::FullOutput) -> Vec<(String, Rect)> {
    fn collect(shape: &Shape, texts: &mut Vec<(String, Rect)>) {
        match shape {
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, texts)),
            Shape::Text(t) => {
                texts.push((t.galley.text().to_string(), t.visual_bounding_rect()));
            }
            _ => {}
        }
    }
    let mut texts = Vec::new();
    for s in &out.shapes {
        collect(&s.shape, &mut texts);
    }
    texts
}

/// The closed outlines of a frame, their corners on the screen and their color.
#[cfg(test)]
pub fn outlines_in(out: &egui::FullOutput) -> Vec<(Vec<Pos2>, Color32)> {
    fn collect(shape: &Shape, outlines: &mut Vec<(Vec<Pos2>, Color32)>) {
        match shape {
            Shape::Vec(shapes) => shapes.iter().for_each(|s| collect(s, outlines)),
            Shape::Path(p) if p.closed => {
                if let egui::epaint::ColorMode::Solid(color) = p.stroke.color {
                    outlines.push((p.points.clone(), color));
                }
            }
            _ => {}
        }
    }
    let mut outlines = Vec::new();
    for s in &out.shapes {
        collect(&s.shape, &mut outlines);
    }
    outlines
}

/// A triangle pointing right (a "run" icon) in the middle of `rect`. The default fonts have
/// no such glyph.
pub fn paint_play(painter: &Painter, rect: Rect, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height()) * 0.25;
    painter.add(Shape::convex_polygon(
        vec![
            pos2(c.x - s * 0.8, c.y - s),
            pos2(c.x + s, c.y),
            pos2(c.x - s * 0.8, c.y + s),
        ],
        color,
        Stroke::NONE,
    ));
}

/// A check mark `size` points wide around `c`.
pub fn paint_check(painter: &Painter, c: Pos2, size: f32, stroke: Stroke) {
    painter.add(Shape::line(
        vec![
            c + vec2(-0.45, 0.0) * size,
            c + vec2(-0.12, 0.32) * size,
            c + vec2(0.45, -0.32) * size,
        ],
        stroke,
    ));
}

/// Shortens `s` to `max` characters, with an ellipsis in the middle.
pub fn elide(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max.max(4) {
        return s.to_string();
    }
    let keep = max.max(4) - 1;
    let head = keep / 2;
    let tail = keep - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The corners of a rectangle, clockwise from the top left.
pub fn rect_poly(r: &RectF) -> Vec<PointF> {
    r.corners().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elide_keeps_both_ends() {
        assert_eq!(elide("short.tif", 20), "short.tif");
        let e = elide("a_very_long_file_name_0001.tif", 12);
        assert_eq!(e.chars().count(), 12);
        assert!(e.starts_with("a_ver") && e.ends_with(".tif") && e.contains('…'));
    }

    #[test]
    fn hatches_fill_the_inside_of_a_polygon() {
        let all = Rect::from_min_max(pos2(-100.0, -100.0), pos2(200.0, 200.0));
        // A square with a notch cut out of its right side.
        let pts = [
            pos2(0.0, 0.0),
            pos2(100.0, 0.0),
            pos2(100.0, 40.0),
            pos2(50.0, 40.0),
            pos2(50.0, 60.0),
            pos2(100.0, 60.0),
            pos2(100.0, 100.0),
            pos2(0.0, 100.0),
        ];
        let lines = hatch(&pts, all, 10.0);
        assert!(lines.len() > 15, "{}", lines.len());
        for [a, b] in &lines {
            assert!((a.x + a.y - b.x - b.y).abs() < 1e-3);
            let m = a.lerp(*b, 0.5);
            assert!((0.0..=100.0).contains(&m.x) && (0.0..=100.0).contains(&m.y));
            assert!(!(m.x > 50.5 && m.y > 40.5 && m.y < 59.5), "{a:?} {b:?}");
        }
        // One diagonal goes in and out of the notch: two lines.
        let split = lines
            .iter()
            .filter(|[a, _]| (a.x + a.y - 130.0).abs() < 1e-3);
        assert_eq!(split.count(), 2);
        // Zoomed far in, only the lines on screen.
        let far = pts.map(|p| pos2(p.x * 1e4, p.y * 1e4));
        assert!(hatch(&far, all, 10.0).len() <= 41);
        assert!(hatch(&pts[..2], all, 10.0).is_empty());
    }

    #[test]
    fn fit_centers_the_scene() {
        let scene = RectF::new(10.0, 20.0, 100.0, 50.0);
        let into = Rect::from_min_max(pos2(0.0, 0.0), pos2(232.0, 432.0));
        let xf = Xf::fit(&scene, into, 16.0);
        assert!((xf.scale - 2.0).abs() < 1e-9);
        let c = xf.pos(scene.center());
        assert!((c.x - 116.0).abs() < 1e-3 && (c.y - 216.0).abs() < 1e-3);
        let back = xf.point(c);
        assert!((back.x - 60.0).abs() < 1e-6 && (back.y - 45.0).abs() < 1e-6);
        let a = xf.affine().map(PointF::new(10.0, 20.0));
        let p = xf.pos(PointF::new(10.0, 20.0));
        assert!((a.x as f32 - p.x).abs() < 1e-3 && (a.y as f32 - p.y).abs() < 1e-3);
    }
}

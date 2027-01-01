//! The main view: the current image or page of a stage, zoom and pan, and the handles that
//! edit it (split lines, deskew rotation, content box, zones of the output).

use std::sync::Arc;

use eframe::egui::{
    self, Align2, Color32, CursorIcon, FontId, Id, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, pos2,
    vec2,
};
use scantailor_core::imageproc::dewarp::geom::V2;
use scantailor_core::imageproc::dewarp::model::Curve;
use scantailor_core::imageproc::dewarp::surface::{CylindricalSurfaceDewarper, State};
use scantailor_core::imageproc::{Affine2, PointF, RectF};
use scantailor_core::project::{FillZone, OcrIgnoreZone, OcrZone, PictureZone};
use scantailor_core::stages::dewarp::Dewarping;
use scantailor_core::{
    CutLine, DewarpCurves, DewarpMode, Orientation, OutputImage, PageId, PageOverrides,
    PictureZoneKind, SplitLayout,
};

use crate::doc::{Doc, ZoneList, ZoneTool};
use crate::i18n::{self, tr};
use crate::scene::{
    self, BW_ZONE, CONTENT, CURVE, FILL_ZONE, OCR_ZONE, PICTURE_ZONE, SPLIT, Scene, TEXT_ZONE,
};
use crate::stage::Stage;
use crate::view::{Xf, paint_hatch};
use crate::worker::Workers;

/// Shows the main view of `stage` for the current page.
pub fn main_view(ui: &mut Ui, doc: &mut Doc, stage: Stage, workers: &Workers) {
    let rect = ui.available_rect_before_wrap();
    let bg = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, Color32::from_gray(38));

    let entry = doc.current;
    let idx = entry.image;
    let Some(scene) = scene::scene_for(doc, entry, stage) else {
        let st = &doc.images[idx];
        let text = match &st.error {
            Some(e) => tr!("Cannot process this image:\n{error}", error = e),
            None if doc.is_busy(idx) => tr!("Loading…").to_string(),
            None => tr!("Waiting…").to_string(),
        };
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(15.0),
            Color32::from_gray(200),
        );
        return;
    };
    let key = if stage.per_image() {
        format!("{stage:?} {idx}")
    } else {
        format!("{stage:?} {entry}")
    };
    doc.view.show(key);
    let xf = doc.view.update(ui, &bg, rect, &scene.rect);

    if stage == Stage::Output {
        output_view(ui, doc, &scene, &xf, rect, workers);
        return;
    }
    let st = &doc.images[idx];
    let tex = st.view.as_ref().or(st.thumb.as_ref());
    scene::paint_scene(&painter, &scene, tex, &xf);

    match stage {
        Stage::Split => split_handles(ui, doc, idx, &scene, &xf),
        Stage::Deskew => deskew_view(ui, doc, entry, &scene, &xf, rect),
        Stage::Content => content_handles(ui, doc, entry, &scene, &xf),
        _ => scene::paint_overlays(&painter, doc, stage, entry, &scene, &xf, false),
    }
    if !stage.per_image() && doc.display_page(entry).is_some() && !doc.is_analyzed(idx) {
        badge(&painter, rect, tr!("Updating…"));
    }
}

fn badge(painter: &egui::Painter, rect: Rect, text: &str) {
    let pos = rect.left_top() + vec2(10.0, 10.0);
    let galley = painter.layout_no_wrap(text.into(), FontId::proportional(13.0), Color32::WHITE);
    let r = Rect::from_min_size(pos, galley.size()).expand(5.0);
    painter.rect_filled(r, 4.0, Color32::from_black_alpha(170));
    painter.galley(pos, galley, Color32::WHITE);
}

// ---- stage 2 ---------------------------------------------------------------------------------

fn split_handles(ui: &Ui, doc: &mut Doc, idx: usize, scene: &Scene, xf: &Xf) {
    let painter = ui.painter_at(ui.clip_rect());
    let entry = doc.current;
    scene::paint_overlays(&painter, doc, Stage::Split, entry, scene, xf, false);
    let Some(layout) = doc.split_of(idx) else {
        return;
    };
    if layout == SplitLayout::SinglePageUncut {
        return;
    }
    let (w, h) = (scene.rect.w, scene.rect.h);
    let mut lines = cut_lines(&layout);
    let base = cut_lines(&doc.live.split_base.unwrap_or(layout));
    let press = ui.input(|i| i.pointer.press_origin());
    let frac = |x: f32| (xf.point(pos2(x, 0.0)).x / w).clamp(0.0, 1.0);
    let (mut changed, mut stopped) = (false, false);
    for (k, line) in lines.iter_mut().enumerate() {
        let top = xf.pos(PointF::new(line.top * w, 0.0));
        let bottom = xf.pos(PointF::new(line.bottom * w, h));
        let id = Id::unique(("split handle", k));
        let body = ui
            .interact(
                Rect::from_two_pos(top, bottom).expand2(vec2(7.0, 0.0)),
                id.with("body"),
                Sense::drag(),
            )
            .on_hover_cursor(CursorIcon::ResizeHorizontal);
        let ends: Vec<egui::Response> = [top, bottom]
            .iter()
            .enumerate()
            .map(|(e, &p)| {
                ui.interact(
                    Rect::from_center_size(p, vec2(20.0, 20.0)),
                    id.with(("end", e)),
                    Sense::drag(),
                )
                .on_hover_cursor(CursorIcon::ResizeHorizontal)
            })
            .collect();
        if ends[0].dragged()
            && let Some(p) = ends[0].interact_pointer_pos()
        {
            line.top = frac(p.x);
            changed = true;
        } else if ends[1].dragged()
            && let Some(p) = ends[1].interact_pointer_pos()
        {
            line.bottom = frac(p.x);
            changed = true;
        } else if body.dragged()
            && let (Some(p), Some(o)) = (body.interact_pointer_pos(), press)
        {
            doc.live.split_base.get_or_insert(layout);
            let b = base[k];
            let dx = (p.x - o.x) as f64 / xf.scale / w;
            let dx = dx.clamp(-b.top.min(b.bottom), 1.0 - b.top.max(b.bottom));
            line.top = b.top + dx;
            line.bottom = b.bottom + dx;
            changed = true;
        }
        stopped |= body.drag_stopped() || ends.iter().any(|r| r.drag_stopped());
        let hot =
            body.hovered() || body.dragged() || ends.iter().any(|r| r.hovered() || r.dragged());
        for p in [top, bottom] {
            painter.circle_filled(p, if hot { 8.0 } else { 6.0 }, SPLIT);
            painter.circle_stroke(
                p,
                if hot { 8.0 } else { 6.0 },
                Stroke::new(1.5, Color32::WHITE),
            );
        }
    }
    if changed {
        // Keep a page between the lines and on either side of a split line, so that the cut
        // passes `SplitLayout::check`.
        const GAP: f64 = 0.01;
        let new = match layout {
            SplitLayout::SinglePageCut { .. } => {
                let (mut l, mut r) = (lines[0], lines[1]);
                r.top = r.top.max(GAP);
                r.bottom = r.bottom.max(GAP);
                l.top = l.top.min(r.top - GAP);
                l.bottom = l.bottom.min(r.bottom - GAP);
                SplitLayout::SinglePageCut { left: l, right: r }
            }
            _ => {
                let mut s = lines[0];
                s.top = s.top.clamp(GAP, 1.0 - GAP);
                s.bottom = s.bottom.clamp(GAP, 1.0 - GAP);
                SplitLayout::TwoPages { split: s }
            }
        };
        doc.live.split = Some((idx, new));
    }
    if stopped {
        doc.live.split_base = None;
        if let Some((i, s)) = doc.live.split.take() {
            doc.update_image(i, |o| o.split = Some(s));
        }
    }
}

fn cut_lines(layout: &SplitLayout) -> Vec<CutLine> {
    match *layout {
        SplitLayout::SinglePageUncut => vec![],
        SplitLayout::SinglePageCut { left, right } => vec![left, right],
        SplitLayout::TwoPages { split } => vec![split],
    }
}

// ---- stage 3 ---------------------------------------------------------------------------------

fn deskew_view(ui: &Ui, doc: &mut Doc, id: PageId, scene: &Scene, xf: &Xf, viewport: Rect) {
    let painter = ui.painter_at(viewport);
    // A grid to judge straight lines against.
    let grid = Stroke::new(1.0, Color32::from_rgba_unmultiplied(80, 140, 255, 70));
    let step = 40.0;
    let c = xf.pos(PointF::new(0.0, 0.0));
    let mut x = c.x - ((c.x - viewport.left()) / step).floor() * step;
    while x < viewport.right() {
        painter.vline(x, viewport.y_range(), grid);
        x += step;
    }
    let mut y = c.y - ((c.y - viewport.top()) / step).floor() * step;
    while y < viewport.bottom() {
        painter.hline(viewport.x_range(), y, grid);
        y += step;
    }

    let committed = doc.committed_rotation(id).unwrap_or(0.0);
    let live = doc.rotation_of(id).unwrap_or(committed);
    let shown = xf.rect(&scene.rect);
    let radius = (shown.width() * 0.5)
        .min(viewport.width() * 0.5 - 30.0)
        .max(60.0);
    let turn = (live - committed).to_radians() as f32;
    let mut stopped = false;
    for (k, dir) in [(0, 1.0f32), (1, -1.0f32)] {
        let pos = c + vec2(dir * radius * turn.cos(), dir * radius * turn.sin());
        let r = ui
            .interact(
                Rect::from_center_size(pos, vec2(22.0, 22.0)),
                Id::unique(("rotation handle", k)),
                Sense::drag(),
            )
            .on_hover_cursor(CursorIcon::Grab);
        if r.dragged()
            && let Some(p) = r.interact_pointer_pos()
        {
            let angle_of = |q: egui::Pos2| {
                let v = (q - c) * dir;
                (v.y as f64).atan2(v.x as f64).to_degrees()
            };
            let phi = angle_of(p);
            let press = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
            let (a0, phi0) = *doc
                .live
                .rotation_origin
                .get_or_insert((live, angle_of(press)));
            let angle = (a0 + phi - phi0).clamp(-45.0, 45.0);
            doc.live.rotation = Some((id, angle));
        }
        stopped |= r.drag_stopped();
        let hot = r.hovered() || r.dragged();
        painter.line_segment([c, pos], Stroke::new(1.0, Color32::from_white_alpha(120)));
        painter.circle_filled(pos, if hot { 10.0 } else { 8.0 }, SPLIT);
        painter.circle_stroke(
            pos,
            if hot { 10.0 } else { 8.0 },
            Stroke::new(1.5, Color32::WHITE),
        );
    }
    if stopped {
        doc.live.rotation_origin = None;
        if let Some((p, a)) = doc.live.rotation.take()
            && p == id
        {
            let a = (a * 100.0).round() / 100.0;
            doc.update_page(id, |o| o.rotation = Some(a));
        }
    }
    let galley = painter.layout_no_wrap(
        format!("{}°", i18n::signed(live, 2)),
        FontId::proportional(14.0),
        Color32::WHITE,
    );
    let handle = c + vec2(radius * turn.cos(), radius * turn.sin());
    let r = Rect::from_center_size(handle + vec2(0.0, -26.0), galley.size()).expand(4.0);
    painter.rect_filled(r, 4.0, Color32::from_black_alpha(170));
    painter.galley(r.min + vec2(4.0, 4.0), galley, Color32::WHITE);
}

// ---- stage 4 ---------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Zone {
    Move,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Zone {
    fn cursor(self) -> CursorIcon {
        match self {
            Zone::Move => CursorIcon::Move,
            Zone::Left | Zone::Right => CursorIcon::ResizeHorizontal,
            Zone::Top | Zone::Bottom => CursorIcon::ResizeVertical,
            Zone::TopLeft | Zone::BottomRight => CursorIcon::ResizeNwSe,
            Zone::TopRight | Zone::BottomLeft => CursorIcon::ResizeNeSw,
        }
    }

    /// Moves the edges this zone stands for by `(dx, dy)`.
    fn apply(self, r: RectF, dx: f64, dy: f64, page: &RectF) -> RectF {
        let (mut l, mut t, mut rr, mut b) = (r.x, r.y, r.right(), r.bottom());
        let left = matches!(self, Zone::Left | Zone::TopLeft | Zone::BottomLeft);
        let right = matches!(self, Zone::Right | Zone::TopRight | Zone::BottomRight);
        let top = matches!(self, Zone::Top | Zone::TopLeft | Zone::TopRight);
        let bottom = matches!(self, Zone::Bottom | Zone::BottomLeft | Zone::BottomRight);
        const MIN: f64 = 8.0;
        if self == Zone::Move {
            let dx = dx.clamp(page.x - l, page.right() - rr);
            let dy = dy.clamp(page.y - t, page.bottom() - b);
            return RectF::new(l + dx, t + dy, r.w, r.h);
        }
        if left {
            l = (l + dx).clamp(page.x, rr - MIN);
        }
        if right {
            rr = (rr + dx).clamp(l + MIN, page.right());
        }
        if top {
            t = (t + dy).clamp(page.y, b - MIN);
        }
        if bottom {
            b = (b + dy).clamp(t + MIN, page.bottom());
        }
        RectF::from_ltrb(l, t, rr, b)
    }
}

fn content_handles(ui: &Ui, doc: &mut Doc, id: PageId, scene: &Scene, xf: &Xf) {
    let painter = ui.painter_at(ui.clip_rect());
    let Some(r) = scene::content_box_of(doc, id) else {
        painter.text(
            xf.rect(&scene.rect).center(),
            Align2::CENTER_CENTER,
            tr!("No content (blank page)"),
            FontId::proportional(15.0),
            Color32::from_gray(80),
        );
        return;
    };
    let sr = xf.rect(&r);
    // Dim what is outside the content.
    let outside = Color32::from_black_alpha(60);
    let full = xf.rect(&scene.rect);
    for band in [
        Rect::from_min_max(full.min, pos2(full.max.x, sr.min.y)),
        Rect::from_min_max(pos2(full.min.x, sr.max.y), full.max),
        Rect::from_min_max(pos2(full.min.x, sr.min.y), pos2(sr.min.x, sr.max.y)),
        Rect::from_min_max(pos2(sr.max.x, sr.min.y), pos2(full.max.x, sr.max.y)),
    ] {
        if band.is_positive() {
            painter.rect_filled(band, 0.0, outside);
        }
    }
    const H: f32 = 7.0;
    let zones = [
        (Zone::Move, sr.shrink(H)),
        (
            Zone::Left,
            Rect::from_min_max(
                pos2(sr.left() - H, sr.top() + H),
                pos2(sr.left() + H, sr.bottom() - H),
            ),
        ),
        (
            Zone::Right,
            Rect::from_min_max(
                pos2(sr.right() - H, sr.top() + H),
                pos2(sr.right() + H, sr.bottom() - H),
            ),
        ),
        (
            Zone::Top,
            Rect::from_min_max(
                pos2(sr.left() + H, sr.top() - H),
                pos2(sr.right() - H, sr.top() + H),
            ),
        ),
        (
            Zone::Bottom,
            Rect::from_min_max(
                pos2(sr.left() + H, sr.bottom() - H),
                pos2(sr.right() - H, sr.bottom() + H),
            ),
        ),
        (
            Zone::TopLeft,
            Rect::from_center_size(sr.left_top(), vec2(2.0 * H, 2.0 * H)),
        ),
        (
            Zone::TopRight,
            Rect::from_center_size(sr.right_top(), vec2(2.0 * H, 2.0 * H)),
        ),
        (
            Zone::BottomLeft,
            Rect::from_center_size(sr.left_bottom(), vec2(2.0 * H, 2.0 * H)),
        ),
        (
            Zone::BottomRight,
            Rect::from_center_size(sr.right_bottom(), vec2(2.0 * H, 2.0 * H)),
        ),
    ];
    let page = scene.rect;
    let press = ui.input(|i| i.pointer.press_origin());
    let mut new = None;
    let mut stopped = false;
    let mut hot = false;
    for (zone, zr) in zones {
        let resp = ui
            .interact(zr, Id::unique(("content handle", zone)), Sense::drag())
            .on_hover_cursor(zone.cursor());
        if resp.dragged()
            && let (Some(p), Some(o)) = (resp.interact_pointer_pos(), press)
        {
            let base = *doc.live.content_base.get_or_insert(r);
            let d = p - o;
            new = Some(zone.apply(base, d.x as f64 / xf.scale, d.y as f64 / xf.scale, &page));
        }
        stopped |= resp.drag_stopped();
        hot |= resp.hovered() || resp.dragged();
    }
    if let Some(n) = new {
        doc.live.content = Some((id, n));
    }
    let shown = xf.rect(&scene::content_box_of(doc, id).unwrap_or(r));
    painter.rect_stroke(
        shown,
        0.0,
        Stroke::new(if hot { 2.5 } else { 2.0 }, CONTENT),
        StrokeKind::Middle,
    );
    for c in [
        shown.left_top(),
        shown.right_top(),
        shown.left_bottom(),
        shown.right_bottom(),
    ] {
        painter.rect_filled(Rect::from_center_size(c, vec2(9.0, 9.0)), 1.0, CONTENT);
    }
    if stopped {
        doc.live.content_base = None;
        if let Some((p, b)) = doc.live.content.take()
            && p == id
        {
            doc.update_page(id, |o| {
                o.content_box = Some([b.x, b.y, b.w, b.h]);
                o.blank = false;
                o.full_page = false;
            });
        }
    }
}

// ---- stage 6 ---------------------------------------------------------------------------------

fn output_view(ui: &Ui, doc: &mut Doc, scene: &Scene, xf: &Xf, viewport: Rect, workers: &Workers) {
    let painter = ui.painter_at(viewport);
    let id = doc.current;
    // The resolution at which a preview pixel is about a screen pixel, but at least 300 DPI
    // (or the output resolution): binarization at a low resolution would look different.
    let out = doc.project.options.output.dpi.max();
    let work_dpi = doc
        .images
        .get(id.image)
        .and_then(|s| s.display.as_ref())
        .map_or(out, |a| a.work_dpi) as f64;
    let ppp = ui.ctx().pixels_per_point() as f64;
    let wanted = (xf.scale * ppp * work_dpi).ceil() as u32;
    let wanted = wanted.div_ceil(50) * 50;
    let max_side = ui.ctx().input(|i| i.max_texture_side) as u32;
    doc.schedule_preview(workers, wanted.max(out.min(300)), max_side);

    let page = xf.rect(&scene.rect);
    let ready = doc.preview.as_ref().filter(|p| p.id == id);
    match ready.and_then(|p| p.tex.as_ref()) {
        Some(tex) => {
            painter.rect_filled(page, 0.0, Color32::WHITE);
            painter.image(
                tex.id(),
                page,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            let st = &doc.images[id.image];
            scene::paint_scene(&painter, scene, st.view.as_ref().or(st.thumb.as_ref()), xf);
            painter.rect_filled(page, 0.0, Color32::from_white_alpha(140));
        }
    }
    painter.rect_stroke(
        page,
        0.0,
        Stroke::new(1.0, Color32::from_gray(120)),
        StrokeKind::Outside,
    );
    if let Some(e) = ready.and_then(|p| p.error.as_ref()) {
        badge(
            &painter,
            viewport,
            &tr!("Cannot render: {error}", error = e),
        );
    } else if ready.is_none_or(|p| p.tex.is_none() || p.is_pending()) {
        badge(&painter, viewport, tr!("Rendering…"));
    }
    let mode = doc
        .project
        .page_overrides(id)
        .dewarping
        .unwrap_or(doc.project.options.output.dewarping);
    if doc.live.edit_curves && mode == DewarpMode::Manual {
        curves_editor(ui, doc, &painter, scene, xf);
    } else {
        zones(ui, doc, &painter, scene, xf, viewport);
    }
}

/// The curves of the manual dewarping of the current page, over the page shown without it, with
/// the grid they make: their points dragged, added with Ctrl and a click on a curve, removed
/// with a right click.
fn curves_editor(ui: &Ui, doc: &mut Doc, painter: &egui::Painter, scene: &Scene, xf: &Xf) {
    let id = doc.current;
    let stored = doc.project.page_overrides(id).dewarp_curves.clone();
    let dragged = doc
        .live
        .curve_drag
        .as_ref()
        .filter(|d| d.0 == id)
        .map(|d| d.1.clone());
    let found = doc
        .preview
        .as_ref()
        .filter(|p| p.id == id)
        .and_then(|p| p.curves.clone());
    let Some(curves) = dragged.or(stored).or(found) else {
        return;
    };
    let o_to_s = scene.o_to_scene;
    let Some(s_to_o) = o_to_s.inverse() else {
        return;
    };
    let to_screen = |p: [f64; 2]| xf.pos(o_to_s.map(PointF::new(p[0], p[1])));
    let from_screen = |p: Pos2| {
        let q = s_to_o.map(xf.point(p));
        [q.x, q.y]
    };
    let model = curves.model();
    if let Some(m) = &model
        && let Ok(d) = CylindricalSurfaceDewarper::new(
            &m.top.polyline,
            &m.bottom.polyline,
            doc.project.options.output.depth_perception,
        )
    {
        // The grid of the page straightened: lines that come out level and upright.
        const N: usize = 16;
        let mut state = State::default();
        let mut rows = vec![Vec::new(); N + 1];
        let grid = Stroke::new(1.0, Color32::from_rgba_unmultiplied(0, 120, 255, 110));
        for j in 0..=N {
            let Ok(g) = d.map_generatrix(j as f64 / N as f64, &mut state) else {
                continue;
            };
            let column: Vec<Pos2> = (0..=N)
                .map(|i| {
                    let p = g.point_at(i as f64 / N as f64);
                    to_screen([p.x, p.y])
                })
                .collect();
            painter.add(egui::Shape::line(column.clone(), grid));
            for (row, p) in rows.iter_mut().zip(column) {
                row.push(p);
            }
        }
        for row in rows {
            painter.add(egui::Shape::line(row, grid));
        }
    }
    let color = if model.is_some() {
        CURVE
    } else {
        Color32::from_rgb(230, 40, 40)
    };
    let lines: Vec<Vec<Pos2>> = [&curves.top, &curves.bottom]
        .iter()
        .map(|pts| {
            let v: Vec<V2> = pts.iter().map(|&[x, y]| V2::new(x, y)).collect();
            Curve::through(&v)
                .polyline
                .iter()
                .map(|p| to_screen([p.x, p.y]))
                .collect()
        })
        .collect();
    for line in &lines {
        painter.add(egui::Shape::line(line.clone(), Stroke::new(2.0, color)));
    }

    let mut changed: Option<DewarpCurves> = None;
    let mut drag: Option<(DewarpCurves, usize, usize)> = None;
    let mut released = false;
    for (c, pts) in [&curves.top, &curves.bottom].into_iter().enumerate() {
        for (i, &p) in pts.iter().enumerate() {
            let at = to_screen(p);
            painter.circle(at, 5.0, Color32::WHITE, Stroke::new(2.0, color));
            let resp = ui
                .interact(
                    Rect::from_center_size(at, vec2(16.0, 16.0)),
                    Id::unique(("curve point", id, c, i)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(CursorIcon::Grab);
            if resp.dragged()
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut moved = curves.clone();
                let side = if c == 0 {
                    &mut moved.top
                } else {
                    &mut moved.bottom
                };
                side[i] = from_screen(pos);
                drag = Some((moved, c, i));
            }
            if resp.drag_stopped() {
                released = true;
            }
            if resp.secondary_clicked() && pts.len() > 2 {
                let mut fewer = curves.clone();
                let side = if c == 0 {
                    &mut fewer.top
                } else {
                    &mut fewer.bottom
                };
                side.remove(i);
                changed = Some(fewer);
            }
        }
    }
    if let Some((moved, c, i)) = drag {
        doc.live.curve_drag = Some((id, moved, c, i));
    }
    if released
        && let Some((page, moved, _, _)) = doc.live.curve_drag.take()
        && page == id
    {
        changed = Some(moved);
    }
    // Ctrl and a click near a curve: a point there, between the two it lies between.
    let (command, clicked, pos) = ui.input(|i| {
        (
            i.modifiers.command,
            i.pointer.primary_clicked(),
            i.pointer.interact_pos(),
        )
    });
    if command
        && clicked
        && let Some(pos) = pos
    {
        for (c, line) in lines.iter().enumerate() {
            let near = line
                .windows(2)
                .any(|s| distance_to_segment(pos, s[0], s[1]) < 8.0);
            if !near {
                continue;
            }
            let mut more = curves.clone();
            let side = if c == 0 {
                &mut more.top
            } else {
                &mut more.bottom
            };
            let p = from_screen(pos);
            // Along the curve, from its first point towards its last.
            let (a, b) = (side[0], side[side.len() - 1]);
            let along = |q: [f64; 2]| (q[0] - a[0]) * (b[0] - a[0]) + (q[1] - a[1]) * (b[1] - a[1]);
            let at = side
                .iter()
                .position(|&q| along(q) > along(p))
                .unwrap_or(side.len());
            side.insert(at.clamp(1, side.len() - 1), p);
            changed = Some(more);
            break;
        }
    }
    if let Some(curves) = changed {
        doc.update_page(id, |o| o.dewarp_curves = Some(curves));
    }
}

/// Picks the fill color of fill zone `n` of the current page from the page shown in `shown`
/// (the preview): where the next click is, or nothing with Esc.
fn pick_fill_color(
    ui: &Ui,
    doc: &mut Doc,
    n: usize,
    painter: &egui::Painter,
    shown: Rect,
    viewport: Rect,
) {
    let id = doc.current;
    badge(
        painter,
        viewport,
        tr!("Click the page to pick the fill color (Esc cancels)"),
    );
    let (clicked, pos) = ui.input(|i| (i.pointer.primary_clicked(), i.pointer.interact_pos()));
    if pos.is_some_and(|p| shown.contains(p)) {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
    }
    if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        doc.live.eyedropper = None;
        return;
    }
    let Some(pos) = pos.filter(|p| clicked && shown.contains(*p)) else {
        return;
    };
    let Some((image, dpi)) = doc
        .preview
        .as_ref()
        .filter(|p| p.id == id)
        .and_then(|p| Some((p.image.clone()?, p.dpi)))
    else {
        return;
    };
    let (w, h) = image.size();
    let uv = (pos - shown.min) / shown.size();
    let x = ((uv.x * w as f32) as u32).min(w.saturating_sub(1));
    let y = ((uv.y * h as f32) as u32).min(h.saturating_sub(1));
    // Half a millimeter around.
    let color = color_near(&image, x, y, (dpi / 50).max(1));
    doc.live.eyedropper = None;
    doc.update_page(id, |o| {
        if let Some(z) = o.fill_zones.get_mut(n) {
            z.color = color;
        }
    });
}

/// The color of `image` around `(x, y)`: the median of each channel within `radius` pixels, so
/// that a speck or a letter's edge does not change it.
fn color_near(image: &OutputImage, x: u32, y: u32, radius: u32) -> [u8; 3] {
    let (w, h) = image.size();
    if w == 0 || h == 0 {
        return FillZone::WHITE;
    }
    let (x0, y0) = (x.saturating_sub(radius), y.saturating_sub(radius));
    let (x1, y1) = ((x + radius).min(w - 1), (y + radius).min(h - 1));
    let mut channels: [Vec<u8>; 3] = Default::default();
    for yy in y0..=y1 {
        for xx in x0..=x1 {
            let c = match image {
                OutputImage::Rgb(i) => i.get(xx, yy),
                OutputImage::Gray(i) => [i.get(xx, yy); 3],
                OutputImage::Bilevel(i) => [if i.get(xx, yy) { 0 } else { 255 }; 3],
            };
            for (v, ch) in c.into_iter().zip(&mut channels) {
                ch.push(v);
            }
        }
    }
    channels.map(|mut ch| {
        ch.sort_unstable();
        ch[ch.len() / 2]
    })
}

/// The distance from `p` to the segment from `a` to `b`, in screen points.
fn distance_to_segment(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let t = if ab.length_sq() > 0.0 {
        ((p - a).dot(ab) / ab.length_sq()).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (a + ab * t - p).length()
}

/// How a zone is drawn: the color of its outline, and what is in it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    color: Color32,
    inside: Inside,
}

/// What is drawn in a zone. The page still shows under it, as the output does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Inside {
    Nothing,
    /// Lines across it: OCR does not read it.
    Hatching,
    /// An arrow that goes as its lines of text do, which this turn makes upright for OCR.
    Arrow(Orientation),
}

impl Look {
    const fn plain(color: Color32) -> Self {
        Self {
            color,
            inside: Inside::Nothing,
        }
    }

    const NOT_READ: Self = Self {
        color: OCR_ZONE,
        inside: Inside::Hatching,
    };

    const fn read(rotation: Orientation) -> Self {
        Self {
            color: OCR_ZONE,
            inside: Inside::Arrow(rotation),
        }
    }

    /// That of the zones `tool` draws.
    fn of_tool(tool: ZoneTool) -> Self {
        match tool {
            ZoneTool::Fill => Self::plain(FILL_ZONE),
            ZoneTool::Picture => Self::plain(PICTURE_ZONE),
            ZoneTool::Text => Self::plain(TEXT_ZONE),
            ZoneTool::OcrIgnore => Self::NOT_READ,
            ZoneTool::OcrUp => Self::read(Orientation::Right),
            ZoneTool::OcrDown => Self::read(Orientation::Left),
        }
    }
}

/// The outline of a zone, over what is in it.
fn paint_zone(painter: &egui::Painter, pts: Vec<Pos2>, look: Look) {
    let color = look.color;
    match look.inside {
        Inside::Nothing => {}
        Inside::Hatching => {
            let lines = Stroke::new(1.0, color.gamma_multiply(0.45));
            paint_hatch(painter, &pts, painter.clip_rect(), 9.0, lines);
        }
        Inside::Arrow(rotation) => {
            let area = Rect::from_points(&pts);
            let (along, side) = match rotation {
                Orientation::None => (vec2(1.0, 0.0), area.width()),
                Orientation::Right => (vec2(0.0, -1.0), area.height()),
                Orientation::UpsideDown => (vec2(-1.0, 0.0), area.width()),
                Orientation::Left => (vec2(0.0, 1.0), area.height()),
            };
            let arrow = along * (side * 0.6).min(80.0);
            painter.arrow(area.center() - arrow / 2.0, arrow, Stroke::new(2.0, color));
        }
    }
    painter.add(egui::Shape::closed_line(pts, Stroke::new(1.5, color)));
}

/// The zones of a page: the list each is in, its place there, its corners and its look.
fn zones_of(o: &PageOverrides) -> Vec<(ZoneList, usize, Vec<[f64; 2]>, Look)> {
    let fill = o.fill_zones.iter().enumerate();
    let pictures = o.picture_zones.iter().enumerate();
    let ignored = o.ocr_ignore_zones.iter().enumerate();
    let read = o.ocr_zones.iter().enumerate();
    let bw = o.bw_zones.iter().enumerate();
    fill.map(|(n, z)| {
        let look = Look::plain(FILL_ZONE);
        (ZoneList::Fill, n, z.polygon.clone(), look)
    })
    .chain(pictures.map(|(n, z)| {
        let look = Look::plain(match z.kind {
            PictureZoneKind::Picture => PICTURE_ZONE,
            PictureZoneKind::Text => TEXT_ZONE,
        });
        (ZoneList::Picture, n, z.polygon.clone(), look)
    }))
    .chain(ignored.map(|(n, z)| (ZoneList::OcrIgnore, n, z.polygon.clone(), Look::NOT_READ)))
    .chain(read.map(|(n, z)| (ZoneList::Ocr, n, z.polygon.clone(), Look::read(z.rotation))))
    .chain(bw.map(|(n, z)| {
        let look = Look::plain(BW_ZONE);
        (ZoneList::BlackWhite, n, z.polygon.clone(), look)
    }))
    .collect()
}

/// Adds a zone of what `tool` draws.
fn add_zone(o: &mut PageOverrides, tool: ZoneTool, polygon: Vec<[f64; 2]>) {
    let picture = |kind| PictureZone {
        polygon: polygon.clone(),
        kind,
    };
    match tool {
        ZoneTool::Fill => o.fill_zones.push(FillZone {
            polygon,
            color: FillZone::WHITE,
        }),
        ZoneTool::Picture => o.picture_zones.push(picture(PictureZoneKind::Picture)),
        ZoneTool::Text => o.picture_zones.push(picture(PictureZoneKind::Text)),
        ZoneTool::OcrIgnore => o.ocr_ignore_zones.push(OcrIgnoreZone { polygon }),
        ZoneTool::OcrUp | ZoneTool::OcrDown => o.ocr_zones.push(OcrZone {
            polygon,
            rotation: match tool {
                ZoneTool::OcrDown => Orientation::Left,
                _ => Orientation::Right,
            },
        }),
    }
}

fn remove_zone(o: &mut PageOverrides, list: ZoneList, n: usize) {
    fn remove<T>(zones: &mut Vec<T>, n: usize) {
        if n < zones.len() {
            zones.remove(n);
        }
    }
    match list {
        ZoneList::Fill => remove(&mut o.fill_zones, n),
        ZoneList::Picture => remove(&mut o.picture_zones, n),
        ZoneList::OcrIgnore => remove(&mut o.ocr_ignore_zones, n),
        ZoneList::Ocr => remove(&mut o.ocr_zones, n),
        ZoneList::BlackWhite => remove(&mut o.bw_zones, n),
    }
}

/// The corners of a zone.
fn polygon_mut(o: &mut PageOverrides, list: ZoneList, n: usize) -> Option<&mut Vec<[f64; 2]>> {
    match list {
        ZoneList::Fill => o.fill_zones.get_mut(n).map(|z| &mut z.polygon),
        ZoneList::Picture => o.picture_zones.get_mut(n).map(|z| &mut z.polygon),
        ZoneList::OcrIgnore => o.ocr_ignore_zones.get_mut(n).map(|z| &mut z.polygon),
        ZoneList::Ocr => o.ocr_zones.get_mut(n).map(|z| &mut z.polygon),
        ZoneList::BlackWhite => o.bw_zones.get_mut(n).map(|z| &mut z.polygon),
    }
}

/// Where the zones of a page are in the output shown. They are kept in deskewed page pixels,
/// before the dewarping, which takes their corners elsewhere: they are drawn there, and what is
/// pointed at on the page dewarped goes back to where it was before.
struct ZoneMap {
    /// The page rect of the output, in deskewed page pixels.
    page: RectF,
    /// The dewarping of the page shown, with the way from the page without it (from the corner
    /// of the page rect) to the original image, and back.
    dewarping: Option<(Arc<Dewarping>, Affine2, Affine2)>,
}

impl ZoneMap {
    /// That of the page `id` in `scene`, for the page rect `page`. Until its dewarped page is
    /// rendered, the page is shown without the dewarping, and so are its zones.
    fn new(doc: &Doc, id: PageId, page: RectF, scene: &Scene) -> Self {
        let shown = doc.preview.as_ref().filter(|p| p.id == id);
        let dewarping = shown.and_then(|p| p.dewarping.clone());
        let to_original = scene.o_to_scene.inverse();
        Self {
            page,
            dewarping: dewarping
                .zip(to_original)
                .map(|(d, to_original)| (d, to_original, scene.o_to_scene)),
        }
    }

    /// Output pixels of the dewarping to those of the scene, which shows them stretched to the
    /// page rect.
    fn stretch(&self, d: &Dewarping) -> (f64, f64) {
        let (w, h) = d.size();
        (self.page.w / w as f64, self.page.h / h as f64)
    }

    /// Where a point of the page (deskewed page pixels) takes effect, in the scene; as the core,
    /// where it is without the dewarping if that fails there.
    fn to_scene(&self, p: PointF) -> PointF {
        let flat = PointF::new(p.x - self.page.x, p.y - self.page.y);
        let Some((d, to_original, _)) = &self.dewarping else {
            return flat;
        };
        let (sx, sy) = self.stretch(d);
        d.original_to_output(to_original.map(flat))
            .map_or(flat, |q| PointF::new(q.x * sx, q.y * sy))
    }

    /// The point of the page (deskewed page pixels) that takes effect at a point of the scene.
    fn to_page(&self, p: PointF) -> PointF {
        let flat = self.dewarping.as_ref().and_then(|(d, _, from_original)| {
            let (sx, sy) = self.stretch(d);
            let original = d.output_to_original(PointF::new(p.x / sx, p.y / sy))?;
            Some(from_original.map(original))
        });
        let flat = flat.unwrap_or(p);
        PointF::new(flat.x + self.page.x, flat.y + self.page.y)
    }
}

/// The zones of the current page (filled, pictures, not read by OCR or read on their side, in a
/// black and white of their own), as polygons, where they take effect ([`ZoneMap`]): drawn,
/// removed with a right click; their corners shown near the pointer, dragged, removed with a
/// right click, and added with Ctrl and a click on a side. A new zone (of the kind of
/// `doc.zone_tool`) is a rectangle dragged with Ctrl held, or a polygon of corners clicked with
/// Ctrl held, closed by a click on its first corner or Enter (Esc drops it).
fn zones(ui: &Ui, doc: &mut Doc, painter: &egui::Painter, scene: &Scene, xf: &Xf, viewport: Rect) {
    let id = doc.current;
    let Some(plan) = doc.plan(id) else { return };
    let map = ZoneMap::new(doc, id, plan.page_rect, scene);
    // The page in the scene, where its rect starts at 0, 0.
    let sheet = RectF::new(0.0, 0.0, plan.page_rect.w, plan.page_rect.h);
    let to_screen = |p: PointF| xf.pos(map.to_scene(p));
    let outline = |polygon: &[[f64; 2]]| -> Vec<Pos2> {
        let corners = polygon.iter().map(|&[x, y]| PointF::new(x, y));
        corners.map(&to_screen).collect()
    };
    let from_screen = |p: Pos2| {
        let s = xf.point(p);
        map.to_page(PointF::new(
            s.x.clamp(0.0, sheet.w),
            s.y.clamp(0.0, sheet.h),
        ))
    };
    if doc.live.zone_drag.as_ref().is_some_and(|d| d.0 != id) {
        doc.live.zone_drag = None;
    }
    if doc.live.polygon.as_ref().is_some_and(|(p, _)| *p != id) {
        doc.live.polygon = None;
    }
    let po = doc.project.page_overrides(id);
    // The zone whose corner is dragged as moved.
    let mut all = zones_of(&po);
    if let Some((_, list, n, moved, _)) = &doc.live.zone_drag
        && let Some(z) = all.iter_mut().find(|z| z.0 == *list && z.1 == *n)
    {
        z.2 = moved.clone();
    }
    // The fill color of a zone picked from the page: the next click.
    if let Some((page, n)) = doc.live.eyedropper {
        if page == id {
            for (.., polygon, look) in &all {
                paint_zone(painter, outline(polygon), *look);
            }
            // The color is that of the page shown, wherever the dewarping took it from.
            pick_fill_color(ui, doc, n, painter, xf.rect(&sheet), viewport);
            return;
        }
        doc.live.eyedropper = None;
    }
    let (command, hover, origin) = ui.input(|i| {
        (
            i.modifiers.command,
            i.pointer.hover_pos(),
            i.pointer.press_origin(),
        )
    });
    let mut remove = None;
    let mut pick = None;
    let mut whiten = None;
    let mut changed: Option<(ZoneList, usize, Vec<[f64; 2]>)> = None;
    let mut drag = None;
    let mut released = false;
    for (list, n, polygon, look) in &all {
        let (list, n, color) = (*list, *n, look.color);
        let pts = outline(polygon);
        paint_zone(painter, pts.clone(), *look);
        let bounds = Rect::from_points(&pts);
        let shown = bounds.intersect(viewport);
        if !shown.is_positive() {
            continue;
        }
        let resp = ui
            .interact(shown, Id::unique(("zone", id, list, n)), Sense::click())
            .on_hover_text(tr!("Right click to remove this area"));
        resp.context_menu(|ui| {
            if ui.button(tr!("Remove this area")).clicked() {
                remove = Some((list, n));
                ui.close();
            }
            if list == ZoneList::Fill {
                if ui
                    .button(tr!("Pick the fill color from the page"))
                    .clicked()
                {
                    pick = Some(n);
                    ui.close();
                }
                let white = po
                    .fill_zones
                    .get(n)
                    .is_none_or(|z| z.color == FillZone::WHITE);
                if !white && ui.button(tr!("Fill with white")).clicked() {
                    whiten = Some(n);
                    ui.close();
                }
            }
        });
        // Its corners, near the pointer or while one is dragged.
        let dragging = doc
            .live
            .zone_drag
            .as_ref()
            .is_some_and(|d| d.1 == list && d.2 == n);
        let near = [hover, origin]
            .into_iter()
            .flatten()
            .any(|p| bounds.expand(12.0).contains(p));
        if !(near || dragging) {
            continue;
        }
        for (i, &at) in pts.iter().enumerate() {
            painter.rect(
                Rect::from_center_size(at, vec2(7.0, 7.0)),
                0.0,
                Color32::WHITE,
                Stroke::new(1.5, color),
                StrokeKind::Middle,
            );
            let resp = ui
                .interact(
                    Rect::from_center_size(at, vec2(14.0, 14.0)),
                    Id::unique(("zone corner", id, list, n, i)),
                    Sense::click_and_drag(),
                )
                .on_hover_cursor(CursorIcon::Grab);
            // With Ctrl held a drag draws a new zone.
            if resp.dragged()
                && !command
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let mut moved = polygon.clone();
                let p = from_screen(pos);
                moved[i] = [p.x, p.y];
                drag = Some((list, n, moved, i));
            }
            if resp.drag_stopped() {
                released = true;
            }
            if resp.secondary_clicked() && polygon.len() > 3 {
                let mut fewer = polygon.clone();
                fewer.remove(i);
                changed = Some((list, n, fewer));
            }
        }
    }
    if let Some((list, n, moved, i)) = drag {
        doc.live.zone_drag = Some((id, list, n, moved, i));
    }
    if released
        && let Some((page, list, n, moved, _)) = doc.live.zone_drag.take()
        && page == id
    {
        changed = Some((list, n, moved));
    }

    // Clicks: the corners of a new polygon, or with Ctrl a corner on the side of a zone.
    let tool = doc.zone_tool;
    let (clicked, pos, enter) = ui.input(|i| {
        (
            i.pointer.primary_clicked(),
            i.pointer.interact_pos(),
            i.key_pressed(egui::Key::Enter),
        )
    });
    let escape = doc.live.polygon.is_some()
        && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if escape {
        doc.live.polygon = None;
    }
    let mut closed = None;
    if clicked && let Some(pos) = pos.filter(|p| viewport.contains(*p)) {
        if let Some((_, corners)) = &mut doc.live.polygon {
            let first = to_screen(corners[0]);
            if corners.len() >= 3 && (pos - first).length() < 8.0 {
                closed = doc.live.polygon.take().map(|(_, c)| c);
            } else {
                corners.push(from_screen(pos));
            }
        } else if command {
            let side = all.iter().find_map(|(list, n, polygon, _)| {
                let pts = outline(polygon);
                // Not on a corner, which is there already.
                if pts.iter().any(|&c| (c - pos).length() < 8.0) {
                    return None;
                }
                (0..pts.len())
                    .find(|&k| distance_to_segment(pos, pts[k], pts[(k + 1) % pts.len()]) < 8.0)
                    .map(|k| (*list, *n, polygon, k))
            });
            match side {
                Some((list, n, polygon, k)) => {
                    let mut more = polygon.clone();
                    let p = from_screen(pos);
                    more.insert(k + 1, [p.x, p.y]);
                    changed = Some((list, n, more));
                }
                None => doc.live.polygon = Some((id, vec![from_screen(pos)])),
            }
        }
    }
    if enter && doc.live.polygon.as_ref().is_some_and(|(_, c)| c.len() >= 3) {
        closed = doc.live.polygon.take().map(|(_, c)| c);
    }
    if let Some((_, corners)) = &doc.live.polygon {
        let mut pts: Vec<Pos2> = corners.iter().map(|&p| to_screen(p)).collect();
        pts.extend(hover.filter(|p| viewport.contains(*p)));
        painter.add(egui::Shape::line(
            pts.clone(),
            Stroke::new(1.5, Look::of_tool(tool).color),
        ));
        painter.circle(
            pts[0],
            5.0,
            Color32::WHITE,
            Stroke::new(1.5, Look::of_tool(tool).color),
        );
    }
    if let Some(corners) = closed {
        let polygon: Vec<[f64; 2]> = corners.iter().map(|p| [p.x, p.y]).collect();
        doc.update_page(id, |o| add_zone(o, tool, polygon));
    }
    if let Some(n) = pick {
        doc.live.eyedropper = Some((id, n));
        doc.live.polygon = None;
    }
    if let Some(n) = whiten {
        doc.update_page(id, |o| {
            if let Some(z) = o.fill_zones.get_mut(n) {
                z.color = FillZone::WHITE;
            }
        });
    }
    if let Some((list, n)) = remove {
        doc.update_page(id, |o| remove_zone(o, list, n));
    } else if let Some((list, n, polygon)) = changed {
        doc.update_page(id, |o| {
            if let Some(corners) = polygon_mut(o, list, n) {
                *corners = polygon;
            }
        });
    }

    // A rectangle dragged with Ctrl held.
    let (down, released) = ui.input(|i| (i.pointer.primary_down(), i.pointer.primary_released()));
    if command
        && down
        && doc.live.zone_drag.is_none()
        && let (Some(o), Some(p)) = (origin, pos)
        && viewport.contains(o)
    {
        doc.live.fill = Some((id, from_screen(o), from_screen(p)));
    }
    if let Some((page, a, b)) = doc.live.fill {
        if page != id {
            doc.live.fill = None;
            return;
        }
        let r = Rect::from_two_pos(to_screen(a), to_screen(b));
        if tool == ZoneTool::Fill {
            painter.rect_filled(r, 0.0, Color32::from_white_alpha(120));
        }
        let corners = vec![
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
        ];
        paint_zone(painter, corners, Look::of_tool(tool));
        if released || !down {
            doc.live.fill = None;
            // A rectangle on the page as it is shown.
            let (a, b) = (map.to_scene(a), map.to_scene(b));
            let zone = RectF::from_ltrb(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
                .intersect(&sheet);
            // Less than about 2 screen pixels: a click, not an area.
            if zone.w * xf.scale >= 2.0 && zone.h * xf.scale >= 2.0 {
                let corners = zone.corners().map(|p| map.to_page(p));
                let corners = corners.iter().map(|p| [p.x, p.y]).collect();
                doc.update_page(id, |o| add_zone(o, tool, corners));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput};
    use scantailor_core::io::{OutputImage, TiffCompression, save_image};
    use scantailor_core::{
        Accelerator, BwZone, Dpi, OutputFormat, OutputStatus, ProcessingOptions, Project, sample,
    };

    use super::*;
    use crate::doc::Pick;
    use crate::view::{FIT_MARGIN, outlines_in, texts_in};
    use crate::worker::{BatchPages, Phase};

    /// The zones of every list are told apart, changed and removed in it.
    #[test]
    fn zones_of_every_list() {
        let polygon = vec![[10.0, 10.0], [90.0, 10.0], [90.0, 40.0]];
        let mut o = PageOverrides::default();
        for tool in [
            ZoneTool::Fill,
            ZoneTool::Picture,
            ZoneTool::Text,
            ZoneTool::OcrIgnore,
            ZoneTool::OcrUp,
            ZoneTool::OcrDown,
        ] {
            add_zone(&mut o, tool, polygon.clone());
            let drawn = zones_of(&o).iter().any(|z| z.3 == Look::of_tool(tool));
            assert!(drawn, "{tool:?}");
        }
        let turns: Vec<_> = o.ocr_zones.iter().map(|z| z.rotation).collect();
        assert_eq!(turns, [Orientation::Right, Orientation::Left]);
        o.bw_zones.push(BwZone {
            polygon,
            threshold_adjustment: Some(60),
            despeckle: None,
        });
        let zones = zones_of(&o);
        let colors: Vec<Color32> = zones.iter().map(|z| z.3.color).collect();
        assert_eq!(
            colors,
            [
                FILL_ZONE,
                PICTURE_ZONE,
                TEXT_ZONE,
                OCR_ZONE,
                OCR_ZONE,
                OCR_ZONE,
                BW_ZONE
            ]
        );
        for (i, (list, n, ..)) in zones.iter().enumerate() {
            polygon_mut(&mut o, *list, *n).unwrap()[0] = [i as f64, 0.0];
        }
        for (i, (.., corners, _)) in zones_of(&o).iter().enumerate() {
            assert_eq!(corners[0], [i as f64, 0.0]);
        }
        for (list, n, ..) in zones.iter().rev() {
            remove_zone(&mut o, *list, *n);
        }
        assert_eq!(o, PageOverrides::default());
    }

    /// A project with one analyzed spread, shown in a headless egui context.
    struct Fixture {
        ctx: Context,
        doc: Doc,
        workers: Workers,
        /// Where the last frame put the main view.
        view: Rect,
        /// The texts of the last frame, and where they are.
        texts: Vec<(String, Rect)>,
        /// The outlines of the last frame: their corners and their color.
        outlines: Vec<(Vec<Pos2>, Color32)>,
        dir: PathBuf,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn fixture(name: &str) -> Fixture {
        fixture_with(name, 1)
    }

    /// `images` copies of the spread, of which only the first is analyzed.
    fn fixture_with(name: &str, images: usize) -> Fixture {
        let img = OutputImage::Gray(sample::spread(150, 1.5, false).to_gray());
        fixture_of(name, &img, images)
    }

    /// `images` copies of `img`, at 150 DPI, of which only the first is analyzed.
    fn fixture_of(name: &str, img: &OutputImage, images: usize) -> Fixture {
        let dir = std::env::temp_dir().join(format!("st-gui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<PathBuf> = (0..images)
            .map(|i| {
                let path = match i {
                    0 => dir.join("spread.png"),
                    _ => dir.join(format!("spread{i}.png")),
                };
                save_image(
                    img,
                    &path,
                    OutputFormat::Png,
                    Dpi::square(150),
                    TiffCompression::Lzw,
                )
                .unwrap();
                path
            })
            .collect();
        let accel = Arc::new(Accelerator::cpu());
        let mut project = Project::new(&paths, &dir.join("out"), ProcessingOptions::default());
        assert!(project.analyze(&accel, Some(&[0]), false, 1).is_empty());
        let ctx = Context::default();
        let workers = Workers::new(ctx.clone(), accel, 1);
        Fixture {
            doc: Doc::new(project, None, 1),
            ctx,
            workers,
            view: Rect::NOTHING,
            texts: Vec::new(),
            outlines: Vec::new(),
            dir,
        }
    }

    fn button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    impl Fixture {
        fn frame(&mut self, stage: Stage, events: Vec<Event>) {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 700.0))),
                events,
                ..Default::default()
            };
            let (doc, workers, view) = (&mut self.doc, &self.workers, &mut self.view);
            let out = self.ctx.run_ui(input, |ui| {
                *view = ui.available_rect_before_wrap();
                main_view(ui, doc, stage, workers);
            });
            self.texts = texts_in(&out);
            self.outlines = outlines_in(&out);
            out.drop_without_applying_deltas();
        }

        /// Presses the primary button at `from`, moves to `to` in a few steps, releases it.
        fn drag(&mut self, stage: Stage, from: Pos2, to: Pos2) {
            self.frame(stage, vec![Event::PointerMoved(from)]);
            self.frame(stage, vec![button(from, true)]);
            for k in 1..=4 {
                let p = from + (to - from) * (k as f32 / 4.0);
                self.frame(stage, vec![Event::PointerMoved(p)]);
            }
            self.frame(stage, vec![button(to, false)]);
            self.frame(stage, vec![]);
        }

        /// The scene of the current page and where the view shows it (fitted, as nothing
        /// zoomed).
        fn shown(&mut self, stage: Stage) -> (Scene, Xf) {
            self.frame(stage, vec![]);
            let id = self.doc.current;
            let scene = scene::scene_for(&mut self.doc, id, stage).expect("a scene");
            let xf = Xf::fit(&scene.rect, self.view, FIT_MARGIN);
            (scene, xf)
        }
    }

    /// Shows the output of the current page until its preview is up to date.
    fn wait_for_preview(f: &mut Fixture) {
        let started = std::time::Instant::now();
        loop {
            // A frame asks for a new preview when the one there is out of date.
            f.frame(Stage::Output, vec![]);
            let ready = |p: &crate::doc::Preview| p.image.is_some() && !p.is_pending();
            if f.doc.preview.as_ref().is_some_and(ready) {
                return;
            }
            for reply in f.workers.poll() {
                assert_eq!(f.doc.on_reply(reply), None);
            }
            assert!(started.elapsed().as_secs() < 60, "no preview");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// Runs the batch of `f.doc` to its end, as the window would.
    fn finish_batch(f: &mut Fixture) -> (scantailor_core::BatchReport, bool) {
        let started = std::time::Instant::now();
        while f.doc.batch.is_some() {
            assert!(started.elapsed().as_secs() < 120, "the batch does not end");
            for r in f.workers.poll() {
                if let Some(e) = f.doc.on_reply(r) {
                    panic!("{e}");
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let (report, cancelled, _) = f.doc.last_report.take().expect("a report");
        (report, cancelled)
    }

    #[test]
    fn writing_all_pages_in_the_background() {
        let mut f = fixture("batch");
        f.doc.start_batch(&f.workers, BatchPages::All, 2);
        assert!(f.doc.batch.is_some());
        let (report, cancelled) = finish_batch(&mut f);
        assert!(
            !cancelled && report.errors.is_empty(),
            "{:?}",
            report.errors
        );
        assert_eq!(report.outputs.len(), 2);
        assert!(report.outputs.iter().all(|o| o.output.is_file()));
        assert!(f.doc.changed_pages().is_empty());
        assert!(f.doc.dirty);

        // A cancelled batch ends too, and says so.
        f.doc.start_batch(&f.workers, BatchPages::All, 1);
        f.doc.cancel_batch();
        assert_eq!(
            f.doc.batch.as_ref().map(|b| b.phase),
            Some(Phase::Cancelling)
        );
        let (_, cancelled) = finish_batch(&mut f);
        assert!(cancelled);
    }

    #[test]
    fn writing_the_changed_pages_includes_the_images_not_analyzed_yet() {
        let mut f = fixture_with("changed", 2);
        // The pages of the first image are written; the second image is not analyzed yet, so
        // its pages are not known.
        let accel = Accelerator::cpu();
        let plans = f.doc.project.plan();
        let report = f.doc.project.render_pages(&accel, &plans, 1);
        assert_eq!(report.outputs.len(), 2, "{:?}", report.errors);
        f.doc.project.record_outputs(&report.outputs);
        assert!(f.doc.project.images[1].analysis.is_none());
        assert!(f.doc.changed_pages().is_empty());

        f.doc.start_batch(&f.workers, BatchPages::Changed, 1);
        let (report, cancelled) = finish_batch(&mut f);
        assert!(
            !cancelled && report.errors.is_empty(),
            "{:?}",
            report.errors
        );
        let mut written: Vec<String> = report.outputs.iter().map(|o| o.page.to_string()).collect();
        written.sort();
        assert_eq!(written, ["1L", "1R"]);
        assert!(f.doc.changed_pages().is_empty());

        // In another output folder, no page is written yet.
        f.doc.set_output_dir(f.dir.join("elsewhere"));
        assert_eq!(f.doc.changed_pages().len(), 4);
        assert!(f.doc.dirty);
    }

    #[test]
    fn output_files_deleted_outside_show_once_looked_at_again() {
        let mut f = fixture("deleted");
        let accel = Accelerator::cpu();
        let plans = f.doc.project.plan();
        let report = f.doc.project.render_pages(&accel, &plans, 1);
        assert_eq!(report.outputs.len(), 2, "{:?}", report.errors);
        f.doc.project.record_outputs(&report.outputs);
        let page = report.outputs[0].page;
        assert_eq!(f.doc.output_status(page), OutputStatus::UpToDate);

        std::fs::remove_file(&report.outputs[0].output).unwrap();
        // The statuses are kept while nothing changes in the project...
        assert_eq!(f.doc.output_status(page), OutputStatus::UpToDate);
        // ...until they are looked at again, as when the window gets the focus back.
        f.doc.refresh_statuses();
        assert_eq!(f.doc.output_status(page), OutputStatus::Missing);
        assert_eq!(f.doc.changed_pages(), [page]);
    }

    #[test]
    fn dragging_a_split_line_moves_it_with_the_pointer() {
        let mut f = fixture("split");
        let (scene, xf) = f.shown(Stage::Split);
        let idx = f.doc.current.image;
        let Some(SplitLayout::TwoPages { split }) = f.doc.split_of(idx) else {
            panic!("expected two pages: {:?}", f.doc.split_of(idx));
        };
        let (w, h) = (scene.rect.w, scene.rect.h);
        let mid = xf.pos(PointF::new((split.top + split.bottom) / 2.0 * w, h / 2.0));
        f.drag(Stage::Split, mid, mid + vec2(40.0, 0.0));
        let Some(SplitLayout::TwoPages { split: moved }) =
            f.doc.project.images[idx].overrides.split
        else {
            panic!("the split was not set");
        };
        let dx = 40.0 / xf.scale / w;
        assert!(
            (moved.top - split.top - dx).abs() < 1e-4
                && (moved.bottom - split.bottom - dx).abs() < 1e-4,
            "{split:?} -> {moved:?}, expected +{dx}"
        );
        assert!(f.doc.live.split.is_none() && f.doc.live.split_base.is_none());
    }

    #[test]
    fn a_split_line_dragged_off_the_image_keeps_two_pages() {
        let mut f = fixture("split-edge");
        let (scene, xf) = f.shown(Stage::Split);
        let idx = f.doc.current.image;
        let Some(SplitLayout::TwoPages { split }) = f.doc.split_of(idx) else {
            panic!("expected two pages: {:?}", f.doc.split_of(idx));
        };
        let (w, h) = (scene.rect.w, scene.rect.h);
        let mid = xf.pos(PointF::new((split.top + split.bottom) / 2.0 * w, h / 2.0));
        f.drag(Stage::Split, mid, mid - vec2(5000.0, 0.0));
        let Some(moved) = f.doc.project.images[idx].overrides.split else {
            panic!("the split was not set");
        };
        assert_eq!(moved.check(), Ok(()), "{moved:?}");
        let SplitLayout::TwoPages { split: moved } = moved else {
            panic!("expected two pages: {moved:?}");
        };
        assert!(moved.top.min(moved.bottom) > 0.0, "{moved:?}");
    }

    #[test]
    fn dragging_a_rotation_handle_turns_the_page() {
        let mut f = fixture("deskew");
        let (scene, xf) = f.shown(Stage::Deskew);
        let id = f.doc.current;
        let before = f.doc.committed_rotation(id).expect("a rotation");
        let c = xf.pos(PointF::new(0.0, 0.0));
        let radius = (xf.rect(&scene.rect).width() * 0.5)
            .min(f.view.width() * 0.5 - 30.0)
            .max(60.0);
        let a = 5f32.to_radians();
        f.drag(
            Stage::Deskew,
            c + vec2(radius, 0.0),
            c + vec2(radius * a.cos(), radius * a.sin()),
        );
        let after = f
            .doc
            .project
            .page_overrides(id)
            .rotation
            .expect("rotation set");
        assert!((after - before - 5.0).abs() < 0.02, "{before} -> {after}");
        // The page is analyzed again with the new rotation; until then the old analysis shows.
        assert!(f.doc.display_page(id).is_some());
    }

    /// Holds Ctrl or lets it go.
    fn hold_ctrl(f: &mut Fixture, held: bool) {
        let m = if held {
            Modifiers::COMMAND
        } else {
            Modifiers::NONE
        };
        f.frame(Stage::Output, vec![Event::ModifiersChanged(m)]);
    }

    /// A spread whose left page, the current one, has a red mark, and is dewarped by curves set
    /// by hand that take the mark elsewhere; and the middle of the mark (original image pixels).
    fn dewarped_page(name: &str) -> (Fixture, PointF) {
        let mut img = sample::spread(150, 1.5, true);
        let (x0, y0, side) = (180u32, 300u32, 36u32);
        for y in y0..y0 + side {
            for x in x0..x0 + side {
                let i = (y as usize * img.width() as usize + x as usize) * 3;
                img.data_mut()[i..i + 3].copy_from_slice(&[210, 0, 0]);
            }
        }
        let mark = PointF::new((x0 + side / 2) as f64, (y0 + side / 2) as f64);
        let mut f = fixture_of(name, &OutputImage::Rgb(img), 1);
        f.doc.set_options(|o| {
            o.output.color_mode = scantailor_core::ColorMode::ColorGrayscale;
            o.output.dewarping = DewarpMode::Manual;
            o.output.dpi = Dpi::square(300);
        });
        let id = f.doc.current;
        f.doc.update_page(id, |o| {
            o.dewarp_curves = Some(DewarpCurves {
                top: vec![[130.0, 100.0], [430.0, 230.0], [720.0, 120.0]],
                bottom: vec![[110.0, 1130.0], [410.0, 1150.0], [700.0, 1140.0]],
            })
        });
        f.doc.skip_frames(2);
        (f, mark)
    }

    /// The box of the red pixels of `image`, as fractions of its size.
    fn red_box(image: &OutputImage) -> Option<Rect> {
        let OutputImage::Rgb(rgb) = image else {
            panic!("not in color");
        };
        let (w, h) = image.size();
        let mut found = Rect::NOTHING;
        for y in 0..h {
            for x in 0..w {
                let [r, g, b] = rgb.get(x, y);
                if r > 100 && g < r / 2 && b < r / 2 {
                    let p = |x: u32, y: u32| pos2(x as f32 / w as f32, y as f32 / h as f32);
                    found = found.union(Rect::from_min_max(p(x, y), p(x + 1, y + 1)));
                }
            }
        }
        found.is_positive().then_some(found)
    }

    /// Where the box `r`, in fractions of a page, is on the screen.
    fn on_screen(r: Rect, page: Rect) -> Rect {
        Rect::from_min_max(
            page.min + r.min.to_vec2() * page.size(),
            page.min + r.max.to_vec2() * page.size(),
        )
    }

    /// Writes the current page and reads its file.
    fn written(f: &mut Fixture) -> OutputImage {
        let id = f.doc.current;
        f.doc.start_batch(&f.workers, BatchPages::Only(vec![id]), 1);
        let (report, _) = finish_batch(f);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let file = &report.outputs[0].output;
        let page = scantailor_core::io::load_image(file).unwrap();
        OutputImage::Rgb(page.color.expect("a page in color"))
    }

    /// The outlines of the last frame in the color `color`.
    fn outlines_of(f: &Fixture, color: Color32) -> Vec<Vec<Pos2>> {
        let of_color = f.outlines.iter().filter(|o| o.1 == color);
        of_color.map(|o| o.0.clone()).collect()
    }

    /// Whether the corners `a` are those of `b`, to a tenth of a point of the screen.
    fn same_corners(a: &[Pos2], b: &[Pos2]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(p, q)| (*p - *q).length() < 0.1)
    }

    fn corners_of(r: Rect) -> [Pos2; 4] {
        [
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
        ]
    }

    #[test]
    fn a_zone_over_a_mark_of_a_dewarped_page_covers_it_in_the_file() {
        let (mut f, mark) = dewarped_page("dewarped-fill");
        let id = f.doc.current;
        wait_for_preview(&mut f);
        let (scene, xf) = f.shown(Stage::Output);
        let page = xf.rect(&scene.rect);
        let image = f.doc.preview.as_ref().unwrap().image.clone().unwrap();
        let seen = on_screen(red_box(&image).expect("the mark"), page);
        // The dewarping takes the mark well away from where it was.
        let flat = xf.pos(scene.o_to_scene.map(mark));
        assert!((seen.center() - flat).length() > 15.0, "{seen:?} {flat:?}");
        let before = written(&mut f);
        assert!(red_box(&before).is_some());

        // A rectangle around the mark as it is seen.
        let zone = seen.expand(4.0);
        hold_ctrl(&mut f, true);
        f.drag(Stage::Output, zone.min, zone.max);
        hold_ctrl(&mut f, false);
        assert_eq!(f.doc.project.page_overrides(id).fill_zones.len(), 1);
        // Its outline is where it was drawn.
        let outlines = outlines_of(&f, FILL_ZONE);
        assert!(
            same_corners(&outlines[0], &corners_of(zone)),
            "{outlines:?} {zone:?}"
        );

        // In the file it covers the mark, and changes nothing else.
        let after = written(&mut f);
        assert_eq!(red_box(&after), None);
        let (OutputImage::Rgb(a), OutputImage::Rgb(b)) = (&before, &after) else {
            unreachable!();
        };
        let (w, h) = after.size();
        assert_eq!(before.size(), (w, h));
        let px = page.width() / w as f32;
        for y in 0..h {
            for x in 0..w {
                let at = page.min + vec2(x as f32 + 0.5, y as f32 + 0.5) * px;
                if a.get(x, y) != b.get(x, y) {
                    assert!(zone.expand(2.0 * px).contains(at), "{at:?} {zone:?}");
                } else if zone.shrink(2.0 * px).contains(at) {
                    assert_eq!(b.get(x, y), [255; 3], "{at:?} {zone:?}");
                }
            }
        }
    }

    /// The corners of the zones of a dewarped page follow the pointer, and are where the core
    /// takes them for OCR and for the pictures.
    #[test]
    fn the_zones_of_a_dewarped_page_are_edited_where_they_take_effect() {
        let (mut f, _) = dewarped_page("dewarped-edit");
        let id = f.doc.current;
        wait_for_preview(&mut f);
        let (scene, xf) = f.shown(Stage::Output);
        let page = xf.rect(&scene.rect);
        // A rectangle OCR does not read, in the most curved part of the page.
        f.doc.zone_tool = ZoneTool::OcrIgnore;
        let r = Rect::from_min_size(page.min + vec2(0.3, 0.12) * page.size(), vec2(90.0, 50.0));
        hold_ctrl(&mut f, true);
        f.drag(Stage::Output, r.min, r.max);
        hold_ctrl(&mut f, false);
        let mut corners = corners_of(r).to_vec();
        let check = |f: &Fixture, corners: &[Pos2]| {
            let outlines = outlines_of(f, OCR_ZONE);
            assert_eq!(outlines.len(), 1);
            assert!(
                same_corners(&outlines[0], corners),
                "{outlines:?} {corners:?}"
            );
        };
        check(&f, &corners);
        // Kept in the pixels of the page before the dewarping: no rectangle there.
        let zone = |f: &Fixture| {
            let zones = f.doc.project.page_overrides(id).ocr_ignore_zones;
            assert_eq!(zones.len(), 1);
            zones[0].polygon.clone()
        };
        let drawn = zone(&f);
        assert!((drawn[0][1] - drawn[1][1]).abs() > 1.0, "{drawn:?}");

        // A corner dragged: the others stay.
        f.doc.skip_frames(2);
        let to = corners[1] + vec2(24.0, -12.0);
        f.drag(Stage::Output, corners[1], to);
        corners[1] = to;
        check(&f, &corners);
        let dragged = zone(&f);
        assert_eq!((dragged[0], &dragged[2..]), (drawn[0], &drawn[2..]));
        // One added on the bottom side, and removed.
        f.doc.skip_frames(2);
        let at = corners[2].lerp(corners[3], 0.4);
        click_with(&mut f, at, Modifiers::COMMAND);
        f.frame(Stage::Output, vec![]);
        corners.insert(3, at);
        check(&f, &corners);
        let added = zone(&f);

        // Where the core takes it, in the pixels of the file.
        let core = |f: &mut Fixture, polygon: &[[f64; 2]]| -> Vec<Pos2> {
            let plan = f.doc.plan(id).unwrap();
            let job = f.doc.project.render_job(&plan, None).unwrap();
            let src = f.doc.project.images[id.image].load().unwrap();
            let (sx, sy) = (
                job.size.0 as f64 / plan.page_rect.w,
                job.size.1 as f64 / plan.page_rect.h,
            );
            let flat = polygon.iter().map(|&[x, y]| {
                PointF::new((x - plan.page_rect.x) * sx, (y - plan.page_rect.y) * sy)
            });
            let accel = Accelerator::cpu();
            let taken = scantailor_core::stages::output::dewarped_polygons(
                &accel,
                &src,
                &job,
                &[flat.collect()],
            );
            let on_page = |p: &PointF| xf.pos(PointF::new(p.x / sx, p.y / sy));
            taken[0].iter().map(on_page).collect()
        };
        let taken = core(&mut f, &added);
        for (a, b) in taken.iter().zip(&corners) {
            assert!((*a - *b).length() < 1.0, "{taken:?} {corners:?}");
        }
        assert_eq!(taken.len(), 5);

        f.doc.skip_frames(2);
        right_click(&mut f, at);
        corners.remove(3);
        check(&f, &corners);
        // Undone one by one, and redone.
        for before in [&added, &dragged, &drawn] {
            f.doc.undo();
            assert_eq!(zone(&f), *before);
        }
        f.doc.undo();
        assert!(f.doc.project.page_overrides(id).ocr_ignore_zones.is_empty());
        for _ in 0..4 {
            f.doc.redo();
        }
        f.frame(Stage::Output, vec![]);
        check(&f, &corners);

        // A picture zone of clicks is where they were too.
        f.doc.skip_frames(2);
        f.doc.zone_tool = ZoneTool::Picture;
        let t = page.min + vec2(0.4, 0.5) * page.size();
        let triangle = [t, t + vec2(50.0, 5.0), t + vec2(20.0, 40.0)];
        for p in triangle {
            click_with(&mut f, p, Modifiers::COMMAND);
        }
        click_with(&mut f, triangle[0], Modifiers::NONE);
        f.frame(Stage::Output, vec![]);
        let outlines = outlines_of(&f, PICTURE_ZONE);
        assert!(same_corners(&outlines[0], &triangle), "{outlines:?}");
    }

    #[test]
    fn the_fill_color_is_that_of_the_dewarped_page_shown() {
        let (mut f, _) = dewarped_page("dewarped-eyedropper");
        let id = f.doc.current;
        f.doc.update_page(id, |o| {
            o.fill_zones
                .push(FillZone::rect([5.0, 5.0, 8.0, 8.0], FillZone::WHITE))
        });
        wait_for_preview(&mut f);
        let (scene, xf) = f.shown(Stage::Output);
        let image = f.doc.preview.as_ref().unwrap().image.clone().unwrap();
        let seen = on_screen(red_box(&image).expect("the mark"), xf.rect(&scene.rect));
        f.doc.live.eyedropper = Some((id, 0));
        click_with(&mut f, seen.center(), Modifiers::NONE);
        let [r, g, b] = f.doc.project.page_overrides(id).fill_zones[0].color;
        assert!(r > 100 && g < r / 2 && b < r / 2, "{r} {g} {b}");
    }

    /// Without a dewarping, or when its curves make no model, the zones are where the pixels
    /// of the page they are kept in are.
    #[test]
    fn the_zones_of_a_page_left_as_it_is_are_not_moved() {
        let (mut f, mark) = dewarped_page("not-dewarped");
        let id = f.doc.current;
        let r = f.doc.plan(id).expect("a plan").page_rect;
        // Curves that cross, then no dewarping.
        f.doc.update_page(id, |o| {
            o.dewarp_curves.as_mut().unwrap().bottom[2] = [700.0, -300.0];
        });
        for mode in [DewarpMode::Manual, DewarpMode::Off] {
            f.doc.set_options(|o| o.output.dewarping = mode);
            f.doc.update_page(id, |o| o.fill_zones.clear());
            wait_for_preview(&mut f);
            let preview = f.doc.preview.as_ref().unwrap();
            assert!(preview.dewarping.is_none(), "{mode:?}");
            let image = preview.image.clone().unwrap();
            let (scene, xf) = f.shown(Stage::Output);
            let seen = on_screen(red_box(&image).expect("the mark"), xf.rect(&scene.rect));
            let flat = xf.pos(scene.o_to_scene.map(mark));
            assert!((seen.center() - flat).length() < 1.0, "{seen:?} {flat:?}");
            let zone = seen.expand(4.0);
            hold_ctrl(&mut f, true);
            f.drag(Stage::Output, zone.min, zone.max);
            hold_ctrl(&mut f, false);
            let polygon = f.doc.project.page_overrides(id).fill_zones[0]
                .polygon
                .clone();
            for ([x, y], c) in polygon.into_iter().zip(corners_of(zone)) {
                let p = xf.point(c);
                assert!(
                    (x - r.x - p.x).hypot(y - r.y - p.y) < 1e-3,
                    "{mode:?} {x} {y} {p:?}"
                );
            }
            let outlines = outlines_of(&f, FILL_ZONE);
            assert!(
                same_corners(&outlines[0], &corners_of(zone)),
                "{outlines:?}"
            );
        }
    }

    #[test]
    fn dragging_with_ctrl_on_the_output_adds_a_fill_zone() {
        let mut f = fixture("fill");
        let (scene, xf) = f.shown(Stage::Output);
        let id = f.doc.current;
        let plan = f.doc.plan(id).expect("a plan");
        let c = xf.rect(&scene.rect).center();
        // Without Ctrl, a drag pans the view.
        f.drag(Stage::Output, c, c + vec2(40.0, 30.0));
        assert!(f.doc.project.page_overrides(id).fill_zones.is_empty());
        f.doc.view.fit();
        let (scene, xf) = f.shown(Stage::Output);
        let c = xf.rect(&scene.rect).center();
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::COMMAND)],
        );
        f.drag(Stage::Output, c, c + vec2(40.0, 30.0));
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::NONE)],
        );
        let zones = f.doc.project.page_overrides(id).fill_zones;
        assert_eq!(zones.len(), 1, "{zones:?}");
        // In deskewed page pixels: from the center of the page rect, 40 x 30 screen pixels.
        let [x, y] = zones[0].polygon[0];
        let center = plan.page_rect.center();
        assert!((x - center.x).abs() < 2.0 / xf.scale && (y - center.y).abs() < 2.0 / xf.scale);
        let [x2, y2] = zones[0].polygon[2];
        assert!(((x2 - x) * xf.scale - 40.0).abs() < 1.0, "{zones:?}");
        assert!(((y2 - y) * xf.scale - 30.0).abs() < 1.0, "{zones:?}");
        assert_eq!(zones[0].color, FillZone::WHITE);

        // With the picture tool, the same drag adds a picture zone.
        f.doc.zone_tool = ZoneTool::Picture;
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::COMMAND)],
        );
        f.drag(
            Stage::Output,
            c + vec2(-60.0, -60.0),
            c + vec2(-20.0, -30.0),
        );
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::NONE)],
        );
        let o = f.doc.project.page_overrides(id);
        assert_eq!(o.fill_zones.len(), 1);
        assert_eq!(o.picture_zones.len(), 1, "{:?}", o.picture_zones);
        assert_eq!(o.picture_zones[0].kind, PictureZoneKind::Picture);
    }

    /// A click of the primary button at `at` with `modifiers` held.
    fn click_with(f: &mut Fixture, at: Pos2, modifiers: Modifiers) {
        f.frame(Stage::Output, vec![Event::ModifiersChanged(modifiers)]);
        f.frame(Stage::Output, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            f.frame(
                Stage::Output,
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers,
                }],
            );
        }
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::NONE)],
        );
    }

    #[test]
    fn zones_are_polygons_edited_by_their_corners() {
        let mut f = fixture("polygons");
        let id = f.doc.current;
        let plan = f.doc.plan(id).expect("a plan");
        let r = plan.page_rect;
        let (x0, y0) = (r.x + r.w * 0.3, r.y + r.h * 0.3);
        let (x1, y1) = (r.x + r.w * 0.6, r.y + r.h * 0.6);
        f.doc.update_page(id, |o| {
            o.picture_zones.push(PictureZone::rect(
                [x0, y0, x1 - x0, y1 - y0],
                PictureZoneKind::Picture,
            ))
        });
        f.doc.skip_frames(2);
        let (_, xf) = f.shown(Stage::Output);
        let screen = |p: [f64; 2]| xf.pos(PointF::new(p[0] - r.x, p[1] - r.y));
        let zone = |f: &Fixture| {
            f.doc.project.page_overrides(id).picture_zones[0]
                .polygon
                .clone()
        };
        // A corner dragged.
        let from = screen(zone(&f)[2]);
        f.drag(Stage::Output, from, from + vec2(25.0, 15.0));
        let moved = screen(zone(&f)[2]);
        assert!(
            (moved - (from + vec2(25.0, 15.0))).length() < 1.0,
            "{moved:?} {from:?}"
        );
        assert_eq!(zone(&f).len(), 4);
        // Ctrl and a click on the middle of the top side adds a corner there.
        let at = screen(zone(&f)[0]).lerp(screen(zone(&f)[1]), 0.5);
        click_with(&mut f, at, Modifiers::COMMAND);
        let z = zone(&f);
        assert_eq!(z.len(), 5, "{z:?}");
        assert!((screen(z[1]) - at).length() < 1.0);
        assert_eq!(f.doc.project.page_overrides(id).picture_zones.len(), 1);
        // A right click on it removes it.
        f.frame(Stage::Output, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            f.frame(
                Stage::Output,
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        f.frame(Stage::Output, vec![]);
        assert_eq!(zone(&f).len(), 4);
        // A triangle of clicks with Ctrl, closed on its first corner: a fill zone.
        let c = xf.pos(PointF::new(r.w * 0.8, r.h * 0.8));
        let corners = [c, c + vec2(40.0, 0.0), c + vec2(20.0, 30.0)];
        for p in corners {
            click_with(&mut f, p, Modifiers::COMMAND);
        }
        assert!(f.doc.live.polygon.is_some());
        click_with(&mut f, corners[0], Modifiers::NONE);
        let o = f.doc.project.page_overrides(id);
        assert_eq!(o.fill_zones.len(), 1, "{o:?}");
        let tri = &o.fill_zones[0].polygon;
        assert_eq!(tri.len(), 3);
        assert!((screen(tri[2]) - corners[2]).length() < 1.0, "{tri:?}");
        // Esc drops a polygon being drawn.
        click_with(&mut f, c + vec2(0.0, -60.0), Modifiers::COMMAND);
        assert!(f.doc.live.polygon.is_some());
        f.frame(
            Stage::Output,
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(f.doc.live.polygon.is_none());
        assert_eq!(f.doc.project.page_overrides(id).fill_zones.len(), 1);
    }

    /// A click of the secondary button at `at`.
    fn right_click(f: &mut Fixture, at: Pos2) {
        f.frame(Stage::Output, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            f.frame(
                Stage::Output,
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        f.frame(Stage::Output, vec![]);
    }

    #[test]
    fn areas_ocr_does_not_read_are_drawn_on_a_written_page() {
        let mut f = fixture("ocr-ignore");
        let id = f.doc.current;
        let accel = Accelerator::cpu();
        let plans = f.doc.project.plan();
        let report = f.doc.project.render_pages(&accel, &plans, 1);
        assert_eq!(report.outputs.len(), 2, "{:?}", report.errors);
        f.doc.project.record_outputs(&report.outputs);
        assert!(f.doc.changed_pages().is_empty());
        let job = |f: &mut Fixture| {
            let plan = f.doc.plan(id).unwrap();
            format!("{:?}", f.doc.project.render_job(&plan, None).unwrap())
        };
        let written = job(&mut f);

        let (scene, xf) = f.shown(Stage::Output);
        let r = f.doc.plan(id).expect("a plan").page_rect;
        let screen = |p: [f64; 2]| xf.pos(PointF::new(p[0] - r.x, p[1] - r.y));
        let zones = |f: &Fixture| f.doc.project.page_overrides(id).ocr_ignore_zones;
        // A rectangle dragged with Ctrl.
        f.doc.zone_tool = ZoneTool::OcrIgnore;
        let c = xf.rect(&scene.rect).center();
        let ctrl = |on| {
            let m = if on {
                Modifiers::COMMAND
            } else {
                Modifiers::NONE
            };
            vec![Event::ModifiersChanged(m)]
        };
        f.frame(Stage::Output, ctrl(true));
        f.drag(Stage::Output, c, c + vec2(60.0, 40.0));
        f.frame(Stage::Output, ctrl(false));
        assert_eq!(zones(&f).len(), 1);
        let near = |a: Pos2, b: Pos2| (a - b).length() < 1.0;
        let polygon = |f: &Fixture, n: usize| zones(f)[n].polygon.clone();
        assert!(near(screen(polygon(&f, 0)[0]), c));
        assert!(near(screen(polygon(&f, 0)[2]), c + vec2(60.0, 40.0)));
        // A corner dragged, one added on the bottom side, and removed.
        f.doc.skip_frames(2);
        let from = screen(polygon(&f, 0)[1]);
        f.drag(Stage::Output, from, from + vec2(20.0, -10.0));
        assert!(near(screen(polygon(&f, 0)[1]), from + vec2(20.0, -10.0)));
        f.doc.skip_frames(2);
        let at = c + vec2(30.0, 40.0);
        click_with(&mut f, at, Modifiers::COMMAND);
        assert_eq!(polygon(&f, 0).len(), 5);
        assert!(near(screen(polygon(&f, 0)[3]), at));
        f.doc.skip_frames(2);
        right_click(&mut f, at);
        assert_eq!(polygon(&f, 0).len(), 4);
        // A triangle clicked with Ctrl.
        f.doc.skip_frames(2);
        let t = c + vec2(-90.0, -90.0);
        let corners = [t, t + vec2(40.0, 0.0), t + vec2(20.0, 30.0)];
        for p in corners {
            click_with(&mut f, p, Modifiers::COMMAND);
        }
        click_with(&mut f, corners[0], Modifiers::NONE);
        assert_eq!(polygon(&f, 1).len(), 3);
        assert!(zones(&f).iter().all(OcrIgnoreZone::is_valid));

        // Nothing of the output changes, nor is it out of date.
        assert_eq!(f.doc.output_status(id), OutputStatus::UpToDate);
        f.doc
            .update_page(id, |o| o.ocr_languages = Some("por".into()));
        assert!(f.doc.changed_pages().is_empty());
        assert_eq!(job(&mut f), written);
        assert!(f.doc.dirty);
        let o = f.doc.project.page_overrides(id);
        assert!(o.fill_zones.is_empty() && o.picture_zones.is_empty());

        // Saved and opened again.
        let file = f.dir.join("book.json");
        f.doc.save(&file).unwrap();
        let again = Doc::new(Project::load(&file).unwrap(), Some(file), 2);
        assert_eq!(again.project.page_overrides(id), o);

        // Removed from the menu of a right click inside it, then undone and redone.
        f.doc.skip_frames(2);
        right_click(&mut f, c + vec2(30.0, 20.0));
        f.frame(Stage::Output, vec![]);
        let item = f.texts.iter().rfind(|(t, _)| t == "Remove this area");
        let item = item.expect("a menu").1.center();
        click_with(&mut f, item, Modifiers::NONE);
        assert_eq!(zones(&f), o.ocr_ignore_zones[1..]);
        f.doc.undo();
        assert_eq!(zones(&f), o.ocr_ignore_zones);
        while f.doc.can_undo() {
            f.doc.undo();
        }
        assert_eq!(f.doc.project.page_overrides(id), Default::default());
        while f.doc.can_redo() {
            f.doc.redo();
        }
        assert_eq!(zones(&f), o.ocr_ignore_zones[1..]);
    }

    /// Going back to white areas on each page would hide what is marked for OCR on the next.
    #[test]
    fn the_zone_tool_stays_on_the_next_page() {
        let mut f = fixture("zone-tool");
        let first = f.doc.current;
        f.doc.zone_tool = ZoneTool::OcrIgnore;
        let (scene, xf) = f.shown(Stage::Output);
        // A polygon not closed is dropped with the page, the tool is not.
        click_with(&mut f, xf.rect(&scene.rect).center(), Modifiers::COMMAND);
        assert!(f.doc.live.polygon.is_some());
        f.doc.step(1, Stage::Output);
        let second = f.doc.current;
        assert_ne!(second, first);
        assert!(f.doc.live.polygon.is_none());

        let (scene, xf) = f.shown(Stage::Output);
        let c = xf.rect(&scene.rect).center();
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::COMMAND)],
        );
        f.drag(Stage::Output, c, c + vec2(60.0, 40.0));
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::NONE)],
        );
        let o = f.doc.project.page_overrides(second);
        assert_eq!((o.ocr_ignore_zones.len(), o.fill_zones.len()), (1, 0));
        assert_eq!(f.doc.project.page_overrides(first), Default::default());
    }

    #[test]
    fn an_image_that_may_be_upside_down_is_told() {
        let mut f = fixture("upside-down");
        let told = |f: &mut Fixture| {
            let doc = &mut f.doc;
            let out = f.ctx.run_ui(RawInput::default(), |ui| {
                crate::panels::stage_panel(ui, doc, Stage::Orientation);
            });
            let told = texts_in(&out)
                .iter()
                .any(|(t, _)| t.starts_with("Its text looks upside down"));
            out.drop_without_applying_deltas();
            assert_eq!(told, f.doc.maybe_upside_down(0));
            told
        };
        assert!(!told(&mut f));
        let analysis = f.doc.images[0].display.as_mut().unwrap();
        analysis.maybe_upside_down = true;
        assert!(told(&mut f));
        // Turned, or left as it is, by hand: settled, even before it is analyzed again.
        for o in [
            scantailor_core::Orientation::UpsideDown,
            scantailor_core::Orientation::None,
        ] {
            f.doc.update_image(0, |i| i.orientation = Some(o));
            assert!(!told(&mut f), "{o:?}");
        }
        f.doc.update_image(0, |i| i.orientation = None);
        assert!(told(&mut f));
        // The text is not looked at.
        f.doc.set_options(|o| o.detect_orientation = false);
        assert!(!told(&mut f));
    }

    #[test]
    fn the_color_near_a_point_leaves_out_specks() {
        let mut img = scantailor_core::imageproc::RgbImage::filled(20, 20, [200, 180, 150]);
        for (x, y) in [(10, 10), (11, 10), (10, 11)] {
            let i = (y * 20 + x) * 3;
            img.data_mut()[i..i + 3].copy_from_slice(&[0, 0, 0]);
        }
        let img = OutputImage::Rgb(img);
        assert_eq!(color_near(&img, 10, 10, 2), [200, 180, 150]);
        // At the edge of the image.
        assert_eq!(color_near(&img, 0, 19, 3), [200, 180, 150]);
    }

    #[test]
    fn the_fill_color_is_picked_from_the_page() {
        let mut f = fixture("eyedropper");
        let id = f.doc.current;
        f.doc
            .set_options(|o| o.output.color_mode = scantailor_core::ColorMode::ColorGrayscale);
        let plan = f.doc.plan(id).expect("a plan");
        let r = plan.page_rect;
        f.doc.update_page(id, |o| {
            o.fill_zones.push(FillZone::rect(
                [r.x + r.w * 0.1, r.y + r.h * 0.1, r.w * 0.1, r.h * 0.1],
                FillZone::WHITE,
            ))
        });
        wait_for_preview(&mut f);
        let (scene, xf) = f.shown(Stage::Output);
        let shown = xf.rect(&scene.rect);
        // Esc gives up.
        f.doc.live.eyedropper = Some((id, 0));
        f.frame(
            Stage::Output,
            vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );
        assert!(f.doc.live.eyedropper.is_none());
        // A click on a line of text, which is dark.
        f.doc.live.eyedropper = Some((id, 0));
        let image = f.doc.preview.as_ref().unwrap().image.clone().unwrap();
        let (w, h) = image.size();
        let gray = image.to_gray();
        let (px, py) = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .min_by_key(|&(x, y)| {
                // The darkest of the 5 x 5 boxes, not too near the edges.
                if x < 5 || y < 5 || x + 5 > w || y + 5 > h {
                    return u32::MAX;
                }
                (y - 2..=y + 2)
                    .flat_map(|yy| (x - 2..=x + 2).map(move |xx| (xx, yy)))
                    .map(|(xx, yy)| gray.get(xx, yy) as u32)
                    .sum()
            })
            .unwrap();
        let at = shown.min
            + vec2(
                (px as f32 + 0.5) / w as f32 * shown.width(),
                (py as f32 + 0.5) / h as f32 * shown.height(),
            );
        click_with(&mut f, at, Modifiers::NONE);
        assert!(f.doc.live.eyedropper.is_none());
        let color = f.doc.project.page_overrides(id).fill_zones[0].color;
        let dpi = f.doc.preview.as_ref().unwrap().dpi;
        assert_eq!(color, color_near(&image, px, py, (dpi / 50).max(1)));
        assert!(color.iter().all(|&c| c < 128), "{color:?}");
    }

    #[test]
    fn images_are_added_to_an_open_project() {
        let mut f = fixture("add");
        let first = f.doc.project.images[0].path.clone();
        let copy = first.with_file_name("added.png");
        std::fs::copy(&first, &copy).unwrap();
        // An edit before, which undo takes back without taking the image away.
        let id = f.doc.current;
        f.doc.update_page(id, |o| o.rotation = Some(1.0));
        f.doc.skip_frames(2);
        let added = f.doc.add_images(&[
            scantailor_core::InputImage::new(first, None),
            scantailor_core::InputImage::new(copy, None),
        ]);
        assert_eq!(added, 1);
        assert_eq!(f.doc.project.images.len(), 2);
        assert_eq!(f.doc.images.len(), 2);
        assert_eq!(f.doc.current.image, 1);
        assert!(f.doc.dirty);
        // It is analyzed as the others.
        let started = std::time::Instant::now();
        while f.doc.project.images[1].analysis.is_none() {
            assert!(started.elapsed().as_secs() < 60, "not analyzed");
            f.doc.schedule(&f.workers, Stage::Deskew, false, 512);
            for r in f.workers.poll() {
                assert!(f.doc.on_reply(r).is_none());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(f.doc.entries.iter().any(|e| e.image == 1));
        f.doc.undo();
        assert_eq!(f.doc.project.page_overrides(id).rotation, None);
        assert_eq!(f.doc.project.images.len(), 2);
    }

    /// Another scan with the name of the one analyzed: what was found on the other is not used.
    #[test]
    fn an_image_of_another_size_in_its_place_is_analyzed_again() {
        let mut f = fixture("replaced");
        let id = f.doc.current;
        let img = OutputImage::Gray(sample::spread(100, 0.0, false).to_gray());
        save_image(
            &img,
            &f.doc.project.images[0].path,
            OutputFormat::Png,
            Dpi::square(100),
            TiffCompression::Lzw,
        )
        .unwrap();
        let wait = |f: &mut Fixture, stage: Stage, done: &dyn Fn(&Fixture) -> bool| {
            let started = std::time::Instant::now();
            let mut messages = Vec::new();
            while !done(f) {
                assert!(started.elapsed().as_secs() < 60, "no reply");
                f.frame(stage, vec![]);
                if stage != Stage::Output {
                    f.doc.schedule(&f.workers, stage, false, 512);
                }
                for r in f.workers.poll() {
                    messages.extend(f.doc.on_reply(r));
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            messages
        };
        // Its preview, before the window knows.
        let error = |f: &Fixture| f.doc.preview.as_ref().and_then(|p| p.error.clone());
        wait(&mut f, Stage::Output, &|f| error(f).is_some());
        let e = error(&f).unwrap();
        assert!(e.contains("it needs a new analysis"), "{e}");
        // Shown, it is analyzed again, and then made.
        let is_new = |f: &Fixture| {
            let a = f.doc.project.images[0].analysis.as_ref();
            a.is_some_and(|a| (a.width, a.height) == img.size())
        };
        assert!(!is_new(&f));
        assert!(wait(&mut f, Stage::Deskew, &is_new).is_empty());
        assert_eq!(f.doc.images[0].info.unwrap().size, img.size());
        f.doc.current = id;
        wait(&mut f, Stage::Output, &|f| {
            f.doc
                .preview
                .as_ref()
                .is_some_and(|p| p.image.is_some() && !p.is_pending())
        });
        assert_eq!(error(&f), None);
    }

    /// The preview of a page is not larger than a texture can be, which would end the program.
    #[test]
    fn previews_fit_in_a_texture() {
        let mut f = fixture("texture");
        let max_side = f.ctx.input(|i| i.max_texture_side) as u32;
        let id = f.doc.current;
        let longest = f.doc.plan(id).unwrap().output_size.into_iter().max();
        assert!(longest.unwrap() > max_side * 3 / 2, "{longest:?}");
        // Twice: the resolution asked for stays above the one it is made at.
        for _ in 0..2 {
            f.doc.schedule_preview(&f.workers, 600, max_side);
            let started = std::time::Instant::now();
            while f.doc.preview.as_ref().unwrap().is_pending() {
                assert!(started.elapsed().as_secs() < 60, "no preview");
                for r in f.workers.poll() {
                    assert_eq!(f.doc.on_reply(r), None);
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let p = f.doc.preview.as_ref().unwrap();
            let (w, h) = p.image.as_ref().unwrap().size();
            assert!(
                (max_side * 99 / 100..=max_side).contains(&w.max(h)),
                "{w}x{h}"
            );
            assert!((200..400).contains(&p.dpi), "{} DPI", p.dpi);
        }
    }

    #[test]
    fn the_pictures_found_become_zones() {
        let mut f = fixture("found");
        let id = f.doc.current;
        f.doc
            .set_options(|o| o.output.color_mode = scantailor_core::ColorMode::Mixed);
        f.doc.skip_frames(2);
        f.doc.find_pictures(&f.workers, id);
        let started = std::time::Instant::now();
        while f.doc.finding_pictures.contains(&id) {
            assert!(started.elapsed().as_secs() < 60, "no reply");
            for r in f.workers.poll() {
                assert!(f.doc.on_reply(r).is_none());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let o = f.doc.project.page_overrides(id);
        assert_eq!(o.picture_shape, Some(scantailor_core::PictureShape::Off));
        assert!(o.picture_zones.iter().all(|z| z.is_valid()));
        // One step of undo.
        f.doc.undo();
        assert_eq!(f.doc.project.page_overrides(id), Default::default());
    }

    #[test]
    fn edits_are_undone_and_redone() {
        let mut f = fixture("undo");
        let id = f.doc.current;
        assert!(!f.doc.can_undo() && !f.doc.can_redo());
        let options = f.doc.project.options.clone();
        f.doc.set_options(|o| o.output.dpi = Dpi::square(300));
        f.doc.skip_frames(2);
        f.doc.update_page(id, |o| {
            o.dewarping = Some(scantailor_core::DewarpMode::Auto)
        });
        f.doc.skip_frames(2);
        // A value dragged changes it in frames in a row: one step.
        for t in 1..=5 {
            f.doc.update_page(id, |o| o.threshold_adjustment = Some(t));
            f.doc.skip_frames(1);
        }
        f.doc.skip_frames(2);
        let page = |f: &Fixture| f.doc.project.page_overrides(id);
        assert_eq!(page(&f).threshold_adjustment, Some(5));
        f.doc.undo();
        assert_eq!(page(&f).threshold_adjustment, None);
        assert_eq!(page(&f).dewarping, Some(scantailor_core::DewarpMode::Auto));
        f.doc.undo();
        assert_eq!(page(&f).dewarping, None);
        assert_eq!(f.doc.project.options.output.dpi, Dpi::square(300));
        f.doc.undo();
        assert_eq!(f.doc.project.options, options);
        assert!(!f.doc.can_undo() && f.doc.can_redo());
        // No settings are left behind for a page that had none.
        assert!(
            f.doc.project.images[0]
                .pages
                .values()
                .all(|o| *o != Default::default())
        );
        f.doc.redo();
        f.doc.redo();
        assert_eq!(page(&f).dewarping, Some(scantailor_core::DewarpMode::Auto));
        // An edit after undo drops what could be redone.
        f.doc.skip_frames(2);
        f.doc.update_page(id, |o| o.blank = true);
        assert!(!f.doc.can_redo());
        f.doc.undo();
        assert!(!page(&f).blank);
        assert_eq!(page(&f).dewarping, Some(scantailor_core::DewarpMode::Auto));
    }

    #[test]
    fn the_curves_of_the_manual_dewarping_are_set_by_hand() {
        let mut f = fixture("curves");
        let id = f.doc.current;
        f.doc
            .set_options(|o| o.output.dewarping = scantailor_core::DewarpMode::Manual);
        let (scene, xf) = f.shown(Stage::Output);
        // Curves along the top and the bottom of the page, in original image pixels.
        let s_to_o = scene.o_to_scene.inverse().unwrap();
        let o = |x: f64, y: f64| {
            let p = s_to_o.map(PointF::new(x, y));
            [p.x, p.y]
        };
        let r = scene.rect;
        let (t, b) = (r.y + r.h * 0.2, r.y + r.h * 0.8);
        let xs = [r.x + r.w * 0.2, r.x + r.w * 0.5, r.x + r.w * 0.8];
        f.doc.update_page(id, |p| {
            p.dewarp_curves = Some(DewarpCurves {
                top: xs.iter().map(|&x| o(x, t)).collect(),
                bottom: xs.iter().map(|&x| o(x, b)).collect(),
            })
        });
        f.doc.live.edit_curves = true;
        let screen = |p: [f64; 2]| xf.pos(scene.o_to_scene.map(PointF::new(p[0], p[1])));
        let curves = |f: &Fixture| f.doc.project.page_overrides(id).dewarp_curves.unwrap();
        // The middle point of the top curve dragged 30 points down.
        let from = screen(curves(&f).top[1]);
        f.drag(Stage::Output, from, from + vec2(0.0, 30.0));
        let moved = screen(curves(&f).top[1]);
        assert!(
            (moved - (from + vec2(0.0, 30.0))).length() < 1.0,
            "{moved:?} {from:?}"
        );
        // A right click removes it.
        let at = screen(curves(&f).top[1]);
        f.frame(Stage::Output, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            f.frame(
                Stage::Output,
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Secondary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
        }
        f.frame(Stage::Output, vec![]);
        assert_eq!(curves(&f).top.len(), 2);
        // Ctrl and a click on the bottom curve adds a point there, in its order.
        let at = screen(curves(&f).bottom[0]).lerp(screen(curves(&f).bottom[1]), 0.5);
        f.frame(
            Stage::Output,
            vec![Event::ModifiersChanged(Modifiers::COMMAND)],
        );
        f.frame(Stage::Output, vec![Event::PointerMoved(at)]);
        for pressed in [true, false] {
            f.frame(
                Stage::Output,
                vec![Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::COMMAND,
                }],
            );
        }
        let bottom = curves(&f).bottom;
        assert_eq!(bottom.len(), 4, "{bottom:?}");
        assert!((screen(bottom[1]) - at).length() < 1.0);
        // No zone was drawn meanwhile.
        assert!(f.doc.project.page_overrides(id).fill_zones.is_empty());
    }

    #[test]
    fn dragging_an_edge_of_the_content_box_resizes_it() {
        let mut f = fixture("content");
        let (_, xf) = f.shown(Stage::Content);
        let id = f.doc.current;
        let r = f
            .doc
            .display_page(id)
            .and_then(|p| p.content_box)
            .expect("content");
        let sr = xf.rect(&r);
        let from = pos2(sr.right(), sr.center().y);
        f.drag(Stage::Content, from, from + vec2(-30.0, 0.0));
        let b = f
            .doc
            .project
            .page_overrides(id)
            .content_box
            .expect("box set");
        let w = r.w - 30.0 / xf.scale;
        assert!(
            (b[0] - r.x).abs() < 1e-6 && (b[1] - r.y).abs() < 1e-6 && (b[2] - w).abs() < 1e-3,
            "{r:?} -> {b:?}, expected width {w}"
        );
        // Applied at once, without a new analysis.
        let shown = f.doc.display_page(id).and_then(|p| p.content_box).unwrap();
        assert!((shown.w - w).abs() < 1e-3, "{shown:?}");
        assert!(f.doc.is_analyzed(id.image));
    }

    #[test]
    fn picking_pages_from_the_current_one() {
        // The pages of the spread, then an entry for each image not analyzed yet.
        let mut f = fixture_with("pick", 3);
        let stage = Stage::Content;
        let list = f.doc.list(stage);
        assert_eq!(list.len(), 4);
        let picked = |doc: &Doc, rows: &[usize]| {
            let want: Vec<PageId> = rows.iter().map(|&i| list[i]).collect();
            assert_eq!(doc.selection.iter().copied().collect::<Vec<_>>(), want);
        };
        f.doc.select(list[1], stage);
        f.doc.pick(Pick::EveryOther, stage);
        picked(&f.doc, &[1, 3]);
        f.doc.pick(Pick::Invert, stage);
        picked(&f.doc, &[0, 2]);
        f.doc.pick(Pick::Following, stage);
        picked(&f.doc, &[1, 2, 3]);
        f.doc.pick(Pick::All, stage);
        picked(&f.doc, &[0, 1, 2, 3]);
        // Nothing selected stands for the current page alone.
        f.doc.selection.clear();
        f.doc.pick(Pick::Invert, stage);
        picked(&f.doc, &[0, 2, 3]);

        // In the stages of images, every other image.
        let images = f.doc.list(Stage::Orientation);
        assert_eq!(images.len(), 3);
        f.doc.pick(Pick::EveryOther, Stage::Orientation);
        assert_eq!(
            f.doc.selection.iter().copied().collect::<Vec<_>>(),
            [images[0], images[2]]
        );
    }

    #[test]
    fn the_whole_page_leaves_out_a_dark_border() {
        let mut f = fixture("whole");
        let (left, right) = (f.doc.entries[0], f.doc.entries[1]);
        // The spread has the dark border of the scanner on the left only.
        let paper = f
            .doc
            .display_page(left)
            .and_then(|p| p.paper_box)
            .expect("paper inside the border");
        assert_eq!(f.doc.whole_page(left), Some(paper));
        let p = f.doc.display_page(right).unwrap();
        assert_eq!(p.paper_box, None);
        let page = RectF::new(0.0, 0.0, p.page_size[0], p.page_size[1]);
        assert_eq!(f.doc.whole_page(right), Some(page));

        // As a manual content box, applied at once; then back to the automatic one.
        let detected = f.doc.display_page(left).and_then(|p| p.content_box);
        assert_ne!(detected, Some(paper));
        f.doc.update_page(left, |o| {
            o.content_box = Some([paper.x, paper.y, paper.w, paper.h])
        });
        let shown = f.doc.display_page(left).and_then(|p| p.content_box);
        assert_eq!(shown, Some(paper));
        assert!(f.doc.is_analyzed(left.image));
        f.doc.update_page(left, |o| o.content_box = None);
        assert_eq!(f.doc.project.page_overrides(left).content_box, None);
    }
}

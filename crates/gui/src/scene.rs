//! What each stage shows of an image or a page, and how it is drawn; shared by the main view
//! and the page list.
//!
//! The stages before the output show the source image under an affine transform: a texture
//! drawn as a mesh, so that rotations and new split lines show at once, without rendering.

use eframe::egui::{Color32, Painter, Rect, Shape, Stroke, StrokeKind, pos2};
use scantailor_core::geometry::PageFrame;
use scantailor_core::imageproc::{Affine2, PointF, RectF};
use scantailor_core::{CutLine, PageId, SplitLayout};

use crate::doc::Doc;
use crate::stage::Stage;
use crate::view::{Xf, paint_image, paint_poly, rect_poly};
use crate::worker::Tex;

pub const CONTENT: Color32 = Color32::from_rgb(230, 40, 40);
pub const PAGE_RECT: Color32 = Color32::from_rgb(20, 170, 60);
pub const SPLIT: Color32 = Color32::from_rgb(30, 110, 255);
pub const FILL_ZONE: Color32 = Color32::from_rgb(0, 160, 220);
pub const PICTURE_ZONE: Color32 = Color32::from_rgb(200, 40, 200);
pub const TEXT_ZONE: Color32 = Color32::from_rgb(230, 140, 0);
/// The areas OCR does not read, hatched too, or reads on their side, with an arrow: unlike the
/// other zones, they change nothing of what is seen.
pub const OCR_ZONE: Color32 = Color32::from_rgb(110, 70, 230);
/// The areas whose black and white has settings of its own.
pub const BW_ZONE: Color32 = Color32::from_rgb(90, 140, 40);
/// The curves of the manual dewarping.
pub const CURVE: Color32 = Color32::from_rgb(40, 170, 60);

pub struct Scene {
    /// Bounds of what is shown, in scene coordinates.
    pub rect: RectF,
    /// Original image pixels -> scene.
    pub o_to_scene: Affine2,
    /// The visible part of the image: a convex polygon in original pixels.
    pub poly: Vec<PointF>,
    pub image_size: (u32, u32),
    /// White paper under the image (the output page), in scene coordinates.
    pub paper: Option<RectF>,
}

/// Stages 1 and 2: the whole oriented image, in work pixels. Available as soon as the size of
/// the image is known, before the analysis, and follows the orientation at once.
pub fn image_scene(doc: &Doc, idx: usize) -> Option<Scene> {
    let info = doc.images.get(idx)?.info?;
    let g = doc
        .project
        .image_geometry(idx, info.size, info.dpi_from_file)
        .ok()?;
    let work = g.work();
    let (ow, oh) = (info.size.0 as f64, info.size.1 as f64);
    Some(Scene {
        rect: RectF::new(0.0, 0.0, work.size.0 as f64, work.size.1 as f64),
        o_to_scene: work.xform,
        poly: rect_poly(&RectF::new(0.0, 0.0, ow, oh)),
        image_size: info.size,
        paper: None,
    })
}

/// Stages 3 to 6: one page.
///
/// - Deskew: the page rotated around the center of its outline, which stays at the origin, so
///   that it turns in place while a rotation handle is dragged.
/// - Select Content: the deskewed page (K).
/// - Margins: K, wide enough for the page with its margins.
/// - Output: the page with its margins, from its top left corner, on white paper.
pub fn page_scene(doc: &mut Doc, id: PageId, stage: Stage) -> Option<Scene> {
    let (outline, o_to_w, image_size, analyzed_rotation) = {
        let a = doc.images.get(id.image)?.display.as_ref()?;
        let p = a.page(id.sub)?;
        (
            p.outline.clone(),
            a.geometry().work().xform,
            (a.width, a.height),
            p.rotation,
        )
    };
    let w_to_o = o_to_w.inverse()?;
    let poly: Vec<PointF> = outline.iter().map(|&q| w_to_o.map(q)).collect();
    let rotation = doc.rotation_of(id).unwrap_or(analyzed_rotation);
    let scene = |rect, w_to_scene: Affine2, paper| Scene {
        rect,
        o_to_scene: o_to_w.then(&w_to_scene),
        poly: poly.clone(),
        image_size,
        paper,
    };
    if stage == Stage::Deskew {
        let c = RectF::bounding(&outline).center();
        let around = |deg: f64| Affine2::translate(-c.x, -c.y).then(&Affine2::rotate_deg(deg));
        // Bounds at the committed angle, so that the view does not zoom while dragging.
        let committed = around(doc.committed_rotation(id).unwrap_or(rotation));
        let pts: Vec<PointF> = outline.iter().map(|&q| committed.map(q)).collect();
        return Some(scene(RectF::bounding(&pts), around(rotation), None));
    }
    let frame = PageFrame { outline, rotation };
    let w_to_k = frame.work_to_page();
    let (pw, ph) = frame.page_size();
    let page = RectF::new(0.0, 0.0, pw, ph);
    match stage {
        Stage::Margins => {
            let rect = doc.plan(id).map_or(page, |pl| page.unite(&pl.page_rect));
            Some(scene(rect, w_to_k, None))
        }
        Stage::Output => {
            let pr = doc.plan(id).map_or(page, |pl| pl.page_rect);
            let rect = RectF::new(0.0, 0.0, pr.w, pr.h);
            Some(scene(
                rect,
                w_to_k.then(&Affine2::translate(-pr.x, -pr.y)),
                Some(rect),
            ))
        }
        _ => Some(scene(page, w_to_k, None)),
    }
}

pub fn scene_for(doc: &mut Doc, entry: PageId, stage: Stage) -> Option<Scene> {
    if stage.per_image() {
        image_scene(doc, entry.image)
    } else {
        page_scene(doc, entry, stage)
    }
}

/// Draws the image of a scene (or a gray placeholder without a texture).
pub fn paint_scene(painter: &Painter, scene: &Scene, tex: Option<&Tex>, xf: &Xf) {
    let to_screen = scene.o_to_scene.then(&xf.affine());
    let painter = match &scene.paper {
        Some(paper) => {
            let r = xf.rect(paper);
            painter.rect_filled(r, 0.0, Color32::WHITE);
            painter.with_clip_rect(r.intersect(painter.clip_rect()))
        }
        None => painter.clone(),
    };
    match tex {
        Some(t) => paint_image(
            &painter,
            t.id(),
            scene.image_size,
            &scene.poly,
            &to_screen,
            Color32::WHITE,
        ),
        None => {
            let pts = scene
                .poly
                .iter()
                .map(|&p| {
                    let s = to_screen.map(p);
                    pos2(s.x as f32, s.y as f32)
                })
                .collect();
            painter.add(Shape::convex_polygon(
                pts,
                Color32::from_gray(90),
                Stroke::NONE,
            ));
        }
    }
}

/// The cutter lines of a split, as segments in work pixels of a `w x h` image.
pub fn split_segments(layout: &SplitLayout, w: f64, h: f64) -> Vec<[PointF; 2]> {
    let seg = |l: &CutLine| [PointF::new(l.top * w, 0.0), PointF::new(l.bottom * w, h)];
    match layout {
        SplitLayout::SinglePageUncut => vec![],
        SplitLayout::SinglePageCut { left, right } => vec![seg(left), seg(right)],
        SplitLayout::TwoPages { split } => vec![seg(split)],
    }
}

/// The offcuts of a page cut out of an image (what lies outside the cutters).
fn offcuts(layout: &SplitLayout, w: f64, h: f64) -> Vec<Vec<PointF>> {
    match layout {
        SplitLayout::SinglePageCut { left, right } => vec![
            vec![
                PointF::new(0.0, 0.0),
                PointF::new(left.top * w, 0.0),
                PointF::new(left.bottom * w, h),
                PointF::new(0.0, h),
            ],
            vec![
                PointF::new(right.top * w, 0.0),
                PointF::new(w, 0.0),
                PointF::new(w, h),
                PointF::new(right.bottom * w, h),
            ],
        ],
        _ => vec![],
    }
}

/// The content box shown for a page: being dragged, or from the analysis.
pub fn content_box_of(doc: &Doc, id: PageId) -> Option<RectF> {
    match doc.live.content {
        Some((p, r)) if p == id => Some(r),
        _ => doc.display_page(id).and_then(|p| p.content_box),
    }
}

/// The non-interactive overlays of a stage: split lines, content boxes, page rects.
pub fn paint_overlays(
    painter: &Painter,
    doc: &mut Doc,
    stage: Stage,
    entry: PageId,
    scene: &Scene,
    xf: &Xf,
    thin: bool,
) {
    let w = if thin { 1.0 } else { 2.0 };
    let to_screen = xf.affine();
    match stage {
        Stage::Orientation | Stage::Deskew | Stage::Output => {}
        Stage::Split => {
            let Some(layout) = doc.split_of(entry.image) else {
                return;
            };
            let (iw, ih) = (scene.rect.w, scene.rect.h);
            for poly in offcuts(&layout, iw, ih) {
                let pts = poly.iter().map(|&p| xf.pos(p)).collect();
                painter.add(Shape::convex_polygon(
                    pts,
                    Color32::from_black_alpha(110),
                    Stroke::NONE,
                ));
            }
            for [a, b] in split_segments(&layout, iw, ih) {
                painter.line_segment([xf.pos(a), xf.pos(b)], Stroke::new(w, SPLIT));
            }
        }
        Stage::Content => {
            if let Some(r) = content_box_of(doc, entry) {
                paint_poly(
                    painter,
                    &rect_poly(&r),
                    &to_screen,
                    Stroke::new(w, CONTENT),
                    true,
                );
            }
        }
        Stage::Margins => {
            // The content with its padding.
            let plan = doc.plan(entry);
            let content = match &plan {
                Some(p) => p.has_content.then_some(p.content),
                None => content_box_of(doc, entry),
            };
            if let Some(plan) = plan {
                let pr = xf.rect(&plan.page_rect);
                let cr = content.map_or(Rect::NOTHING, |c| xf.rect(&c));
                if cr.is_positive() {
                    // Tint the margins: the bands of the page rect around the content.
                    let tint = Color32::from_rgba_unmultiplied(20, 170, 60, 40);
                    for band in [
                        Rect::from_min_max(pr.min, pos2(pr.max.x, cr.min.y)),
                        Rect::from_min_max(pos2(pr.min.x, cr.max.y), pr.max),
                        Rect::from_min_max(pos2(pr.min.x, cr.min.y), pos2(cr.min.x, cr.max.y)),
                        Rect::from_min_max(pos2(cr.max.x, cr.min.y), pos2(pr.max.x, cr.max.y)),
                    ] {
                        if band.is_positive() {
                            painter.rect_filled(band, 0.0, tint);
                        }
                    }
                }
                painter.rect_stroke(pr, 0.0, Stroke::new(w, PAGE_RECT), StrokeKind::Middle);
            }
            if let Some(c) = content {
                painter.rect_stroke(
                    xf.rect(&c),
                    0.0,
                    Stroke::new(1.0, CONTENT),
                    StrokeKind::Middle,
                );
            }
        }
    }
}

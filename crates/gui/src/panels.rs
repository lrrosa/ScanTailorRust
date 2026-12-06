//! The options of each stage, for the current page and for all pages.

use eframe::egui::{self, Color32, ComboBox, DragValue, Grid, RichText, Slider, Ui};
use scantailor_core::imageproc::RectF;
use scantailor_core::{
    ColorMode, DespeckleLevel, Dpi, HAlign, LayoutDirection, LayoutType, Margins, Orientation,
    OutputFormat, PageId, SplitLayout, ThresholdMethod, TiffCompression, VAlign,
};

use crate::doc::Doc;
use crate::stage::Stage;

/// What a panel asks the application to do.
pub enum Action {
    WriteAll,
    WritePages(Vec<PageId>),
    ChooseOutputDir,
}

const MM_PER_INCH: f64 = 25.4;

fn section(ui: &mut Ui, title: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(title).strong());
    ui.separator();
}

fn hint(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .small()
            .color(ui.visuals().weak_text_color()),
    );
}

/// The images or pages selected besides the current one, for "apply to selected".
fn selected_others(doc: &Doc, stage: Stage) -> Vec<PageId> {
    doc.selection
        .iter()
        .copied()
        .filter(|p| {
            if stage.per_image() {
                p.image != doc.current.image
            } else {
                *p != doc.current
            }
        })
        .collect()
}

/// "Apply to all" and "apply to selected" buttons; returns which one was clicked.
fn apply_buttons(ui: &mut Ui, doc: &Doc, stage: Stage, all: &str) -> (bool, Vec<PageId>) {
    let others = selected_others(doc, stage);
    let mut to_all = false;
    let mut to_selected = Vec::new();
    ui.horizontal_wrapped(|ui| {
        to_all = ui.button(all).clicked();
        if !others.is_empty()
            && ui
                .button(format!("Apply to {} selected", others.len()))
                .clicked()
        {
            to_selected = others.clone();
        }
    });
    (to_all, to_selected)
}

pub fn stage_panel(ui: &mut Ui, doc: &mut Doc, stage: Stage) -> Option<Action> {
    match stage {
        Stage::Orientation => orientation(ui, doc),
        Stage::Split => split(ui, doc),
        Stage::Deskew => deskew(ui, doc),
        Stage::Content => content(ui, doc),
        Stage::Margins => margins(ui, doc),
        Stage::Output => return output(ui, doc),
    }
    None
}

// ---- stage 1 ---------------------------------------------------------------------------------

fn turns(o: Orientation, delta: i32) -> Orientation {
    match (o.quarter_turns() as i32 + delta).rem_euclid(4) {
        0 => Orientation::None,
        1 => Orientation::Right,
        2 => Orientation::UpsideDown,
        _ => Orientation::Left,
    }
}

fn orientation_name(o: Orientation) -> &'static str {
    match o {
        Orientation::None => "none",
        Orientation::Right => "90° clockwise",
        Orientation::UpsideDown => "180°",
        Orientation::Left => "90° counter-clockwise",
    }
}

fn orientation(ui: &mut Ui, doc: &mut Doc) {
    let idx = doc.current.image;
    let global = doc.project.options.orientation;
    let current = doc.project.images[idx]
        .overrides
        .orientation
        .unwrap_or(global);
    section(ui, "This image");
    let mut new = None;
    ui.horizontal(|ui| {
        if ui.button("Rotate left").clicked() {
            new = Some(turns(current, -1));
        }
        if ui.button("Rotate right").clicked() {
            new = Some(turns(current, 1));
        }
        if ui.button("Reset").clicked() {
            new = Some(Orientation::None);
        }
    });
    ui.label(format!("Rotation: {}", orientation_name(current)));
    if let Some(o) = new {
        doc.update_image(idx, |ov| ov.orientation = (o != global).then_some(o));
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Orientation, "Apply to all images");
    if all {
        doc.set_options(|o| o.orientation = current);
        for i in 0..doc.images.len() {
            doc.update_image(i, |ov| ov.orientation = None);
        }
    }
    for p in selected {
        doc.update_image(p.image, |ov| {
            ov.orientation = (current != global).then_some(current)
        });
    }
}

// ---- stage 2 ---------------------------------------------------------------------------------

fn layout_name(t: LayoutType) -> &'static str {
    match t {
        LayoutType::Auto => "Automatic",
        LayoutType::SinglePageUncut => "One page",
        LayoutType::PagePlusOffcut => "One page with offcut",
        LayoutType::TwoPages => "Two pages",
    }
}

fn split(ui: &mut Ui, doc: &mut Doc) {
    let idx = doc.current.image;
    let global = doc.project.options.layout;
    let ov = doc.project.images[idx].overrides.clone();
    let manual = ov.split;
    let shown = manual.map_or(ov.layout.unwrap_or(global), |s| s.layout_type());
    section(ui, "This image");
    let mut chosen = None;
    for t in [
        LayoutType::Auto,
        LayoutType::SinglePageUncut,
        LayoutType::PagePlusOffcut,
        LayoutType::TwoPages,
    ] {
        if ui.radio(shown == t, layout_name(t)).clicked() && (shown != t || manual.is_some()) {
            chosen = Some(t);
        }
    }
    if let Some(t) = chosen {
        doc.update_image(idx, |o| {
            o.layout = (t != global).then_some(t);
            o.split = None;
        });
    }
    ui.add_space(4.0);
    match manual {
        Some(_) => {
            ui.horizontal(|ui| {
                ui.label("Split line: set by hand.");
                if ui.button("Detect again").clicked() {
                    doc.update_image(idx, |o| o.split = None);
                }
            });
        }
        None => {
            let detected = doc.split_of(idx).is_some();
            ui.label(if detected {
                "Split line: detected."
            } else {
                "Split line: not detected yet."
            });
        }
    }
    hint(ui, "Drag a line or its ends in the view to move it.");
    let (all, selected) = apply_buttons(ui, doc, Stage::Split, "Apply layout to all images");
    if all {
        doc.set_options(|o| o.layout = shown);
        for i in 0..doc.images.len() {
            doc.update_image(i, |o| o.layout = None);
        }
    }
    for p in &selected {
        doc.update_image(p.image, |o| {
            o.layout = (shown != global).then_some(shown);
            o.split = None;
        });
    }
    if let Some(s) = doc
        .split_of(idx)
        .filter(|s| *s != SplitLayout::SinglePageUncut)
        && ui
            .button("Use this split line for all images")
            .on_hover_text("For scans taken with the same setup.")
            .clicked()
    {
        for i in 0..doc.images.len() {
            doc.update_image(i, |o| o.split = Some(s));
        }
    }

    section(ui, "All images");
    let mut dir = doc.project.options.layout_direction;
    ui.horizontal(|ui| {
        ui.label("Page order:");
        ui.radio_value(&mut dir, LayoutDirection::Lr, "Left to right");
        ui.radio_value(&mut dir, LayoutDirection::Rl, "Right to left");
    });
    doc.set_options(|o| o.layout_direction = dir);
}

// ---- stage 3 ---------------------------------------------------------------------------------

fn deskew(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let po = doc.project.page_overrides(id);
    let page = doc.display_page(id).cloned();
    section(ui, "This page");
    let mut manual = po.rotation.is_some();
    let mut angle = doc.rotation_of(id).unwrap_or(0.0);
    let before = (manual, angle);
    ui.horizontal(|ui| {
        ui.radio_value(&mut manual, false, "Automatic");
        ui.radio_value(&mut manual, true, "Manual");
    });
    ui.horizontal(|ui| {
        ui.label("Rotation:");
        let r = ui.add(
            DragValue::new(&mut angle)
                .range(-45.0..=45.0)
                .speed(0.02)
                .fixed_decimals(2)
                .suffix("°"),
        );
        if r.changed() {
            manual = true;
        }
    });
    if (manual, angle) != before {
        let a = (angle * 100.0).round() / 100.0;
        doc.update_page(id, |o| o.rotation = manual.then_some(a));
    }
    match page.and_then(|p| p.skew) {
        Some(s) => {
            let text = format!(
                "Detected: {:+.2}° (confidence {:.2}{})",
                -s.angle,
                s.confidence,
                if s.reliable { "" } else { ", too low to apply" }
            );
            if s.reliable {
                ui.label(text);
            } else {
                ui.colored_label(Color32::from_rgb(230, 160, 40), text);
            }
        }
        None if manual => {}
        None => {
            ui.label("Detected: not yet.");
        }
    }
    hint(ui, "Drag the round handles in the view to rotate the page.");
    let (all, selected) = apply_buttons(ui, doc, Stage::Deskew, "Apply to all pages");
    if all {
        doc.set_options(|o| {
            o.deskew.mode = if manual {
                scantailor_core::Mode::Manual
            } else {
                scantailor_core::Mode::Auto
            };
            if manual {
                o.deskew.angle = angle;
            }
        });
        for p in doc.entries.clone() {
            doc.update_page(p, |o| o.rotation = None);
        }
    }
    for p in selected {
        doc.update_page(p, |o| o.rotation = manual.then_some(angle));
    }

    section(ui, "All pages");
    let mut max = doc.project.options.deskew.max_angle;
    ui.horizontal(|ui| {
        ui.label("Largest angle searched:");
        ui.add(
            DragValue::new(&mut max)
                .range(0.5..=45.0)
                .speed(0.1)
                .suffix("°"),
        );
    });
    doc.set_options(|o| o.deskew.max_angle = max);
}

// ---- stage 4 ---------------------------------------------------------------------------------

fn level_name(l: Option<DespeckleLevel>) -> &'static str {
    match l {
        None => "Off",
        Some(DespeckleLevel::Cautious) => "Cautious",
        Some(DespeckleLevel::Normal) => "Normal",
        Some(DespeckleLevel::Aggressive) => "Aggressive",
    }
}

const LEVELS: [Option<DespeckleLevel>; 4] = [
    None,
    Some(DespeckleLevel::Cautious),
    Some(DespeckleLevel::Normal),
    Some(DespeckleLevel::Aggressive),
];

fn content(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let po = doc.project.page_overrides(id);
    let page = doc.display_page(id).cloned();
    let dpi = doc.images[id.image]
        .display
        .as_ref()
        .map_or(300.0, |a| a.work_dpi as f64);
    section(ui, "This page");
    let mut manual = po.content_box.is_some();
    ui.horizontal(|ui| {
        ui.radio_value(&mut manual, false, "Automatic");
        ui.radio_value(&mut manual, true, "Manual");
    });
    if manual != po.content_box.is_some() {
        let b = if manual {
            let whole = page
                .as_ref()
                .map(|p| RectF::new(0.0, 0.0, p.page_size[0], p.page_size[1]));
            page.as_ref()
                .and_then(|p| p.content_box)
                .or(whole)
                .map(|r| [r.x, r.y, r.w, r.h])
        } else {
            None
        };
        doc.update_page(id, |o| o.content_box = b);
    }
    let mm = |px: f64| px * MM_PER_INCH / dpi;
    match crate::scene::content_box_of(doc, id) {
        Some(r) => {
            ui.label(format!(
                "Content: {:.1} × {:.1} mm, at {:.1}, {:.1} mm",
                mm(r.w),
                mm(r.h),
                mm(r.x),
                mm(r.y)
            ));
        }
        None if page.is_some() => {
            ui.label("No content found: a blank page.");
        }
        None => {
            ui.label("Not analyzed yet.");
        }
    }
    hint(
        ui,
        "Drag the edges, the corners or the inside of the box in the view.",
    );

    section(ui, "All pages");
    let opts = doc.project.options.content;
    let mut level = opts.enabled.then_some(opts.detection);
    ComboBox::from_label("Detection")
        .selected_text(level_name(level))
        .show_ui(ui, |ui| {
            for l in LEVELS {
                ui.selectable_value(&mut level, l, level_name(l));
            }
        });
    doc.set_options(|o| {
        o.content.enabled = level.is_some();
        if let Some(l) = level {
            o.content.detection = l;
        }
    });
    hint(ui, "Off: the whole page is the content.");
}

// ---- stage 5 ---------------------------------------------------------------------------------

fn margins(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let global = doc.project.options.page_layout.margins;
    let po = doc.project.page_overrides(id);
    let mut m = po.margins.unwrap_or(global);
    let before = m;
    section(ui, "This page");
    let linked_id = egui::Id::unique("margins linked");
    let mut linked = ui.data_mut(|d| *d.get_temp_mut_or(linked_id, true));
    Grid::new("margins").num_columns(4).show(ui, |ui| {
        let field = |ui: &mut Ui, v: &mut f64| {
            ui.add(
                DragValue::new(v)
                    .range(0.0..=200.0)
                    .speed(0.25)
                    .fixed_decimals(1)
                    .suffix(" mm"),
            )
            .changed()
        };
        let mut changed = None;
        ui.label("Top");
        if field(ui, &mut m.top) {
            changed = Some(m.top);
        }
        ui.label("Bottom");
        if field(ui, &mut m.bottom) {
            changed = Some(m.bottom);
        }
        ui.end_row();
        ui.label("Left");
        if field(ui, &mut m.left) {
            changed = Some(m.left);
        }
        ui.label("Right");
        if field(ui, &mut m.right) {
            changed = Some(m.right);
        }
        ui.end_row();
        if linked && let Some(v) = changed {
            m = Margins::uniform(v);
        }
    });
    if ui
        .checkbox(&mut linked, "Same margin on every side")
        .changed()
    {
        ui.data_mut(|d| d.insert_temp(linked_id, linked));
    }
    if m != before {
        doc.update_page(id, |o| o.margins = (m != global).then_some(m));
    }
    if po.margins.is_some() && ui.button("Use the margins of all pages").clicked() {
        doc.update_page(id, |o| o.margins = None);
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Margins, "Apply to all pages");
    if all {
        doc.set_options(|o| o.page_layout.margins = m);
        for p in doc.entries.clone() {
            doc.update_page(p, |o| o.margins = None);
        }
    }
    for p in selected {
        doc.update_page(p, |o| o.margins = (m != global).then_some(m));
    }
    if let Some(plan) = doc.plan(id) {
        ui.label(format!(
            "Page: {:.1} × {:.1} mm, {} × {} pixels",
            plan.size_mm[0], plan.size_mm[1], plan.output_size[0], plan.output_size[1]
        ));
    }

    section(ui, "All pages");
    let lo = doc.project.options.page_layout;
    let (mut v, mut h, mut matched) = (lo.vertical, lo.horizontal, lo.match_layout);
    ui.checkbox(&mut matched, "Give all pages the size of the largest one");
    ui.add_enabled_ui(matched, |ui| {
        ui.label("Alignment of the content on larger pages:");
        Grid::new("alignment").show(ui, |ui| {
            for va in [VAlign::Top, VAlign::Center, VAlign::Bottom] {
                for ha in [HAlign::Left, HAlign::Center, HAlign::Right] {
                    if align_cell(ui, v == va && h == ha).clicked() {
                        v = va;
                        h = ha;
                    }
                }
                ui.end_row();
            }
        });
    });
    doc.set_options(|o| {
        o.page_layout.vertical = v;
        o.page_layout.horizontal = h;
        o.page_layout.match_layout = matched;
    });
}

/// A cell of the alignment grid: a dot, filled when chosen.
fn align_cell(ui: &mut Ui, on: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(24.0, 20.0), egui::Sense::click());
    let v = ui.style().interact_selectable(&resp, on);
    let painter = ui.painter();
    painter.rect(
        rect,
        3.0,
        v.weak_bg_fill,
        v.bg_stroke,
        egui::StrokeKind::Inside,
    );
    if on {
        painter.circle_filled(rect.center(), 4.5, v.fg_stroke.color);
    } else {
        painter.circle_stroke(
            rect.center(),
            3.5,
            egui::Stroke::new(1.0, v.fg_stroke.color),
        );
    }
    resp
}

// ---- stage 6 ---------------------------------------------------------------------------------

fn color_name(c: ColorMode) -> &'static str {
    match c {
        ColorMode::BlackAndWhite => "Black and white",
        ColorMode::ColorGrayscale => "Color / grayscale",
        ColorMode::Mixed => "Mixed",
    }
}

fn method_name(m: ThresholdMethod) -> &'static str {
    match m {
        ThresholdMethod::Otsu => "Otsu (global)",
        ThresholdMethod::Sauvola => "Sauvola",
        ThresholdMethod::Wolf => "Wolf",
        ThresholdMethod::Window => "Window",
        ThresholdMethod::Bradley => "Bradley",
        ThresholdMethod::Grad => "Grad",
        ThresholdMethod::EdgePlus => "EdgePlus",
        ThresholdMethod::BlurDiv => "BlurDiv",
        ThresholdMethod::EdgeDiv => "EdgeDiv",
    }
}

fn output(ui: &mut Ui, doc: &mut Doc) -> Option<Action> {
    let mut action = None;
    let id = doc.current;
    let oo = doc.project.options.output.clone();
    let po = doc.project.page_overrides(id);
    section(ui, "This page");
    let mut color = po.color_mode.unwrap_or(oo.color_mode);
    for c in [
        ColorMode::BlackAndWhite,
        ColorMode::ColorGrayscale,
        ColorMode::Mixed,
    ] {
        ui.radio_value(&mut color, c, color_name(c));
    }
    if Some(color) != po.color_mode && (po.color_mode.is_some() || color != oo.color_mode) {
        doc.update_page(id, |o| {
            o.color_mode = (color != oo.color_mode).then_some(color)
        });
    }
    let mut thickness = po.threshold_adjustment.unwrap_or(oo.threshold.adjustment);
    ui.add_enabled_ui(color == ColorMode::BlackAndWhite, |ui| {
        ui.horizontal(|ui| {
            ui.label("Thickness:");
            ui.add(Slider::new(&mut thickness, -50..=50));
        });
    });
    if thickness != po.threshold_adjustment.unwrap_or(oo.threshold.adjustment) {
        doc.update_page(id, |o| {
            o.threshold_adjustment = (thickness != oo.threshold.adjustment).then_some(thickness)
        });
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Output, "Apply to all pages");
    if all {
        doc.set_options(|o| {
            o.output.color_mode = color;
            o.output.threshold.adjustment = thickness;
        });
        for p in doc.entries.clone() {
            doc.update_page(p, |o| {
                o.color_mode = None;
                o.threshold_adjustment = None;
            });
        }
    }
    for p in selected {
        doc.update_page(p, |o| {
            o.color_mode = (color != oo.color_mode).then_some(color);
            o.threshold_adjustment = (thickness != oo.threshold.adjustment).then_some(thickness);
        });
    }
    let path = doc.project.output_path(id);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("File: {name}"));
        if doc.written.contains(&id) {
            ui.colored_label(Color32::from_rgb(60, 180, 90), "written");
        }
    });
    if ui
        .add_enabled(doc.batch.is_none(), egui::Button::new("Write this page"))
        .clicked()
    {
        action = Some(Action::WritePages(vec![id]));
    }

    section(ui, "All pages");
    let mut o = oo.clone();
    Grid::new("output options").num_columns(2).show(ui, |ui| {
        ui.label("Resolution:");
        ui.horizontal(|ui| {
            let mut dpi = o.dpi.x;
            ComboBox::from_id_salt("dpi presets")
                .selected_text(format!("{dpi} DPI"))
                .width(90.0)
                .show_ui(ui, |ui| {
                    for d in [150, 200, 300, 400, 600, 1200] {
                        ui.selectable_value(&mut dpi, d, format!("{d} DPI"));
                    }
                });
            ui.add(DragValue::new(&mut dpi).range(50..=2400).speed(5));
            o.dpi = Dpi::square(dpi);
        });
        ui.end_row();

        ui.label("Threshold:");
        ComboBox::from_id_salt("threshold method")
            .selected_text(method_name(o.threshold.method))
            .show_ui(ui, |ui| {
                for m in ThresholdMethod::ALL {
                    ui.selectable_value(&mut o.threshold.method, m, method_name(m));
                }
            });
        ui.end_row();
        let local = o.threshold.method != ThresholdMethod::Otsu;
        ui.label("Window:");
        ui.add_enabled(
            local,
            DragValue::new(&mut o.threshold.window_size)
                .range(3..=2000)
                .suffix(" px"),
        );
        ui.end_row();
        ui.label("Coefficient:");
        ui.add_enabled(
            local,
            DragValue::new(&mut o.threshold.coef)
                .range(0.0..=5.0)
                .speed(0.01)
                .fixed_decimals(2),
        );
        ui.end_row();
        ui.label("Despeckle:");
        ComboBox::from_id_salt("despeckle")
            .selected_text(level_name(o.despeckle))
            .show_ui(ui, |ui| {
                for l in LEVELS {
                    ui.selectable_value(&mut o.despeckle, l, level_name(l));
                }
            });
        ui.end_row();
    });
    ui.checkbox(&mut o.white_margins, "White margins (color pages)");
    ui.add_enabled(
        o.white_margins,
        egui::Checkbox::new(&mut o.normalize_illumination, "Even out the illumination"),
    );
    ui.horizontal(|ui| {
        ui.label("Format:");
        ui.radio_value(&mut o.format, OutputFormat::Tiff, "TIFF");
        ui.radio_value(&mut o.format, OutputFormat::Png, "PNG");
        if o.format == OutputFormat::Tiff {
            ComboBox::from_id_salt("compression")
                .selected_text(format!("{:?}", o.tiff_compression))
                .width(80.0)
                .show_ui(ui, |ui| {
                    for c in [
                        TiffCompression::Lzw,
                        TiffCompression::Deflate,
                        TiffCompression::Packbits,
                        TiffCompression::None,
                    ] {
                        ui.selectable_value(&mut o.tiff_compression, c, format!("{c:?}"));
                    }
                });
        }
    });
    if o != oo {
        doc.set_options(|opts| opts.output = o);
    }
    let dir = doc.project.output_dir.display().to_string();
    ui.horizontal(|ui| {
        ui.label("Folder:");
        if ui.small_button("Change…").clicked() {
            action = Some(Action::ChooseOutputDir);
        }
    });
    let chars = (ui.available_width() / 6.5) as usize;
    ui.label(crate::view::elide(&dir, chars))
        .on_hover_text(&dir);
    ui.add_space(6.0);
    if doc.batch.is_none() && ui.button("Write all pages").clicked() {
        action = Some(Action::WriteAll);
    }
    action
}

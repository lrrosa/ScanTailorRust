//! The options of each stage, for the current page and for all pages.

use eframe::egui::emath::Numeric;
use eframe::egui::{
    self, Color32, ComboBox, DragValue, Grid, RichText, Slider, SliderClamping, Ui,
};
use scantailor_core::{
    ColorMode, DEPTH_PERCEPTION_RANGE, DespeckleLevel, Despeckling, DewarpMode, Dpi, Filter,
    FilterSetting, HAlign, LayoutDirection, LayoutType, Margins, Mode, Orientation,
    OrientationSource, OutputFormat, OutputStatus, PageId, PageOverrides, PdfBilevelCompression,
    PdfImageCompression, PdfOptions, PictureShape, Posterize, SplitDetection, SplitLayout,
    TextColor, ThresholdMethod, TiffCompression, VAlign, language_of_text, language_tag,
};

use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};

use scantailor_core::ocr;
use scantailor_core::pdf::write::DEFAULT_OCR_LANGUAGES;
use scantailor_core::stages::color::PageColors;

use crate::doc::{Doc, ZoneTool};
use crate::i18n::{self, tr, trc, trn};
use crate::stage::Stage;

/// What a panel asks the application to do.
pub enum Action {
    WriteAll,
    /// The pages whose output files are not up to date.
    WriteChanged,
    WritePages(Vec<PageId>),
    ChooseOutputDir,
    /// Put the written pages in a PDF file.
    ExportPdf,
    /// Make zones of the pictures found on a page.
    FindPictures(PageId),
}

const MM_PER_INCH: f64 = 25.4;

/// The color of texts that ask for a look.
const WARNING: Color32 = Color32::from_rgb(230, 160, 40);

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

/// A number to drag or to type, within `range`. One out of it already, as a project made with
/// the other programs may have, stays until it is changed: looking at a panel changes nothing.
pub fn number<T: Numeric>(value: &mut T, range: RangeInclusive<T>) -> DragValue<'_> {
    DragValue::new(value)
        .range(range)
        .clamp_existing_to_range(false)
}

/// [`number`] with a slider.
fn slider<T: Numeric>(value: &mut T, range: RangeInclusive<T>) -> Slider<'_> {
    Slider::new(value, range).clamping(SliderClamping::Edits)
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
                .button(trn!(
                    "Apply to {n} selected",
                    "Apply to {n} selected",
                    others.len()
                ))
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
        Orientation::None => tr!("none"),
        Orientation::Right => tr!("90° clockwise"),
        Orientation::UpsideDown => "180°",
        Orientation::Left => tr!("90° counter-clockwise"),
    }
}

fn orientation(ui: &mut Ui, doc: &mut Doc) {
    let idx = doc.current.image;
    let (current, source) = doc.project.orientation_of(idx);
    section(ui, tr!("This image"));
    // An orientation of its own, or none.
    let mut new = None;
    // Wrapped, as the texts of other languages may be longer.
    ui.horizontal_wrapped(|ui| {
        if ui.button(tr!("Rotate left")).clicked() {
            new = Some(Some(turns(current, -1)));
        }
        if ui.button(tr!("Rotate right")).clicked() {
            new = Some(Some(turns(current, 1)));
        }
        if ui
            .button(tr!("Reset"))
            .on_hover_text(tr!(
                "Back to the orientation found in the text, or else to that of all images"
            ))
            .clicked()
        {
            new = Some(None);
        }
    });
    ui.label(tr!("Rotation: {angle}", angle = orientation_name(current)));
    if source == OrientationSource::Detected {
        hint(ui, tr!("Found in the text of the image."));
    }
    if let Some(odd) = doc.aspect_outliers().into_iter().find(|o| o.image == idx) {
        ui.colored_label(
            WARNING,
            tr!(
                "Its width/height ({aspect}) differs from that of most images ({median}): \
                 check its orientation.",
                aspect = i18n::decimal(odd.aspect, 2),
                median = i18n::decimal(odd.median, 2)
            ),
        );
    }
    if doc.maybe_upside_down(idx) {
        ui.colored_label(
            WARNING,
            tr!(
                "Its text looks upside down, but there is too little of it to turn the image \
                 for it: check its orientation."
            ),
        );
    }
    // An orientation set by hand is the image's own even where the automatic one is the same:
    // the next analysis, which looks at the text only without one, could find another.
    if let Some(o) = new {
        doc.update_image(idx, |ov| ov.orientation = o);
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Orientation, tr!("Apply to all images"));
    if all {
        doc.set_options(|o| o.orientation = current);
        for i in 0..doc.images.len() {
            // Those turned by hand, this one among them, would go back to what their text shows.
            doc.update_image(i, |ov| {
                ov.orientation = ov.orientation.map(|_| current);
            });
        }
    }
    for p in selected {
        doc.update_image(p.image, |ov| ov.orientation = Some(current));
    }

    section(ui, tr!("All images"));
    let mut detect = doc.project.options.detect_orientation;
    if ui
        .checkbox(&mut detect, tr!("Find the orientation in the text"))
        .changed()
    {
        doc.set_options(|o| o.detect_orientation = detect);
    }
    hint(
        ui,
        tr!(
            "Turns the images whose lines of text run up or down, or that are upside down. \
             Images without enough text keep the orientation applied to all images."
        ),
    );
}

// ---- stage 2 ---------------------------------------------------------------------------------

fn layout_name(t: LayoutType) -> &'static str {
    match t {
        LayoutType::Auto => trc!("layout", "Automatic"),
        LayoutType::SinglePageUncut => tr!("One page"),
        LayoutType::PagePlusOffcut => tr!("One page with offcut"),
        LayoutType::TwoPages => tr!("Two pages"),
    }
}

fn split(ui: &mut Ui, doc: &mut Doc) {
    let idx = doc.current.image;
    let global = doc.project.options.layout;
    let ov = doc.project.images[idx].overrides.clone();
    let manual = ov.split;
    let shown = manual.map_or(ov.layout.unwrap_or(global), |s| s.layout_type());
    section(ui, tr!("This image"));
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
            ui.horizontal_wrapped(|ui| {
                ui.label(tr!("Split line: set by hand."));
                if ui.button(tr!("Detect again")).clicked() {
                    doc.update_image(idx, |o| o.split = None);
                }
            });
        }
        None => {
            let detected = doc.split_of(idx).is_some();
            ui.label(if detected {
                tr!("Split line: detected.")
            } else {
                tr!("Split line: not detected yet.")
            });
        }
    }
    hint(ui, tr!("Drag a line or its ends in the view to move it."));
    let (all, selected) = apply_buttons(ui, doc, Stage::Split, tr!("Apply layout to all images"));
    // A split line set by hand stays where it is of this layout, and gives way where it is of
    // another. The automatic layout agrees with any, as in ScanTailor, but the lines of the
    // images selected are found again.
    let conflicts = |s: &SplitLayout| s.layout_type() != shown;
    if all {
        doc.set_options(|o| o.layout = shown);
        for i in 0..doc.images.len() {
            doc.update_image(i, |o| {
                o.layout = None;
                if shown != LayoutType::Auto && o.split.as_ref().is_some_and(conflicts) {
                    o.split = None;
                }
            });
        }
    }
    for p in &selected {
        doc.update_image(p.image, |o| {
            o.layout = (shown != global).then_some(shown);
            if o.split.as_ref().is_some_and(conflicts) {
                o.split = None;
            }
        });
    }
    if let Some(s) = doc
        .split_of(idx)
        .filter(|s| *s != SplitLayout::SinglePageUncut)
        && ui
            .button(tr!("Use this split line for all images"))
            .on_hover_text(tr!("For scans taken with the same setup."))
            .clicked()
    {
        for i in 0..doc.images.len() {
            doc.update_image(i, |o| o.split = Some(s));
        }
    }

    section(ui, tr!("All images"));
    let mut dir = doc.project.options.layout_direction;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr!("Page order:"));
        ui.radio_value(&mut dir, LayoutDirection::Lr, tr!("Left to right"));
        ui.radio_value(&mut dir, LayoutDirection::Rl, tr!("Right to left"));
    });
    doc.set_options(|o| o.layout_direction = dir);
    let mut detection = doc.project.options.split_detection;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr!("Find the cut:"));
        ui.radio_value(
            &mut detection,
            SplitDetection::Whitespace,
            tr!("In the whitespace"),
        )
        .on_hover_text(tr!(
            "The widest whitespace between the pages, then the fold where the scan shows one."
        ));
        ui.radio_value(&mut detection, SplitDetection::Lines, tr!("At lines"))
            .on_hover_text(tr!(
                "As ScanTailor does: vertical lines first (the fold, the edges of the paper), \
                 then the whitespace."
            ));
    });
    doc.set_options(|o| o.split_detection = detection);
}

// ---- stage 3 ---------------------------------------------------------------------------------

fn deskew(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let po = doc.project.page_overrides(id);
    let page = doc.display_page(id).cloned();
    section(ui, tr!("This page"));
    // With an angle of its own, or with the one set for all pages.
    let mut manual = po.rotation.is_some() || doc.project.options.deskew.mode == Mode::Manual;
    let mut angle = doc.rotation_of(id).unwrap_or(0.0);
    let before = (manual, angle);
    ui.horizontal(|ui| {
        ui.radio_value(&mut manual, false, tr!("Automatic"));
        ui.radio_value(&mut manual, true, tr!("Manual"));
    });
    ui.horizontal(|ui| {
        ui.label(tr!("Rotation:"));
        let r = ui.add(
            number(&mut angle, -45.0..=45.0)
                .speed(0.02)
                .fixed_decimals(2)
                .suffix("°")
                .custom_parser(i18n::parse_number),
        );
        if r.changed() {
            manual = true;
        }
    });
    if (manual, angle) != before {
        let a = (angle * 100.0).round() / 100.0;
        if manual {
            doc.update_page(id, |o| o.rotation = Some(a));
        } else {
            doc.deskew_by_text(id);
        }
    }
    match page
        .as_ref()
        .and_then(|p| Some((p.skew?, p.skew_applied())))
    {
        Some((s, applied)) => {
            let angle = i18n::signed(-s.angle, 2);
            let confidence = i18n::decimal(s.confidence, 2);
            let text = if applied {
                tr!(
                    "Detected: {angle}° (confidence {confidence})",
                    angle = angle,
                    confidence = confidence
                )
            } else if s.reliable {
                tr!(
                    "Detected: {angle}° (confidence {confidence}), not applied to a page \
                     without content",
                    angle = angle,
                    confidence = confidence
                )
            } else {
                tr!(
                    "Detected: {angle}° (confidence {confidence}, too low to apply)",
                    angle = angle,
                    confidence = confidence
                )
            };
            if applied {
                ui.label(text);
            } else {
                ui.colored_label(WARNING, text);
            }
        }
        None if manual => {}
        None => {
            ui.label(tr!("Detected: not yet."));
        }
    }
    hint(
        ui,
        tr!("Drag the round handles in the view to rotate the page."),
    );
    let (all, selected) = apply_buttons(ui, doc, Stage::Deskew, tr!("Apply to all pages"));
    if all {
        doc.set_options(|o| {
            o.deskew.mode = if manual { Mode::Manual } else { Mode::Auto };
            if manual {
                o.deskew.angle = angle;
            }
        });
        doc.update_all_pages(|o| o.rotation = None);
    }
    for p in selected {
        doc.update_page(p, |o| o.rotation = manual.then_some(angle));
    }

    section(ui, tr!("All pages"));
    let mut max = doc.project.options.deskew.max_angle;
    ui.horizontal(|ui| {
        ui.label(tr!("Largest angle searched:"));
        ui.add(
            number(&mut max, 0.5..=45.0)
                .speed(0.1)
                .suffix("°")
                .custom_parser(i18n::parse_number),
        );
    });
    doc.set_options(|o| o.deskew.max_angle = max);
}

// ---- stage 4 ---------------------------------------------------------------------------------

fn level_name(l: Option<DespeckleLevel>) -> &'static str {
    match l {
        None => tr!("Off"),
        Some(DespeckleLevel::Cautious) => tr!("Cautious"),
        Some(DespeckleLevel::Normal) => tr!("Normal"),
        Some(DespeckleLevel::Aggressive) => tr!("Aggressive"),
    }
}

/// A list of the levels of despeckling.
fn level_combo(ui: &mut Ui, id: &str, level: &mut Option<DespeckleLevel>) {
    ComboBox::from_id_salt(id)
        .selected_text(level_name(*level))
        .show_ui(ui, |ui| {
            for l in LEVELS {
                ui.selectable_value(level, l, level_name(l));
            }
        });
}

fn dewarp_name(m: DewarpMode) -> &'static str {
    match m {
        DewarpMode::Off => tr!("Off"),
        DewarpMode::Auto => tr!("Automatic"),
        DewarpMode::Trapezoid => tr!("Trapezoid"),
        DewarpMode::Marginal => tr!("From the paper's edges"),
        DewarpMode::Manual => tr!("By hand"),
    }
}

/// The dewarping of a page or of every page.
fn dewarp_combo(ui: &mut Ui, salt: &str, mode: &mut DewarpMode) {
    ComboBox::from_id_salt(salt)
        .selected_text(dewarp_name(*mode))
        .show_ui(ui, |ui| {
            ui.selectable_value(mode, DewarpMode::Off, dewarp_name(DewarpMode::Off));
            ui.selectable_value(mode, DewarpMode::Auto, dewarp_name(DewarpMode::Auto))
                .on_hover_text(tr!(
                    "Straightens lines of text curved near the spine of a book. Pages whose \
                     lines are straight stay as they are."
                ));
            ui.selectable_value(
                mode,
                DewarpMode::Trapezoid,
                dewarp_name(DewarpMode::Trapezoid),
            )
            .on_hover_text(tr!(
                "For a page photographed at an angle: its lines of text are taken as straight."
            ));
            ui.selectable_value(
                mode,
                DewarpMode::Marginal,
                dewarp_name(DewarpMode::Marginal),
            )
            .on_hover_text(tr!(
                "For pages that curl up near the spine, scanned on a dark background: the \
                 curves follow the top and the bottom edges of the paper."
            ));
            ui.selectable_value(mode, DewarpMode::Manual, dewarp_name(DewarpMode::Manual))
                .on_hover_text(tr!(
                    "The curves of each page set by hand, in the output stage; until they are, \
                     those of the automatic mode."
                ));
        });
}

/// How the content of a page is found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentMode {
    Automatic,
    Manual,
    Blank,
}

impl ContentMode {
    fn of(o: &PageOverrides) -> Self {
        if o.blank {
            ContentMode::Blank
        } else if o.full_page || o.content_box.is_some() {
            ContentMode::Manual
        } else {
            ContentMode::Automatic
        }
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
    let whole = doc.whole_page(id);
    section(ui, tr!("This page"));
    let before = ContentMode::of(&po);
    let mut mode = before;
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(&mut mode, ContentMode::Automatic, tr!("Automatic"))
            .on_hover_text(tr!("The Delete key also brings the page back to it."));
        ui.radio_value(&mut mode, ContentMode::Manual, tr!("Manual"));
        ui.radio_value(&mut mode, ContentMode::Blank, tr!("Blank"));
    });
    // A new manual content box, or none (automatic or blank), when it changes.
    let mut new_box = None;
    if mode != before {
        new_box = Some(if mode == ContentMode::Manual {
            page.as_ref().and_then(|p| p.content_box).or(whole)
        } else {
            None
        });
    }
    if ui
        .add_enabled(whole.is_some(), egui::Button::new(tr!("Whole page")))
        .on_hover_text(tr!(
            "The whole page is the content, or only the paper when a dark border surrounds it."
        ))
        .clicked()
    {
        mode = ContentMode::Manual;
        new_box = Some(whole);
    }
    if let Some(b) = new_box {
        doc.update_page(id, |o| {
            o.content_box = b.map(|r| [r.x, r.y, r.w, r.h]);
            o.blank = mode == ContentMode::Blank;
            o.full_page = false;
        });
    }
    let mm = |px: f64| i18n::decimal(px * MM_PER_INCH / dpi, 1);
    match crate::scene::content_box_of(doc, id) {
        _ if mode == ContentMode::Blank => {
            ui.label(tr!(
                "A blank page: written white, with the size of the other pages, and not \
                 deskewed."
            ));
        }
        Some(r) => {
            ui.label(tr!(
                "Content: {width} × {height} mm, at {x}, {y} mm",
                width = mm(r.w),
                height = mm(r.h),
                x = mm(r.x),
                y = mm(r.y)
            ));
        }
        None if page.is_some() => {
            ui.label(tr!("No content found: a blank page."));
        }
        None => {
            ui.label(tr!("Not analyzed yet."));
        }
    }
    if mode != ContentMode::Blank {
        hint(
            ui,
            tr!("Drag the edges, the corners or the inside of the box in the view."),
        );
    }

    section(ui, tr!("All pages"));
    let opts = doc.project.options.content;
    let mut level = opts.enabled.then_some(opts.detection);
    ComboBox::new("detection", tr!("Detection"))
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
    hint(
        ui,
        tr!(
            "Off: the whole page is the content, or only the paper when a dark border \
             surrounds it."
        ),
    );
    let mut padding = opts.padding;
    ui.horizontal(|ui| {
        ui.label(tr!("Padding:"));
        ui.add(
            number(&mut padding, 0.0..=20.0)
                .speed(0.05)
                .fixed_decimals(1)
                .suffix(" mm")
                .custom_parser(i18n::parse_number),
        );
    });
    hint(
        ui,
        tr!(
            "Added around every content box, inside the page: what lies there is kept too, like \
             accents and descenders that a tight box would cut."
        ),
    );
    doc.set_options(|o| o.content.padding = padding);
}

// ---- stage 5 ---------------------------------------------------------------------------------

fn margins(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let global = doc.project.options.page_layout.margins;
    let po = doc.project.page_overrides(id);
    let mut m = po.margins.unwrap_or(global);
    let before = m;
    section(ui, tr!("This page"));
    let linked_id = egui::Id::unique("margins linked");
    let mut linked = ui.data_mut(|d| *d.get_temp_mut_or(linked_id, true));
    // Those of a page that differ are not, as in ScanTailor: one changed would take the others
    // with it.
    linked &= m == Margins::uniform(m.top);
    Grid::new("margins").num_columns(4).show(ui, |ui| {
        let field = |ui: &mut Ui, v: &mut f64| {
            ui.add(
                number(v, 0.0..=200.0)
                    .speed(0.25)
                    .fixed_decimals(1)
                    .suffix(" mm")
                    .custom_parser(i18n::parse_number),
            )
            .changed()
        };
        let mut changed = None;
        ui.label(tr!("Top"));
        if field(ui, &mut m.top) {
            changed = Some(m.top);
        }
        ui.label(tr!("Bottom"));
        if field(ui, &mut m.bottom) {
            changed = Some(m.bottom);
        }
        ui.end_row();
        ui.label(tr!("Left"));
        if field(ui, &mut m.left) {
            changed = Some(m.left);
        }
        ui.label(tr!("Right"));
        if field(ui, &mut m.right) {
            changed = Some(m.right);
        }
        ui.end_row();
        if linked && let Some(v) = changed {
            m = Margins::uniform(v);
        }
    });
    if ui
        .checkbox(&mut linked, tr!("Same margin on every side"))
        .changed()
    {
        ui.data_mut(|d| d.insert_temp(linked_id, linked));
        if linked {
            m = Margins::uniform(m.left.min(m.top).min(m.right).min(m.bottom));
        }
    }
    if m != before {
        doc.update_page(id, |o| o.margins = (m != global).then_some(m));
    }
    if po.margins.is_some() && ui.button(tr!("Use the margins of all pages")).clicked() {
        doc.update_page(id, |o| o.margins = None);
    }
    // Whether this page takes part in the matched size: off for a sheet of another size.
    let matched_all = doc.project.options.page_layout.match_layout;
    let mut matched = po.match_layout.unwrap_or(matched_all);
    if ui
        .checkbox(&mut matched, tr!("Same size as the other pages"))
        .on_hover_text(tr!(
            "The pages with this on get the size of the largest of them. Off for a sheet of \
             another size, such as an insert: its own content and margins give its size, and \
             the other pages do not take it."
        ))
        .changed()
    {
        doc.update_page(id, |o| {
            o.match_layout = (matched != matched_all).then_some(matched)
        });
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Margins, tr!("Apply to all pages"));
    if all {
        doc.set_options(|o| {
            o.page_layout.margins = m;
            o.page_layout.match_layout = matched;
        });
        doc.update_all_pages(|o| {
            o.margins = None;
            o.match_layout = None;
        });
    }
    for p in selected {
        doc.update_page(p, |o| {
            o.margins = (m != global).then_some(m);
            o.match_layout = (matched != matched_all).then_some(matched);
        });
    }
    if let Some(plan) = doc.plan(id) {
        ui.label(tr!(
            "Page: {width} × {height} mm, {columns} × {rows} pixels",
            width = i18n::decimal(plan.size_mm[0], 1),
            height = i18n::decimal(plan.size_mm[1], 1),
            columns = plan.output_size[0],
            rows = plan.output_size[1]
        ));
    }

    section(ui, tr!("All pages"));
    let lo = doc.project.options.page_layout;
    let (mut v, mut h, mut matched) = (lo.vertical, lo.horizontal, lo.match_layout);
    let mut auto_margins = lo.auto_margins;
    ui.checkbox(&mut auto_margins, tr!("Margins from the paper"))
        .on_hover_text(tr!(
            "The margins of each page are the paper around its content: the page is the paper \
             where the scan shows its edges, else the whole scan. A page with its own margins \
             keeps them."
        ));
    ui.checkbox(
        &mut matched,
        tr!("Give all pages the size of the largest one"),
    );
    ui.add_enabled_ui(matched, |ui| {
        ui.label(tr!("Alignment of the content on larger pages:"));
        Grid::new("alignment").show(ui, |ui| {
            for va in [VAlign::Top, VAlign::Center, VAlign::Bottom] {
                for ha in [HAlign::Left, HAlign::Center, HAlign::Right] {
                    let on = (v == va || matches!(v, VAlign::Original | VAlign::Auto))
                        && (h == ha || matches!(h, HAlign::Original | HAlign::Auto));
                    if align_cell(ui, on).clicked() {
                        v = va;
                        h = ha;
                    }
                }
                ui.end_row();
            }
        });
        // How each axis is placed: as in the grid, as on the paper, or automatically.
        #[derive(Clone, Copy, PartialEq)]
        enum Place {
            Grid,
            Paper,
            Auto,
        }
        let place_name = |p: Place| match p {
            Place::Grid => tr!("As chosen above"),
            Place::Paper => tr!("As on the paper"),
            Place::Auto => tr!("Nearest side or center"),
        };
        let place_hint = tr!(
            "As on the paper: the extra space goes on each side of the content in the proportion \
             of the paper there in the scan. Nearest side or center: the content goes to the side \
             of the paper it is near, if the paper on the other is more than three times as \
             large, else to the center."
        );
        let mut hp = match h {
            HAlign::Original => Place::Paper,
            HAlign::Auto => Place::Auto,
            _ => Place::Grid,
        };
        let mut vp = match v {
            VAlign::Original => Place::Paper,
            VAlign::Auto => Place::Auto,
            _ => Place::Grid,
        };
        Grid::new("alignment places").show(ui, |ui| {
            for (label, place, salt) in [
                (tr!("Horizontally:"), &mut hp, "h place"),
                (tr!("Vertically:"), &mut vp, "v place"),
            ] {
                ui.label(label);
                ComboBox::from_id_salt(salt)
                    .selected_text(place_name(*place))
                    .show_ui(ui, |ui| {
                        for p in [Place::Grid, Place::Paper, Place::Auto] {
                            ui.selectable_value(place, p, place_name(p));
                        }
                    })
                    .response
                    .on_hover_text(place_hint);
                ui.end_row();
            }
        });
        h = match hp {
            Place::Paper => HAlign::Original,
            Place::Auto => HAlign::Auto,
            Place::Grid if matches!(h, HAlign::Original | HAlign::Auto) => HAlign::Center,
            Place::Grid => h,
        };
        v = match vp {
            Place::Paper => VAlign::Original,
            Place::Auto => VAlign::Auto,
            Place::Grid if matches!(v, VAlign::Original | VAlign::Auto) => VAlign::Top,
            Place::Grid => v,
        };
    });
    doc.set_options(|o| {
        o.page_layout.vertical = v;
        o.page_layout.horizontal = h;
        o.page_layout.match_layout = matched;
        o.page_layout.auto_margins = auto_margins;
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
        ColorMode::BlackAndWhite => tr!("Black and white"),
        ColorMode::ColorGrayscale => tr!("Color / grayscale"),
        ColorMode::Mixed => tr!("Mixed"),
        ColorMode::Auto => trc!("color mode", "Automatic"),
    }
}

fn zone_tool_name(t: ZoneTool) -> &'static str {
    match t {
        ZoneTool::Fill => tr!("An area filled with white"),
        ZoneTool::Picture => tr!("A picture"),
        ZoneTool::Text => tr!("An area of text"),
        ZoneTool::OcrIgnore => tr!("An area OCR does not read"),
        ZoneTool::OcrUp => tr!("Text that runs upwards (OCR)"),
        ZoneTool::OcrDown => tr!("Text that runs downwards (OCR)"),
    }
}

/// How the lines of text of a page run on it, by the turn that makes them upright.
fn text_direction_name(o: Orientation) -> &'static str {
    match o {
        Orientation::None => tr!("Upright"),
        Orientation::Right => tr!("Upwards"),
        Orientation::Left => tr!("Downwards"),
        Orientation::UpsideDown => tr!("Upside down"),
    }
}

fn picture_shape_name(s: PictureShape) -> &'static str {
    match s {
        PictureShape::Free => tr!("Free shape"),
        PictureShape::Rectangular => tr!("Rectangular"),
        PictureShape::Off => tr!("Off"),
    }
}

fn text_color_name(t: TextColor) -> &'static str {
    match t {
        TextColor::Black => tr!("Black"),
        TextColor::Original => tr!("Its colors"),
        TextColor::Reduced => tr!("A few colors"),
    }
}

/// What the automatic color mode made of a page.
fn colors_name(c: PageColors) -> &'static str {
    match c {
        PageColors::BlackAndWhite => tr!("black and white"),
        PageColors::Grayscale => tr!("grayscale"),
        PageColors::Mixed => tr!("mixed (text and pictures)"),
        PageColors::Color => tr!("color"),
    }
}

/// The filters of scantailor-experimental: those of the project, in the order they run, each
/// with its size and coefficient, and a menu that adds one. The names are the fork's, not
/// translated, like the names of the threshold methods.
fn filters_ui(ui: &mut Ui, project: &mut Vec<FilterSetting>) {
    // One setting per filter (the last one given, as in the output), in the order they run.
    let mut filters: Vec<FilterSetting> = Vec::with_capacity(project.len());
    for s in project.iter().rev() {
        if !filters.iter().any(|k| k.filter == s.filter) {
            filters.push(*s);
        }
    }
    filters.sort_by_key(|s| s.filter);
    let before = filters.clone();
    edit_filters(ui, &mut filters);
    if filters != before {
        *project = filters;
    }
}

fn edit_filters(ui: &mut Ui, filters: &mut Vec<FilterSetting>) {
    ui.horizontal(|ui| {
        ui.label(tr!("Filters:")).on_hover_text(tr!(
            "Filters of scantailor-experimental, run on the gray of every page before the rest \
             of the output, always in the same order."
        ));
        ComboBox::from_id_salt("add filter")
            .selected_text(tr!("Add a filter"))
            .width(130.0)
            .show_ui(ui, |ui| {
                for f in Filter::ALL {
                    if !filters.iter().any(|s| s.filter == f)
                        && ui.selectable_label(false, f.label()).clicked()
                    {
                        filters.push(FilterSetting::new(f, None, 0.5));
                        filters.sort_by_key(|s| s.filter);
                    }
                }
            });
    });
    if filters.is_empty() {
        return;
    }
    let mut remove = None;
    Grid::new("filters").num_columns(4).show(ui, |ui| {
        for (i, s) in filters.iter_mut().enumerate() {
            ui.label(s.filter.label());
            if s.filter.has_size() {
                let mut size = s.effective_size();
                ui.add(number(&mut size, Filter::SIZES)).on_hover_text(tr!(
                    "Size: radius in pixels (iterations for Despeckle and UnPaper)"
                ));
                if size != s.effective_size() {
                    s.size = Some(size);
                }
            } else {
                ui.label("");
            }
            ui.add(
                number(&mut s.coef, Filter::COEFS)
                    .speed(0.01)
                    .fixed_decimals(2)
                    .custom_parser(i18n::parse_number),
            )
            .on_hover_text(tr!(
                "Coefficient: 0 turns the filter off, a negative one works the other way \
                 (Blur/Sharpen sharpens)"
            ));
            if ui.small_button("×").on_hover_text(tr!("Remove")).clicked() {
                remove = Some(i);
            }
            ui.end_row();
        }
    });
    if let Some(i) = remove {
        filters.remove(i);
    }
}

fn method_name(m: ThresholdMethod) -> &'static str {
    match m {
        ThresholdMethod::Otsu => "Otsu (global)",
        ThresholdMethod::Mean => "Mean (global)",
        ThresholdMethod::BmTiled => "BmTiled",
        ThresholdMethod::Niblack => "Niblack",
        ThresholdMethod::Gatos => "Gatos",
        ThresholdMethod::Sauvola => "Sauvola",
        ThresholdMethod::Wolf => "Wolf",
        ThresholdMethod::Window => "Window",
        ThresholdMethod::Bradley => "Bradley",
        ThresholdMethod::Nick => "NICK",
        ThresholdMethod::Grad => "Grad",
        ThresholdMethod::Singh => "Singh",
        ThresholdMethod::Fox => "Fox",
        ThresholdMethod::Laab => "LAAB",
        ThresholdMethod::Lcam => "LCAM",
        ThresholdMethod::Wan => "WAN",
        ThresholdMethod::Obbpm => "OBBPM",
        ThresholdMethod::EdgePlus => "EdgePlus",
        ThresholdMethod::BlurDiv => "BlurDiv",
        ThresholdMethod::EdgeDiv => "EdgeDiv",
        ThresholdMethod::EdgeAdapt => "EdgeAdapt",
        ThresholdMethod::Robust => "Robust",
        ThresholdMethod::Grain => "Grain",
        ThresholdMethod::GrainEm => "GrainEM",
        ThresholdMethod::MultiScale => "MultiScale",
    }
}

fn compression_name(c: TiffCompression) -> &'static str {
    match c {
        TiffCompression::Lzw => "LZW",
        TiffCompression::Deflate => "Deflate",
        TiffCompression::Packbits => "PackBits",
        TiffCompression::None => tr!("None"),
        TiffCompression::G4 => "CCITT G4",
    }
}

fn output(ui: &mut Ui, doc: &mut Doc) -> Option<Action> {
    let mut action = None;
    let id = doc.current;
    let oo = doc.project.options.output.clone();
    let po = doc.project.page_overrides(id);
    section(ui, tr!("This page"));
    let mut color = po.color_mode.unwrap_or(oo.color_mode);
    for c in [
        ColorMode::BlackAndWhite,
        ColorMode::ColorGrayscale,
        ColorMode::Mixed,
        ColorMode::Auto,
    ] {
        let radio = ui.radio_value(&mut color, c, color_name(c));
        if c == ColorMode::Mixed {
            radio.on_hover_text(tr!("Text in black and white, pictures in color or gray."));
        } else if c == ColorMode::Auto {
            radio.on_hover_text(tr!(
                "Chooses for each page from its colors: black and white for text, mixed for text \
                 with pictures, grayscale or color for the rest."
            ));
        }
    }
    if color == ColorMode::Auto {
        // The colors are found when the page is rendered, as the preview is.
        let found = doc
            .preview
            .as_ref()
            .filter(|p| p.id == id && p.tex.is_some() && !p.is_pending())
            .map(|p| p.colors.map_or(tr!("blank"), colors_name));
        if let Some(found) = found {
            ui.small(tr!("This page: {mode}", mode = found));
        }
    }
    if Some(color) != po.color_mode && (po.color_mode.is_some() || color != oo.color_mode) {
        doc.update_page(id, |o| {
            o.color_mode = (color != oo.color_mode).then_some(color)
        });
    }
    let automatic = doc.project.automatic_adjustment(id);
    let mut thickness = po.threshold_adjustment.unwrap_or(automatic);
    // Of the text, in black and white on mixed pages too.
    ui.add_enabled_ui(color != ColorMode::ColorGrayscale, |ui| {
        ui.horizontal(|ui| {
            ui.label(tr!("Thickness:"));
            ui.add(slider(&mut thickness, -60..=60));
        });
    });
    let own_thickness = (thickness != automatic).then_some(thickness);
    if thickness != po.threshold_adjustment.unwrap_or(automatic) {
        doc.update_page(id, |o| o.threshold_adjustment = own_thickness);
    }
    let mut despeckle = po.despeckle.map_or(oo.despeckle, Despeckling::level);
    ui.add_enabled_ui(color != ColorMode::ColorGrayscale, |ui| {
        ui.horizontal(|ui| {
            ui.label(tr!("Despeckle:"));
            level_combo(ui, "page despeckle", &mut despeckle);
        });
    });
    let own_despeckle = (despeckle != oo.despeckle).then(|| despeckle.into());
    if despeckle != po.despeckle.map_or(oo.despeckle, Despeckling::level) {
        doc.update_page(id, |o| o.despeckle = own_despeckle);
    }
    // Evened out illumination of a color or grayscale page, as all pages have it (which needs
    // their white margins) or not: off for a cover or a photograph.
    let even_all = oo.white_margins && oo.normalize_illumination;
    let mut even = po.normalize_illumination.unwrap_or(even_all);
    if ui
        .add_enabled(
            color != ColorMode::BlackAndWhite,
            egui::Checkbox::new(&mut even, tr!("Even out the illumination")),
        )
        .on_hover_text(tr!(
            "Makes the paper white, even cream or yellowed paper, and whitens the margins. Off \
             for a cover or a photograph, whose colors would fade."
        ))
        .on_disabled_hover_text(tr!("Black and white pages always have it."))
        .changed()
    {
        doc.update_page(id, |o| {
            o.normalize_illumination = (even != even_all).then_some(even)
        });
    }
    let mut dewarp = po.dewarping.unwrap_or(oo.dewarping);
    ui.horizontal(|ui| {
        ui.label(tr!("Dewarping:"));
        dewarp_combo(ui, "page dewarping", &mut dewarp);
    });
    if Some(dewarp) != po.dewarping && (po.dewarping.is_some() || dewarp != oo.dewarping) {
        doc.update_page(id, |o| {
            o.dewarping = (dewarp != oo.dewarping).then_some(dewarp)
        });
    }
    if dewarp == DewarpMode::Manual {
        ui.horizontal(|ui| {
            ui.toggle_value(&mut doc.live.edit_curves, tr!("Set the curves"))
                .on_hover_text(tr!(
                    "Shows the page without its dewarping, with the curves it straightens: \
                     drag their points onto the top and the bottom lines of the text."
                ));
            if ui
                .add_enabled(
                    po.dewarp_curves.is_some(),
                    egui::Button::new(tr!("Reset the curves")),
                )
                .on_hover_text(tr!("Back to the curves of the automatic mode."))
                .clicked()
            {
                doc.live.curve_drag = None;
                doc.update_page(id, |o| o.dewarp_curves = None);
            }
        });
        if doc.live.edit_curves {
            ui.label(
                egui::RichText::new(tr!(
                    "Drag a point to move it, Ctrl+click a curve to add one, right-click a \
                     point to remove it."
                ))
                .small()
                .weak(),
            );
        }
    } else {
        doc.live.edit_curves = false;
    }
    let (all, selected) = apply_buttons(ui, doc, Stage::Output, tr!("Apply to all pages"));
    if all {
        doc.set_options(|o| {
            o.output.color_mode = color;
            // Without one set on the page, all keep what they get: theirs, if it is automatic.
            if let Some(thickness) = own_thickness {
                o.output.threshold.adjustment = thickness;
                o.output.threshold.auto = false;
            }
            o.output.despeckle = despeckle;
            o.output.normalize_illumination = even;
            o.output.white_margins |= even;
            o.output.dewarping = dewarp;
        });
        doc.update_all_pages(|o| {
            o.color_mode = None;
            o.threshold_adjustment = None;
            o.despeckle = None;
            o.normalize_illumination = None;
            o.dewarping = None;
        });
    }
    for p in selected {
        doc.update_page(p, |o| {
            o.color_mode = (color != oo.color_mode).then_some(color);
            o.threshold_adjustment = own_thickness;
            o.despeckle = own_despeckle;
            o.normalize_illumination = (even != even_all).then_some(even);
            o.dewarping = (dewarp != oo.dewarping).then_some(dewarp);
        });
    }
    let path = doc.project.output_path(id);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        ui.label(tr!("File: {name}", name = name));
        match doc.output_status(id) {
            OutputStatus::UpToDate => {
                ui.colored_label(Color32::from_rgb(60, 180, 90), tr!("written"));
            }
            OutputStatus::Outdated => {
                ui.colored_label(WARNING, tr!("written, before the last changes"));
            }
            OutputStatus::Missing => {
                ui.colored_label(WARNING, tr!("written, but the file is gone"));
            }
            OutputStatus::NotWritten => {}
        }
    });
    if ui
        .add_enabled(
            doc.batch.is_none(),
            egui::Button::new(tr!("Write this page")),
        )
        .clicked()
    {
        action = Some(Action::WritePages(vec![id]));
    }
    ui.add_space(6.0);
    ui.label(tr!(
        "Areas filled with white (stains, holes, stamps): {count}",
        count = po.fill_zones.len()
    ));
    ui.label(tr!(
        "Pictures and areas of text (mixed pages): {count}",
        count = po.picture_zones.len()
    ));
    ui.label(tr!(
        "Areas OCR does not read (logos, handwriting): {count}",
        count = po.ocr_ignore_zones.len()
    ));
    if !po.ocr_zones.is_empty() {
        ui.label(tr!(
            "Areas OCR reads apart (text on its side): {count}",
            count = po.ocr_zones.len()
        ));
    }
    if !po.bw_zones.is_empty() {
        ui.label(tr!(
            "Areas with a thickness or despeckling of their own: {count}",
            count = po.bw_zones.len()
        ));
    }
    ui.horizontal(|ui| {
        ui.label(tr!("Ctrl+drag adds:"));
        let tool = &mut doc.zone_tool;
        ComboBox::from_id_salt("zone tool")
            .selected_text(zone_tool_name(*tool))
            .show_ui(ui, |ui| {
                for t in [
                    ZoneTool::Fill,
                    ZoneTool::Picture,
                    ZoneTool::Text,
                    ZoneTool::OcrIgnore,
                    ZoneTool::OcrUp,
                    ZoneTool::OcrDown,
                ] {
                    ui.selectable_value(tool, t, zone_tool_name(t));
                }
            })
            .response
            .on_hover_text(tr!(
                "Pictures and areas of text count on mixed pages: a picture is kept in color or \
                 gray, an area of text is written in black and white, whatever is found there."
            ));
    });
    match doc.zone_tool {
        ZoneTool::OcrIgnore => {
            ui.small(tr!(
                "The text of these areas is left out of the searchable PDF; the page still \
                 shows them."
            ));
        }
        ZoneTool::OcrUp | ZoneTool::OcrDown => {
            ui.small(tr!(
                "OCR reads these areas apart, turned so that their text is upright: the lines \
                 of text run as the arrow does. The page stays as it is."
            ));
        }
        ZoneTool::Fill | ZoneTool::Picture | ZoneTool::Text => {}
    }
    ui.small(tr!(
        "Hold Ctrl and drag on the page to add a rectangle, or click its corners to add a \
         polygon (a click on the first corner or Enter closes it, Esc drops it)."
    ));
    ui.small(tr!(
        "Drag the corners of an area to move them; Ctrl and a click on a side adds a corner, \
         a right click on a corner removes it, elsewhere the area."
    ));
    let any = !po.fill_zones.is_empty()
        || !po.picture_zones.is_empty()
        || !po.ocr_ignore_zones.is_empty()
        || !po.ocr_zones.is_empty()
        || !po.bw_zones.is_empty();
    if any && ui.button(tr!("Remove the areas of this page")).clicked() {
        doc.update_page(id, |o| {
            o.fill_zones.clear();
            o.picture_zones.clear();
            o.ocr_ignore_zones.clear();
            o.ocr_zones.clear();
            o.bw_zones.clear();
        });
    }
    if matches!(color, ColorMode::Mixed | ColorMode::Auto) {
        if doc.finding_pictures.contains(&id) {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(tr!("Finding the pictures…"));
            });
        } else if po.picture_shape == Some(PictureShape::Off) {
            if ui
                .button(tr!("Find pictures by itself again"))
                .on_hover_text(tr!(
                    "This page looks for pictures again, besides its zones, as the option of \
                     all pages says."
                ))
                .clicked()
            {
                doc.update_page(id, |o| o.picture_shape = None);
            }
        } else if ui
            .button(tr!("Make zones of the pictures found"))
            .on_hover_text(tr!(
                "The pictures found on this page become picture zones, to be changed or \
                 removed, and the page stops looking for pictures by itself."
            ))
            .clicked()
        {
            action = Some(Action::FindPictures(id));
        }
    }
    ui.add_space(6.0);
    page_ocr(ui, doc);

    section(ui, tr!("All pages"));
    let mut o = oo.clone();
    Grid::new("output options").num_columns(2).show(ui, |ui| {
        ui.label(tr!("Resolution:"));
        ui.horizontal(|ui| {
            // The other programs can set another resolution vertically.
            let shown = match o.dpi {
                Dpi { x, y } if x == y => format!("{x} DPI"),
                Dpi { x, y } => format!("{x} × {y} DPI"),
            };
            ComboBox::from_id_salt("dpi presets")
                .selected_text(shown)
                .width(90.0)
                .show_ui(ui, |ui| {
                    for d in [150, 200, 300, 400, 600, 1200] {
                        ui.selectable_value(&mut o.dpi, Dpi::square(d), format!("{d} DPI"));
                    }
                });
            let mut dpi = o.dpi.x;
            if ui.add(number(&mut dpi, 50..=2400).speed(5)).changed() {
                o.dpi = Dpi::square(dpi);
            }
        });
        ui.end_row();

        ui.label(tr!("Threshold:"));
        ComboBox::from_id_salt("threshold method")
            .selected_text(method_name(o.threshold.method))
            .show_ui(ui, |ui| {
                for m in ThresholdMethod::ALL {
                    ui.selectable_value(&mut o.threshold.method, m, method_name(m));
                }
            });
        ui.end_row();
        ui.label("");
        ui.add_enabled(
            o.threshold.method == ThresholdMethod::Otsu,
            egui::Checkbox::new(&mut o.threshold.auto, tr!("Thicker on light prints")),
        )
        .on_hover_text(tr!(
            "Each page gets the thickness that keeps its letters whole: more on a light copy, \
             none on a clear print. One set on the page comes first. Pages analyzed by an \
             earlier version get the thickness of all pages."
        ));
        ui.end_row();
        let local = o.threshold.method.uses_window();
        ui.label(tr!("Window:"));
        ui.add_enabled(
            local,
            number(&mut o.threshold.window_size, 3..=2000).suffix(" px"),
        );
        ui.end_row();
        ui.label(tr!("Coefficient:"));
        ui.add_enabled(
            local,
            number(&mut o.threshold.coef, 0.0..=5.0)
                .speed(0.01)
                .fixed_decimals(2)
                .custom_parser(i18n::parse_number),
        );
        ui.end_row();
        let (window, coef) = o.threshold.method.suggested_window_coef();
        ui.label("");
        if ui
            .add_enabled(
                local && (o.threshold.window_size, o.threshold.coef) != (window, coef),
                egui::Button::new(tr!("Suggested values")),
            )
            .on_hover_text(tr!(
                "Window {window} px, coefficient {coef}",
                window = window,
                coef = i18n::decimal(coef, 2)
            ))
            .clicked()
        {
            o.threshold.window_size = window;
            o.threshold.coef = coef;
        }
        ui.end_row();
        ui.label(tr!("Despeckle:"));
        level_combo(ui, "despeckle", &mut o.despeckle);
        ui.end_row();
        ui.label(tr!("Morphology:"));
        ui.horizontal(|ui| {
            let mut on = o.morphology.is_some();
            let hint = tr!(
                "The morphology of scantailor-experimental on the text of black-and-white and \
                 mixed pages: the edges of the letters smoothed, specks and notches finer than \
                 the strength taken away."
            );
            if ui.checkbox(&mut on, "").on_hover_text(hint).changed() {
                o.morphology = on.then_some(1.0);
            }
            let mut v = o.morphology.unwrap_or(1.0);
            if ui
                .add_enabled(
                    on,
                    number(&mut v, 0.0..=1.0)
                        .speed(0.01)
                        .fixed_decimals(2)
                        .custom_parser(i18n::parse_number),
                )
                .on_hover_text(tr!("Strength, from 0 to 1"))
                .changed()
            {
                o.morphology = Some(v);
            }
        });
        ui.end_row();
        ui.label(tr!("Dewarping:"));
        dewarp_combo(ui, "dewarping", &mut o.dewarping);
        ui.end_row();
        ui.label(tr!("Depth:"));
        ui.add_enabled(
            !o.dewarping.is_off(),
            number(&mut o.depth_perception, DEPTH_PERCEPTION_RANGE)
                .speed(0.02)
                .fixed_decimals(1)
                .custom_parser(i18n::parse_number),
        )
        .on_hover_text(tr!(
            "How deep the curve of a dewarped page is taken to be: more when pages come out too \
             narrow in the middle, less when too wide."
        ));
        ui.end_row();
        ui.label("");
        ui.add_enabled(
            !o.dewarping.is_off(),
            egui::Checkbox::new(&mut o.even_letter_widths, tr!("Even letter widths")),
        )
        .on_hover_text(tr!(
            "Dewarped pages: letters that came out narrower or wider than elsewhere on the page \
             get their width back."
        ));
        ui.end_row();
        ui.label(tr!("Pictures:"));
        ComboBox::from_id_salt("picture shape")
            .selected_text(picture_shape_name(o.picture_shape))
            .show_ui(ui, |ui| {
                for s in [
                    PictureShape::Free,
                    PictureShape::Rectangular,
                    PictureShape::Off,
                ] {
                    ui.selectable_value(&mut o.picture_shape, s, picture_shape_name(s));
                }
            })
            .response
            .on_hover_text(tr!(
                "The pictures that mixed pages keep in color or gray: their outline as found, \
                 the box around each, or none (only the areas drawn on a page)."
            ));
        ui.end_row();
        ui.label("");
        ui.add_enabled(
            o.picture_shape != PictureShape::Off,
            egui::Checkbox::new(
                &mut o.higher_picture_sensitivity,
                tr!("Fainter pictures too"),
            ),
        )
        .on_hover_text(tr!("Mixed pages: find pictures with fainter tones too."));
        ui.end_row();
        ui.label(tr!("Box sensitivity:"));
        ui.add_enabled(
            o.picture_shape == PictureShape::Rectangular,
            number(&mut o.picture_box_sensitivity, 0..=100).suffix(" %"),
        )
        .on_hover_text(tr!(
            "Rectangular pictures: below 100 %, each box is cut down to its first and last rows \
             and columns that are more than this much picture, leaving out bits of text or \
             specks joined to it. Higher cuts more."
        ));
        ui.end_row();
        ui.label(tr!("Text:"));
        ui.horizontal(|ui| {
            ComboBox::from_id_salt("text color")
                .selected_text(text_color_name(o.text_color))
                .show_ui(ui, |ui| {
                    for t in [TextColor::Black, TextColor::Original, TextColor::Reduced] {
                        ui.selectable_value(&mut o.text_color, t, text_color_name(t));
                    }
                })
                .response
                .on_hover_text(tr!(
                    "The text of black-and-white and mixed pages: black, in the colors it has on \
                     the page (each letter in one), or in a few of them, black among them."
                ));
            if o.text_color == TextColor::Reduced {
                ui.add(number(&mut o.text_colors, 2..=16))
                    .on_hover_text(tr!("How many colors, black one of them."));
            }
        });
        ui.end_row();
        ui.label(tr!("Posterize:"));
        ui.horizontal(|ui| {
            let mut on = o.posterize.is_some();
            if ui
                .checkbox(&mut on, "")
                .on_hover_text(tr!(
                    "Color and grayscale pages, and text in its colors, in fewer colors: a few \
                     steps a channel."
                ))
                .changed()
            {
                o.posterize = on.then(Posterize::default);
            }
            if let Some(p) = &mut o.posterize {
                ui.add(number(&mut p.levels, 2..=255))
                    .on_hover_text(tr!("Steps a channel."));
                ui.checkbox(&mut p.normalize, tr!("Stretch"))
                    .on_hover_text(tr!("Stretch the colors to the full range first."));
                ui.checkbox(&mut p.black_and_white, tr!("Grays to black or white"));
            }
        });
        ui.end_row();
    });
    ui.checkbox(&mut o.white_margins, tr!("White margins (color pages)"));
    ui.add_enabled(
        o.white_margins,
        egui::Checkbox::new(
            &mut o.normalize_illumination,
            tr!("Even out the illumination"),
        ),
    );
    filters_ui(ui, &mut o.filters);
    ui.horizontal(|ui| {
        ui.label(tr!("Format:"));
        ui.radio_value(&mut o.format, OutputFormat::Tiff, "TIFF");
        ui.radio_value(&mut o.format, OutputFormat::Png, "PNG");
        if o.format == OutputFormat::Tiff {
            ComboBox::from_id_salt("compression")
                .selected_text(compression_name(o.tiff_compression))
                .width(90.0)
                .show_ui(ui, |ui| {
                    for c in [
                        TiffCompression::Lzw,
                        TiffCompression::Deflate,
                        TiffCompression::Packbits,
                        TiffCompression::None,
                        TiffCompression::G4,
                    ] {
                        let r =
                            ui.selectable_value(&mut o.tiff_compression, c, compression_name(c));
                        if c == TiffCompression::G4 {
                            r.on_hover_text(g4_tip());
                        }
                    }
                })
                .response
                .on_hover_text(if o.tiff_compression == TiffCompression::G4 {
                    g4_tip()
                } else {
                    tr!("TIFF compression")
                });
        }
    });
    if o != oo {
        doc.set_options(|opts| opts.output = o);
    }
    let dir = doc.project.output_dir.display().to_string();
    ui.horizontal(|ui| {
        ui.label(tr!("Folder:"));
        if ui.small_button(tr!("Change…")).clicked() {
            action = Some(Action::ChooseOutputDir);
        }
    });
    let chars = (ui.available_width() / 6.5) as usize;
    ui.label(crate::view::elide(&dir, chars))
        .on_hover_text(&dir);
    ui.add_space(6.0);
    if doc.batch.is_none() && ui.button(tr!("Write all pages")).clicked() {
        action = Some(Action::WriteAll);
    }

    section(ui, tr!("PDF"));
    let mut pdf = doc.project.options.pdf.clone();
    ui.horizontal(|ui| {
        ui.label(tr!("Black-and-white pages:"));
        ui.radio_value(
            &mut pdf.bilevel_compression,
            PdfBilevelCompression::Jbig2,
            "JBIG2",
        )
        .on_hover_text(tr!(
            "Lossless JBIG2: about a third smaller than CCITT G4, and read by every current PDF \
             reader."
        ));
        ui.radio_value(
            &mut pdf.bilevel_compression,
            PdfBilevelCompression::CcittG4,
            "CCITT G4",
        )
        .on_hover_text(tr!(
            "CCITT Group 4, as in TIFF files: larger, but read by the oldest PDF readers too."
        ));
    });
    ui.horizontal(|ui| {
        ui.label(tr!("Color and gray pages:"));
        ui.radio_value(
            &mut pdf.image_compression,
            PdfImageCompression::Jpeg,
            "JPEG",
        );
        ui.radio_value(
            &mut pdf.image_compression,
            PdfImageCompression::Flate,
            tr!("Lossless"),
        );
    });
    ui.add_enabled_ui(pdf.image_compression == PdfImageCompression::Jpeg, |ui| {
        ui.horizontal(|ui| {
            ui.label(tr!("JPEG quality:"));
            ui.add(slider(&mut pdf.jpeg_quality, 10..=100));
        });
    });
    pdf_about(ui, doc, &mut pdf);
    let was_on = pdf.ocr;
    ui.checkbox(&mut pdf.ocr, tr!("Searchable text (OCR)"))
        .on_hover_text(tr!(
            "Read the text of the pages with Tesseract and put it in the PDF, invisible over the \
             images, so that it can be searched and copied. It takes a few seconds a page; what \
             was read is kept for the next export."
        ));
    if pdf.ocr {
        ocr_languages(ui, &mut pdf, !was_on);
        ui.checkbox(&mut pdf.ocr_skip_drawings, tr!("Leave out the drawings"))
            .on_hover_text(drawings_tip());
        ui.horizontal(|ui| {
            ui.label(tr!("Least confidence:"));
            ui.add(slider(&mut pdf.ocr_min_confidence, 0..=100).suffix(" %"));
        })
        .response
        .on_hover_text(tr!(
            "Lines of text that Tesseract is less sure of are left out: at 50, most of what it \
             reads in pictures and stains, and hardly any text. At 0 none is. The pages are not \
             read again."
        ));
    }
    if pdf != doc.project.options.pdf {
        doc.set_options(|o| o.pdf = pdf);
    }
    ui.small(tr!(
        "The written pages, in the order of the book. Pages not written yet are left out."
    ));
    if ui
        .add_enabled(doc.batch.is_none(), egui::Button::new(tr!("Export PDF…")))
        .clicked()
    {
        action = Some(Action::ExportPdf);
    }
    action
}

/// Tesseract as installed: its version and languages, or why it cannot be run.
struct Installed {
    version: String,
    languages: Vec<String>,
}

static TESSERACT: Mutex<Option<Arc<Result<Installed, String>>>> = Mutex::new(None);

/// [`Installed`], looked for the first time it is needed, and again after [`forget_tesseract`].
fn tesseract() -> Arc<Result<Installed, String>> {
    let mut t = TESSERACT.lock().unwrap_or_else(|e| e.into_inner());
    t.get_or_insert_with(|| {
        let found = ocr::Tesseract::find().and_then(|t| {
            let mut languages = t.languages()?;
            languages.retain(|l| l != "osd");
            Ok(Installed {
                version: t.version,
                languages,
            })
        });
        Arc::new(found.map_err(|e| format!("{e:#}")))
    })
    .clone()
}

fn forget_tesseract() {
    *TESSERACT.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Tesseract's name of the language of the interface, if Tesseract reads it.
fn interface_language() -> Option<&'static str> {
    let code = i18n::current().code;
    [
        ("bg", "bul"),
        ("cs", "ces"),
        ("de", "deu"),
        ("es", "spa"),
        ("fr", "fra"),
        ("hr", "hrv"),
        ("it", "ita"),
        ("ja", "jpn"),
        ("ko", "kor"),
        ("pl", "pol"),
        ("pt", "por"),
        ("ru", "rus"),
        ("sk", "slk"),
        ("uk", "ukr"),
        ("zh-CN", "chi_sim"),
        ("zh-TW", "chi_tra"),
    ]
    .iter()
    .find(|(ui, _)| code == *ui || code.split('-').next() == Some(*ui))
    .map(|(_, t)| *t)
}

/// Says that Tesseract is not there, because of `error`, and how to get it.
fn no_tesseract(ui: &mut Ui, error: &str) {
    ui.colored_label(
        WARNING,
        tr!(
            "Tesseract was not found: install it, with the languages of your books, to read the \
             text of the pages."
        ),
    )
    .on_hover_text(error);
    ui.horizontal(|ui| {
        ui.hyperlink_to(tr!("How to install Tesseract"), ocr::tesseract::INSTALL_URL);
        if ui.small_button(tr!("Look again")).clicked() {
            forget_tesseract();
        }
    });
}

/// Says which of the languages `chosen` Tesseract does not have, if any.
fn missing_languages(ui: &mut Ui, chosen: &[String], installed: &Installed) {
    let missing: Vec<&str> = chosen
        .iter()
        .filter(|l| !installed.languages.contains(l))
        .map(String::as_str)
        .collect();
    if !missing.is_empty() {
        ui.colored_label(
            WARNING,
            tr!("Not installed: {languages}", languages = missing.join(", ")),
        );
    }
}

/// The languages of `text`, as Tesseract names them.
fn language_names(text: &str) -> Vec<String> {
    let names = ocr::tesseract::split_languages(text);
    names.into_iter().map(String::from).collect()
}

/// How OCR reads the current page, where it is not as the book: its languages, how its text runs,
/// and its drawings; given to the other selected pages.
fn page_ocr(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    page_ocr_languages(ui, doc);
    let po = doc.project.page_overrides(id);
    let mut direction = po.ocr_rotation.unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(tr!("Its text runs (OCR):"));
        ComboBox::from_id_salt("page text direction")
            .selected_text(text_direction_name(direction))
            .show_ui(ui, |ui| {
                for o in [
                    Orientation::None,
                    Orientation::Right,
                    Orientation::Left,
                    Orientation::UpsideDown,
                ] {
                    ui.selectable_value(&mut direction, o, text_direction_name(o));
                }
            })
            .response
            .on_hover_text(tr!(
                "How the lines of text of this page run, when they are not upright, as in a \
                 table printed on its side. OCR reads the page turned; the page stays as it is. \
                 For a part of a page, draw an area with Ctrl."
            ));
    });
    if direction != po.ocr_rotation.unwrap_or_default() {
        doc.update_page(id, |o| {
            o.ocr_rotation = (!direction.is_none()).then_some(direction);
        });
    }
    let as_book = doc.project.options.pdf.ocr_skip_drawings;
    let mut skip = po.ocr_skip_drawings.unwrap_or(as_book);
    if ui
        .checkbox(&mut skip, tr!("OCR leaves out its drawings"))
        .on_hover_text(drawings_tip())
        .changed()
    {
        doc.update_page(id, |o| {
            o.ocr_skip_drawings = (skip != as_book).then_some(skip);
        });
    }
    let others = selected_others(doc, Stage::Output);
    if !others.is_empty()
        && ui
            .button(trn!(
                "Same OCR settings on {n} selected page",
                "Same OCR settings on {n} selected pages",
                others.len()
            ))
            .clicked()
    {
        let own = doc.project.page_overrides(id);
        for p in others {
            doc.update_page(p, |o| {
                o.ocr_languages = own.ocr_languages.clone();
                o.ocr_rotation = own.ocr_rotation;
                o.ocr_skip_drawings = own.ocr_skip_drawings;
            });
        }
    }
}

/// What leaving out the drawings does, for its tooltips.
fn drawings_tip() -> &'static str {
    tr!(
        "Diagrams, halftone pictures and hatching, whose lines and dots would be read as words, \
         and the rules of tables and frames. Their labels that are surely words stay."
    )
}

/// The languages of the text of the current page for OCR, where they are not those of the book:
/// chosen as those are. With none chosen, the page is read in the languages of the book again: it
/// has no empty list.
fn page_ocr_languages(ui: &mut Ui, doc: &mut Doc) {
    let id = doc.current;
    let own = doc.project.page_overrides(id).ocr_languages;
    let mut chosen = own.as_deref().map(language_names).unwrap_or_default();
    let before = chosen.clone();
    let book = language_names(&doc.project.options.pdf.ocr_languages).join(" + ");
    let as_book = tr!("As the book ({languages})", languages = book);
    ui.horizontal_wrapped(|ui| {
        ui.label(tr!("OCR languages:"));
        let shown = if chosen.is_empty() {
            as_book.clone()
        } else {
            chosen.join(" + ")
        };
        ComboBox::from_id_salt("page ocr languages")
            .selected_text(shown)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .height(320.0)
            .show_ui(ui, |ui| {
                if ui.radio(chosen.is_empty(), as_book).clicked() {
                    chosen.clear();
                }
                // Looked for only once the list is open: OCR may never be used.
                let state = tesseract();
                let installed = match &*state {
                    Ok(t) => t.languages.as_slice(),
                    Err(e) => {
                        no_tesseract(ui, e);
                        &[]
                    }
                };
                // Those of the page that Tesseract does not have, to be taken away.
                let others = before.iter().filter(|l| !installed.contains(l));
                for l in installed.iter().chain(others) {
                    let mut on = chosen.contains(l);
                    if ui.checkbox(&mut on, l.as_str()).changed() {
                        if on {
                            chosen.push(l.clone());
                        } else {
                            chosen.retain(|c| c != l);
                        }
                    }
                }
            })
            .response
            .on_hover_text(tr!(
                "The languages of the text of this page, for the searchable PDF, where they are \
                 not those of the book, such as a cover in another language."
            ));
    });
    if !chosen.is_empty()
        && let Ok(installed) = &*tesseract()
    {
        missing_languages(ui, &chosen, installed);
    }
    if chosen != before {
        let languages = (!chosen.is_empty()).then(|| chosen.join("+"));
        doc.update_page(id, |o| o.ocr_languages = languages);
    }
}

/// A text among the options of the PDF, in a row of a grid: `value` is what `taken` makes of it,
/// while it is typed too. What is typed until the field is left is one step of undo. Returns the
/// text while it is being typed.
fn pdf_text(
    ui: &mut Ui,
    doc: &mut Doc,
    label: &str,
    (key, hint, tip): (&str, &str, &str),
    value: &mut Option<String>,
    taken: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    ui.label(label);
    let id = egui::Id::unique(("pdf text", key));
    let typed: Option<String> = ui.data(|d| d.get_temp(id));
    let typing = typed.is_some();
    if typing {
        doc.keep_editing();
    }
    let mut text = typed.or_else(|| value.clone()).unwrap_or_default();
    let field = egui::TextEdit::singleline(&mut text)
        .hint_text(hint)
        .desired_width(220.0);
    let mut r = ui.add(field);
    if !tip.is_empty() {
        r = r.on_hover_text(tip);
    }
    ui.end_row();
    if r.changed() {
        *value = taken(&text);
    }
    // The text as it is typed is shown until the field is left, and then what was taken of it.
    let typed = (r.has_focus() && (typing || r.changed())).then_some(text);
    ui.data_mut(|d| match &typed {
        Some(t) => {
            d.insert_temp(id, t.clone());
        }
        None => d.remove::<String>(id),
    });
    typed
}

/// What the PDF says of the book: its title, its author and its language.
fn pdf_about(ui: &mut Ui, doc: &mut Doc, pdf: &mut PdfOptions) {
    let some = |t: &str| (!t.trim().is_empty()).then(|| t.to_string());
    let of_text = language_of_text(&pdf.ocr_languages).filter(|_| pdf.ocr);
    let language_hint = of_text.as_deref().unwrap_or("pt-BR");
    let mut typed = None;
    Grid::new("pdf about").num_columns(2).show(ui, |ui| {
        let tip = tr!("PDF readers show it instead of the name of the file.");
        let about = ("title", "", tip);
        pdf_text(ui, doc, tr!("Title:"), about, &mut pdf.title, some);
        let about = ("author", "", "");
        pdf_text(ui, doc, tr!("Author:"), about, &mut pdf.author, some);
        let tip = tr!(
            "For screen readers and searches, as in pt-BR, en or ja. Without one it is the first \
             language of the searchable text."
        );
        let about = ("language", language_hint, tip);
        let language = &mut pdf.language;
        typed = pdf_text(ui, doc, tr!("Language:"), about, language, |t| {
            language_tag(t).ok()
        });
    });
    // Not at its first letter, nor at the hyphen that the country comes after.
    let typed = typed.as_deref().unwrap_or_default().trim();
    let typed = typed.trim_end_matches(['-', '_']);
    if typed.len() > 1 && language_tag(typed).is_err() {
        ui.colored_label(
            WARNING,
            tr!("This is not a language: write it as in pt-BR, en or ja."),
        );
    }
}

/// The languages of the text of OCR, chosen among those Tesseract has; with `just_on` (OCR
/// just turned on) and the default languages, the language of the interface and English.
fn ocr_languages(ui: &mut Ui, pdf: &mut PdfOptions, just_on: bool) {
    let state = tesseract();
    let installed = match &*state {
        Ok(t) => t,
        Err(e) => {
            no_tesseract(ui, e);
            return;
        }
    };
    let has = |l: &str| installed.languages.iter().any(|i| i == l);
    if just_on
        && pdf.ocr_languages == DEFAULT_OCR_LANGUAGES
        && let Some(l) = interface_language().filter(|l| has(l))
    {
        pdf.ocr_languages = format!("{l}+{DEFAULT_OCR_LANGUAGES}");
    }
    let mut chosen = language_names(&pdf.ocr_languages);
    ui.horizontal(|ui| {
        ui.label(tr!("Languages:"));
        let shown = if chosen.is_empty() {
            "—".to_string()
        } else {
            chosen.join(" + ")
        };
        ComboBox::from_id_salt("ocr languages")
            .selected_text(shown)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .height(320.0)
            .show_ui(ui, |ui| {
                // The last language chosen that Tesseract has stays: OCR needs one.
                let usable = chosen.iter().filter(|c| has(c)).count();
                for l in &installed.languages {
                    let mut on = chosen.contains(l);
                    let only = on && usable == 1;
                    let check = egui::Checkbox::new(&mut on, l.as_str());
                    if ui.add_enabled(!only, check).changed() {
                        if on {
                            chosen.push(l.clone());
                        } else {
                            chosen.retain(|c| c != l);
                        }
                    }
                }
            });
    });
    missing_languages(ui, &chosen, installed);
    if chosen.is_empty() {
        ui.colored_label(WARNING, tr!("Choose the languages of the text."));
    }
    pdf.ocr_languages = chosen.join("+");
    hint(ui, &format!("Tesseract {}", installed.version));
}

/// What CCITT G4 compression does, for its tooltips.
fn g4_tip() -> &'static str {
    tr!(
        "CCITT Group 4: the smallest files for black-and-white pages. Color and grayscale pages \
         are written with LZW."
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, vec2};
    use scantailor_core::imageproc::RectF;
    use scantailor_core::project::DpiSource;
    use scantailor_core::{
        BwZone, CutLine, DeskewOptions, ImageAnalysis, ImageOverrides, PageAnalysis,
        ProcessingOptions, Project, SubPage,
    };

    use super::*;
    use crate::view::texts_in;

    const FIRST: PageId = PageId {
        image: 0,
        sub: SubPage::Single,
    };

    /// The panel of a stage in a headless egui context, for a project of three images, none
    /// analyzed.
    struct Panel {
        ctx: Context,
        doc: Doc,
        stage: Stage,
        /// The texts of the last frame, and where they are.
        texts: Vec<(String, Rect)>,
    }

    impl Panel {
        fn new(stage: Stage, options: ProcessingOptions) -> Self {
            let files: Vec<PathBuf> = ["1.png", "2.png", "3.png"].map(PathBuf::from).into();
            let project = Project::new(&files, Path::new("out"), options);
            let mut panel = Self {
                ctx: Context::default(),
                doc: Doc::new(project, None, 1),
                stage,
                texts: Vec::new(),
            };
            panel.frame(vec![]);
            panel
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 2000.0))),
                events,
                ..Default::default()
            };
            let (doc, stage) = (&mut self.doc, self.stage);
            let out = self.ctx.run_ui(input, |ui| {
                stage_panel(ui, doc, stage);
            });
            self.texts = texts_in(&out);
            out.drop_without_applying_deltas();
        }

        /// Where the first text `text` of the panel is.
        fn find(&self, text: &str) -> Rect {
            let found = self.texts.iter().find(|(t, _)| t == text);
            found.unwrap_or_else(|| panic!("no {text:?}")).1
        }

        /// Presses the primary button at `from` and releases it at `to`.
        fn drag(&mut self, from: Pos2, to: Pos2) {
            let button = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![button(from, true)]);
            for k in 1..=4 {
                self.frame(vec![Event::PointerMoved(
                    from + (to - from) * (k as f32 / 4.0),
                )]);
            }
            self.frame(vec![button(to, false)]);
            self.frame(vec![]);
        }

        fn click(&mut self, text: &str) {
            let pos = self.find(text).center();
            self.drag(pos, pos);
        }

        /// Clicks the last text `text`: that of a list open over the panel.
        fn click_in_list(&mut self, text: &str) {
            let found = self.texts.iter().rfind(|(t, _)| t == text);
            let pos = found.unwrap_or_else(|| panic!("no {text:?}")).1.center();
            self.drag(pos, pos);
        }

        fn orientation(&self, image: usize) -> Orientation {
            self.doc.project.orientation_of(image).0
        }
    }

    /// Takes Tesseract as installed with English, French and Portuguese, whatever is here.
    fn install_languages() {
        *TESSERACT.lock().unwrap() = Some(Arc::new(Ok(Installed {
            version: "5.0.0".into(),
            languages: ["eng", "fra", "por"].map(String::from).into(),
        })));
    }

    #[test]
    fn a_page_has_ocr_languages_of_its_own() {
        install_languages();
        let page = |image| PageId { image, ..FIRST };
        let languages =
            |panel: &Panel, image| panel.doc.project.page_overrides(page(image)).ocr_languages;
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        panel.click("As the book (eng)");
        panel.click_in_list("por");
        assert_eq!(languages(&panel, 0).as_deref(), Some("por"));
        panel.doc.skip_frames(2);
        // The list stays open, for more than one; the first is the main one.
        panel.click_in_list("eng");
        assert_eq!(languages(&panel, 0).as_deref(), Some("por+eng"));
        assert_eq!(panel.doc.project.options.pdf.ocr_languages, "eng");
        panel.doc.skip_frames(2);
        panel.click_in_list("por");
        assert_eq!(languages(&panel, 0).as_deref(), Some("eng"));
        // Without any, those of the book again, not an empty list.
        panel.doc.skip_frames(2);
        panel.click_in_list("eng");
        assert_eq!(languages(&panel, 0), None);
        panel.doc.undo();
        panel.doc.undo();
        assert_eq!(languages(&panel, 0).as_deref(), Some("por+eng"));
        panel.doc.skip_frames(2);
        panel.click_in_list("As the book (eng)");
        assert_eq!(languages(&panel, 0), None);
        panel.doc.undo();

        // The list, which hides what is under it, closes with a click elsewhere.
        panel.click("OCR languages:");
        // The other selected pages get them too, but only when asked.
        panel.doc.selection.extend([1, 2].map(page));
        panel.frame(vec![]);
        assert_eq!(languages(&panel, 1), None);
        panel.click("Same OCR settings on 2 selected pages");
        for image in [1, 2] {
            assert_eq!(languages(&panel, image).as_deref(), Some("por+eng"));
        }
        let checked = |p: &PageOverrides| p.check().is_ok();
        let images = &panel.doc.project.images;
        assert!(images.iter().flat_map(|i| i.pages.values()).all(checked));
    }

    /// Text on its side and the drawings of a page, for OCR, are set on it and given to others.
    #[test]
    fn a_page_is_read_turned_and_without_its_drawings() {
        install_languages();
        let page = |image| PageId { image, ..FIRST };
        let own = |panel: &Panel, image| {
            let o = panel.doc.project.page_overrides(page(image));
            (o.ocr_rotation, o.ocr_skip_drawings)
        };
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        panel.click("Upright");
        panel.click_in_list("Upwards");
        assert_eq!(own(&panel, 0), (Some(Orientation::Right), None));
        panel.doc.skip_frames(2);
        panel.click("OCR leaves out its drawings");
        assert_eq!(own(&panel, 0), (Some(Orientation::Right), Some(true)));
        panel.doc.selection.extend([1, 2].map(page));
        panel.frame(vec![]);
        panel.click("Same OCR settings on 2 selected pages");
        assert_eq!(own(&panel, 2), (Some(Orientation::Right), Some(true)));
        // As the book again: nothing of its own.
        panel.doc.skip_frames(2);
        panel.click("OCR leaves out its drawings");
        panel.click("Upwards");
        panel.click_in_list("Upright");
        assert_eq!(own(&panel, 0), (None, None));
        // Those of all pages, with OCR on; a page then says that its drawings are read.
        panel.click("Searchable text (OCR)");
        panel.click("Leave out the drawings");
        assert!(panel.doc.project.options.pdf.ocr_skip_drawings);
        panel.doc.skip_frames(2);
        panel.click("OCR leaves out its drawings");
        assert_eq!(own(&panel, 0), (None, Some(false)));
    }

    /// The title is taken as it is typed, and undone at once; the language once it is one.
    #[test]
    fn the_pdf_says_what_the_book_is() {
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        let type_in = |panel: &mut Panel, label: &str, text: &str| {
            let at = panel.find(label).right_center() + vec2(90.0, 0.0);
            panel.drag(at, at);
            panel.doc.skip_frames(2);
            for c in text.chars() {
                panel.frame(vec![Event::Text(c.to_string())]);
                // Frames without a letter, more than those that an edit goes on over.
                for _ in 0..3 {
                    panel.doc.skip_frames(1);
                    panel.frame(vec![]);
                }
                panel.doc.skip_frames(1);
            }
        };
        let pdf = |panel: &Panel| panel.doc.project.options.pdf.clone();
        type_in(&mut panel, "Title:", "Um livro ");
        assert_eq!(pdf(&panel).title.as_deref(), Some("Um livro "));
        type_in(&mut panel, "Author:", "Eu");
        assert_eq!(pdf(&panel).author.as_deref(), Some("Eu"));
        panel.doc.undo();
        assert_eq!(pdf(&panel).author, None);
        assert_eq!(pdf(&panel).title.as_deref(), Some("Um livro "));
        panel.doc.undo();
        assert_eq!(pdf(&panel).title, None);

        let wrong = "This is not a language: write it as in pt-BR, en or ja.";
        let says = |panel: &Panel| panel.texts.iter().any(|(t, _)| t.contains(wrong));
        type_in(&mut panel, "Language:", "pt_br");
        assert_eq!(pdf(&panel).language.as_deref(), Some("pt-BR"));
        assert!(!says(&panel));
        type_in(&mut panel, "Language:", " e en");
        assert!(says(&panel), "{:?}", pdf(&panel).language);
        assert_eq!(pdf(&panel).language, None);
        assert!(pdf(&panel).check().is_ok());
        // Once the field is left, it shows what was taken.
        let elsewhere = panel.find("Title:").center();
        panel.drag(elsewhere, elsewhere);
        panel.frame(vec![]);
        assert!(!says(&panel));
    }

    /// A language that Tesseract does not have is told, and can be taken away.
    #[test]
    fn a_missing_ocr_language_of_a_page_is_shown() {
        install_languages();
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        // As the other programs may write them.
        let own = Some("deu, por".to_string());
        panel
            .doc
            .update_page(FIRST, |o| o.ocr_languages = own.clone());
        panel.doc.dirty = false;
        panel.frame(vec![]);
        panel.find("Not installed: deu");
        panel.click("deu + por");
        let page = |panel: &Panel| panel.doc.project.page_overrides(FIRST);
        assert_eq!(page(&panel).ocr_languages, own);
        assert!(!panel.doc.dirty);
        panel.click_in_list("deu");
        assert_eq!(page(&panel).ocr_languages.as_deref(), Some("por"));
    }

    /// The numbers that the panels do not reach, but the other programs do, stay as they are
    /// until they are changed.
    #[test]
    fn looking_at_the_panels_changes_nothing() {
        let mut o = ProcessingOptions::default();
        o.deskew.max_angle = 0.1;
        o.content.padding = 25.0;
        o.page_layout.margins = Margins::uniform(250.0);
        o.output.dpi = Dpi { x: 600, y: 300 };
        o.output.threshold.adjustment = 60;
        o.output.threshold.window_size = 2500;
        o.output.threshold.coef = -0.2;
        o.pdf.jpeg_quality = 5;
        // Not in the order they run, and one of them twice.
        for f in [Filter::ALL[3], Filter::ALL[0], Filter::ALL[3]] {
            o.output.filters.push(FilterSetting::new(f, None, 0.5));
        }
        let mut panel = Panel::new(Stage::Orientation, o.clone());
        panel.doc.update_page(FIRST, |p| p.rotation = Some(90.0));
        panel.doc.dirty = false;
        let page = panel.doc.project.page_overrides(FIRST);
        for stage in Stage::ALL {
            panel.stage = stage;
            for _ in 0..3 {
                panel.frame(vec![]);
            }
            assert!(!panel.doc.dirty, "{stage:?}");
        }
        assert_eq!(panel.doc.project.options, o);
        assert_eq!(panel.doc.project.page_overrides(FIRST), page);

        // Changed, the resolution is the same both ways.
        panel.stage = Stage::Output;
        panel.frame(vec![]);
        let pos = panel.find("600").center();
        panel.drag(pos, pos + vec2(20.0, 0.0));
        let dpi = panel.doc.project.options.output.dpi;
        assert!(dpi.x > 600 && dpi.x == dpi.y, "{dpi:?}");
    }

    #[test]
    fn margins_that_differ_are_changed_one_by_one() {
        let margins = |left, top, right, bottom| Margins {
            left,
            top,
            right,
            bottom,
        };
        let mut o = ProcessingOptions::default();
        o.page_layout.margins = margins(12.0, 5.0, 6.0, 7.0);
        let mut panel = Panel::new(Stage::Margins, o);
        let current = |panel: &Panel| {
            let page = panel.doc.project.page_overrides(FIRST);
            (page.margins).unwrap_or(panel.doc.project.options.page_layout.margins)
        };
        let widen = |panel: &mut Panel, text: &str| {
            let pos = panel.find(text).center();
            panel.drag(pos, pos + vec2(20.0, 0.0));
        };
        widen(&mut panel, "5.0");
        let m = current(&panel);
        assert!(m.top > 5.0, "{m:?}");
        assert_eq!(m, margins(12.0, m.top, 6.0, 7.0));

        // Made the same, that of the narrowest, they change together.
        panel.click("Same margin on every side");
        assert_eq!(current(&panel), Margins::uniform(6.0));
        widen(&mut panel, "6.0");
        let m = current(&panel);
        assert!(m.top > 6.0 && m == Margins::uniform(m.top), "{m:?}");
        // Until they are let go.
        panel.click("Same margin on every side");
        widen(&mut panel, &format!("{:.1}", m.top));
        assert_ne!(current(&panel).top, m.top);
        assert_eq!(
            current(&panel),
            margins(m.left, current(&panel).top, m.left, m.left)
        );
    }

    #[test]
    fn an_image_turned_by_hand_stays_so() {
        let mut panel = Panel::new(Stage::Orientation, ProcessingOptions::default());
        // Their text says that they are upside down.
        for img in &mut panel.doc.project.images {
            img.detected_orientation = Some(Orientation::UpsideDown);
        }
        panel.click("Rotate right");
        assert_eq!(panel.orientation(0), Orientation::Left);
        // The same as that of the settings, which its text would take away.
        panel.click("Rotate right");
        panel.doc.project.images[0].detected_orientation = None;
        assert_eq!(
            panel.doc.project.images[0].overrides.orientation,
            Some(Orientation::None)
        );

        // Applied to all, it stays on this image and goes to the other one turned by hand; the
        // text still tells for the third.
        let turned = |o: &mut ImageOverrides| o.orientation = Some(Orientation::Right);
        panel.doc.update_image(1, turned);
        panel.click("Apply to all images");
        panel.doc.project.images[0].detected_orientation = Some(Orientation::UpsideDown);
        assert_eq!(panel.doc.project.options.orientation, Orientation::None);
        assert_eq!(panel.orientation(0), Orientation::None);
        assert_eq!(panel.orientation(1), Orientation::None);
        assert_eq!(panel.orientation(2), Orientation::UpsideDown);

        panel.click("Reset");
        assert_eq!(panel.orientation(0), Orientation::UpsideDown);
    }

    #[test]
    fn a_layout_applied_to_all_takes_away_the_lines_of_others() {
        let line = CutLine::vertical(0.4);
        let two = SplitLayout::TwoPages { split: line };
        let offcut = SplitLayout::SinglePageCut {
            left: line,
            right: CutLine::vertical(1.0),
        };
        let splits = |panel: &Panel| {
            let images = &panel.doc.project.images;
            [1, 2].map(|i| images[i].overrides.split)
        };
        let start = || {
            let mut panel = Panel::new(Stage::Split, ProcessingOptions::default());
            panel.doc.update_image(1, |o| o.split = Some(two));
            panel.doc.update_image(2, |o| o.split = Some(offcut));
            panel
        };
        let mut panel = start();
        panel.click("Two pages");
        panel.click("Apply layout to all images");
        assert_eq!(panel.doc.project.options.layout, LayoutType::TwoPages);
        assert_eq!(splits(&panel), [Some(two), None]);

        // The automatic layout agrees with any line, but finds those of the selected images
        // again.
        let mut panel = start();
        panel.click("Apply layout to all images");
        assert_eq!(splits(&panel), [Some(two), Some(offcut)]);
        panel.doc.selection.extend([1, 2].map(|image| PageId {
            image,
            sub: SubPage::Single,
        }));
        panel.frame(vec![]);
        panel.click("Apply to 2 selected");
        assert_eq!(splits(&panel), [None, None]);
    }

    #[test]
    fn an_angle_set_for_all_pages_shows_as_manual() {
        let deskew = DeskewOptions {
            mode: Mode::Manual,
            angle: 1.5,
            ..Default::default()
        };
        let mut panel = Panel::new(
            Stage::Deskew,
            ProcessingOptions {
                deskew,
                ..Default::default()
            },
        );
        panel.find("1.50");
        assert!(!panel.doc.dirty);
        // This page by its text again, and the others as they were.
        panel.click("Automatic");
        assert_eq!(panel.doc.project.options.deskew.mode, Mode::Auto);
        assert_eq!(panel.doc.committed_rotation(FIRST), None);
        for image in [1, 2] {
            for sub in [SubPage::Single, SubPage::Left, SubPage::Right] {
                let page = PageId { image, sub };
                assert_eq!(panel.doc.committed_rotation(page), Some(1.5), "{page}");
            }
        }
        // And all of them by their text, whatever their pages are.
        panel.click("Apply to all pages");
        let images = &panel.doc.project.images;
        let mut pages = images.iter().flat_map(|i| i.pages.values());
        assert!(pages.all(|p| p.rotation.is_none()));
    }

    #[test]
    fn the_thickness_of_the_text_of_mixed_pages() {
        for (color, on) in [
            (ColorMode::BlackAndWhite, true),
            (ColorMode::ColorGrayscale, false),
            (ColorMode::Mixed, true),
            (ColorMode::Auto, true),
        ] {
            let mut o = ProcessingOptions::default();
            o.output.color_mode = color;
            let mut panel = Panel::new(Stage::Output, o);
            // The right half of the slider, after its name.
            let pos = panel.find("Thickness:").right_center() + vec2(80.0, 0.0);
            panel.drag(pos, pos);
            let thickness = panel.doc.project.page_overrides(FIRST).threshold_adjustment;
            assert_eq!(thickness.is_some(), on, "{color:?}: {thickness:?}");
        }
    }

    /// An image that is one page, whose print needs the adjustment `light_print`.
    fn analysis(light_print: i32) -> ImageAnalysis {
        let page = RectF::new(0.0, 0.0, 600.0, 800.0);
        ImageAnalysis {
            width: 600,
            height: 800,
            dpi: Dpi::square(150),
            dpi_source: DpiSource::File,
            color: false,
            orientation: Orientation::None,
            orientation_source: OrientationSource::default(),
            detected_orientation: None,
            maybe_upside_down: false,
            work_dpi: 150,
            work_size: [600, 800],
            split: SplitLayout::SinglePageUncut,
            split_detected: true,
            look_between: None,
            pages: vec![PageAnalysis {
                sub: SubPage::Single,
                outline: page.corners().to_vec(),
                skew: None,
                rotation: 0.0,
                page_size: [600.0, 800.0],
                content_box: Some(page),
                content_detected: true,
                paper_box: None,
                frame_box: None,
                light_print: Some(light_print),
            }],
        }
    }

    /// A page shows the thickness found for it until it has one of its own, which can be given to
    /// all pages.
    #[test]
    fn the_thickness_of_light_prints() {
        let mut o = ProcessingOptions::default();
        o.output.threshold.auto = true;
        let mut panel = Panel::new(Stage::Output, o);
        panel.doc.project.images[0].analysis = Some(analysis(45));
        panel.frame(vec![]);
        panel.find("45");
        let own = |panel: &Panel| panel.doc.project.page_overrides(FIRST).threshold_adjustment;
        let of_all = |panel: &Panel| {
            let threshold = panel.doc.project.options.output.threshold;
            (threshold.adjustment, threshold.auto)
        };
        // All pages like this one: each with what is found for it.
        panel.click("Apply to all pages");
        assert_eq!((own(&panel), of_all(&panel)), (None, (0, true)));
        let slider = panel.find("Thickness:").right_center() + vec2(40.0, 0.0);
        panel.drag(slider, slider);
        let thickness = own(&panel).expect("a thickness of its own");
        assert_ne!(thickness, 45);
        assert_eq!(of_all(&panel), (0, true));
        panel.click("Apply to all pages");
        assert_eq!((own(&panel), of_all(&panel)), (None, (thickness, false)));
        // And turned on again for all.
        panel.click("Thicker on light prints");
        assert_eq!(of_all(&panel), (thickness, true));
        panel.find("45");
    }

    #[test]
    fn a_page_has_a_despeckling_of_its_own() {
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        let own = |panel: &Panel| panel.doc.project.page_overrides(FIRST).despeckle;
        // The first list is that of the page.
        panel.click("Normal");
        panel.click_in_list("Aggressive");
        assert_eq!(own(&panel), Some(Despeckling::Aggressive));
        panel.click("Aggressive");
        panel.click_in_list("Normal");
        assert_eq!(own(&panel), None);
        panel.click("Normal");
        panel.click_in_list("Aggressive");
        panel.click("Apply to all pages");
        assert_eq!(own(&panel), None);
        let of_all = panel.doc.project.options.output.despeckle;
        assert_eq!(of_all, Some(DespeckleLevel::Aggressive));
    }

    /// The areas with settings of their own are made by the other programs; they are shown, and
    /// removed with the others.
    #[test]
    fn areas_with_settings_of_their_own_are_removed() {
        let mut panel = Panel::new(Stage::Output, ProcessingOptions::default());
        panel.doc.update_page(FIRST, |o| {
            o.bw_zones.push(BwZone {
                polygon: vec![[10.0, 10.0], [90.0, 10.0], [90.0, 40.0]],
                threshold_adjustment: Some(60),
                despeckle: Some(Despeckling::Off),
            });
        });
        panel.frame(vec![]);
        panel.find("Areas with a thickness or despeckling of their own: 1");
        panel.click("Remove the areas of this page");
        let overrides = panel.doc.project.page_overrides(FIRST);
        assert_eq!(overrides, PageOverrides::default());
    }
}

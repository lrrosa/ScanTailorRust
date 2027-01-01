//! Small images for people and agents: rendered pages, the analysis drawn over the oriented
//! input image, and contact sheets of many pages.

use anyhow::{Context, Result};
use rayon::prelude::*;
use scantailor_imageproc::rasterize::fill_except;
use scantailor_imageproc::scale::scale_to_gray;
use scantailor_imageproc::transform::warp_rgb;
use scantailor_imageproc::{Affine2, BWColor, BinaryImage, PointF, RectF, RgbImage};
use serde::Serialize;

use crate::accel::Accelerator;
use crate::geometry::{PageFrame, map_points};
use crate::io::{Dpi, OutputImage, SourceImage};
use crate::params::ColorMode;
use crate::project::{InkOutside, PageAnalysis, PageId, PagePlan, Project};

pub const OUTLINE_COLOR: [u8; 3] = [0, 90, 255];
pub const CONTENT_COLOR: [u8; 3] = [230, 30, 30];
pub const PAGE_RECT_COLOR: [u8; 3] = [0, 160, 0];
/// The paper, where dark borders were found around it.
pub const PAPER_COLOR: [u8; 3] = [210, 0, 210];

/// The oriented input image of `idx`, at most `max_size` pixels on its longer side, with the
/// page outlines (blue), content boxes (red) and page rects with margins (green).
pub fn analysis_overlay(
    project: &Project,
    accel: &Accelerator,
    idx: usize,
    src: &SourceImage,
    max_size: u32,
) -> Result<RgbImage> {
    let a = project.analysis(idx)?;
    a.check_source(src)?;
    let geom = a.geometry();
    let work = geom.work();
    let scale = (max_size.max(16) as f64 / work.size.0.max(work.size.1) as f64).min(1.0);
    let o = geom.oriented(a.work_dpi as f64 * scale);
    let (w, h) = o.size;
    let inv = o.xform.inverse().unwrap_or(Affine2::IDENTITY);
    let mut rgb = match &src.color {
        Some(c) => accel.warp_rgb(c, &inv, w, h, [255; 3]),
        None => gray_to_rgb(&accel.warp_gray(&src.gray, &inv, w, h, 255)),
    };
    // Work space -> preview.
    let to_preview = Affine2::scale(w as f64 / work.size.0 as f64, h as f64 / work.size.1 as f64);
    let plans = project.plan();
    for p in &a.pages {
        let frame = PageFrame {
            outline: p.outline.clone(),
            rotation: p.rotation,
        };
        let page_to_preview = frame
            .work_to_page()
            .inverse()
            .unwrap_or(Affine2::IDENTITY)
            .then(&to_preview);
        let rect_poly = |r: &RectF| map_points(&page_to_preview, &r.corners());
        if let Some(plan) = plans.iter().find(|pl| {
            pl.id
                == (PageId {
                    image: idx,
                    sub: p.sub,
                })
        }) {
            draw_polygon(&mut rgb, &rect_poly(&plan.page_rect), PAGE_RECT_COLOR, 1);
        }
        if let Some(r) = &p.paper_box {
            draw_polygon(&mut rgb, &rect_poly(r), PAPER_COLOR, 1);
        }
        if let Some(c) = &p.content_box {
            draw_polygon(&mut rgb, &rect_poly(c), CONTENT_COLOR, 2);
        }
        draw_polygon(
            &mut rgb,
            &map_points(&to_preview, &p.outline),
            OUTLINE_COLOR,
            2,
        );
    }
    Ok(rgb)
}

/// A page as it will be written, reduced to fit `max_size` pixels (and at most `max_dpi`).
pub fn page_preview(
    project: &Project,
    accel: &Accelerator,
    id: PageId,
    src: &SourceImage,
    max_size: u32,
    max_dpi: u32,
) -> Result<(OutputImage, Dpi)> {
    let plan = project.plan_for(id)?;
    let out = project.options.output.dpi;
    let longest = plan.output_size[0].max(plan.output_size[1]).max(1) as f64;
    let factor = (max_size.max(16) as f64 / longest)
        .min(max_dpi.max(10) as f64 / out.x.max(out.y) as f64)
        .min(1.0);
    let dpi = Dpi::new(
        ((out.x as f64 * factor).round() as u32).max(10),
        ((out.y as f64 * factor).round() as u32).max(10),
    );
    let (page, _) = reduced_page(project, accel, &plan, src, dpi)?;
    Ok((page, dpi))
}

/// The page of `plan` as it will be written, at the resolution `dpi`, below that of the output.
/// It is made at the resolution of the output and then reduced: in an image reduced before it
/// is made black and white, thin strokes are gray and turn white, and the page looks empty.
/// Only a page in color or gray, where that makes no difference, is made small at once. Also the
/// kind of the page written ([`OutputImage::kind`]): black and white is gray once reduced.
pub fn reduced_page(
    project: &Project,
    accel: &Accelerator,
    plan: &PagePlan,
    src: &SourceImage,
    dpi: Dpi,
) -> Result<(OutputImage, &'static str)> {
    let mode = project
        .page_overrides(plan.id)
        .color_mode
        .unwrap_or(project.options.output.color_mode);
    let out = project.options.output.dpi;
    if mode == ColorMode::ColorGrayscale || (dpi.x >= out.x && dpi.y >= out.y) {
        let page = project.render_page(accel, src, plan, Some(dpi))?;
        let kind = page.kind();
        return Ok((page, kind));
    }
    let page = project.render_page(accel, src, plan, None)?;
    let (w, h) = page.size();
    let part = |n: u32, dpi: u32, out: u32| {
        ((n as f64 * dpi as f64 / out.max(1) as f64).round() as u32).clamp(1, n.max(1))
    };
    let small = shrink(&page, part(w, dpi.x, out.x), part(h, dpi.y, out.y));
    Ok((small, page.kind()))
}

/// `img` reduced to `w x h` pixels, each the mean of those it covers: black and white becomes
/// gray.
pub fn shrink(img: &OutputImage, w: u32, h: u32) -> OutputImage {
    let (sw, sh) = img.size();
    if (sw, sh) == (w, h) {
        return img.clone();
    }
    match img {
        OutputImage::Rgb(c) => {
            let inv = Affine2::scale(sw as f64 / w as f64, sh as f64 / h as f64);
            OutputImage::Rgb(warp_rgb(c, &inv, w, h, [255; 3]))
        }
        other => OutputImage::Gray(scale_to_gray(&other.to_gray(), w, h)),
    }
}

pub fn gray_to_rgb(g: &scantailor_imageproc::GrayImage) -> RgbImage {
    let data = g.data().iter().flat_map(|&v| [v, v, v]).collect();
    RgbImage::from_raw(g.width(), g.height(), data)
}

pub fn draw_polygon(img: &mut RgbImage, pts: &[PointF], color: [u8; 3], thickness: u32) {
    for i in 0..pts.len() {
        draw_line(img, pts[i], pts[(i + 1) % pts.len()], color, thickness);
    }
}

pub fn draw_line(img: &mut RgbImage, a: PointF, b: PointF, color: [u8; 3], thickness: u32) {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let steps = (b.x - a.x).abs().max((b.y - a.y).abs()).ceil().max(1.0) as i64;
    let t = thickness.max(1) as i64;
    let row = w as usize * 3;
    let data = img.data_mut();
    for s in 0..=steps {
        let f = s as f64 / steps as f64;
        let x0 = (a.x + (b.x - a.x) * f).floor() as i64 - (t - 1) / 2;
        let y0 = (a.y + (b.y - a.y) * f).floor() as i64 - (t - 1) / 2;
        for y in y0.max(0)..(y0 + t).min(h) {
            for x in x0.max(0)..(x0 + t).min(w) {
                let i = y as usize * row + x as usize * 3;
                data[i..i + 3].copy_from_slice(&color);
            }
        }
    }
}

// ---- contact sheets ---------------------------------------------------------------------------

/// The color of the sides of a content box with ink just outside them.
pub const INK_OUTSIDE_COLOR: [u8; 3] = [255, 140, 0];

/// The part of the deskewed page `p` that [`page_overlay`] shows, in its pixels: the page and its
/// page rect, which may begin left of it and above it.
pub fn overlay_area(p: &PageAnalysis, plan: &PagePlan) -> RectF {
    RectF::new(0.0, 0.0, p.page_size[0], p.page_size[1]).unite(&plan.page_rect)
}

/// A deskewed page with its layout drawn over it, at most `max_size` pixels on its longer side,
/// gray outside the page: the page outline (blue), the paper where dark borders were found
/// around it (magenta), the content box with its padding (red), the page rect with the margins
/// (green), and in orange the sides of the content box with ink just outside them.
pub fn page_overlay(
    project: &Project,
    accel: &Accelerator,
    plan: &PagePlan,
    src: &SourceImage,
    max_size: u32,
    ink: &InkOutside,
) -> Result<RgbImage> {
    project.analysis(plan.id.image)?.check_source(src)?;
    let p = project.page_analysis(plan.id)?;
    let (orig_to_page, frame) = project.page_transform(plan.id)?;
    let region = overlay_area(p, plan);
    let s = (max_size.max(16) as f64 / region.w.max(region.h).max(1.0)).min(1.0);
    let to_thumb = Affine2::translate(-region.x, -region.y).then(&Affine2::scale(s, s));
    let inv = orig_to_page
        .then(&to_thumb)
        .inverse()
        .context("degenerate page transform")?;
    let (w, h) = (
        (region.w * s).round().max(1.0) as u32,
        (region.h * s).round().max(1.0) as u32,
    );
    // Outside the scan: a middle gray, so that white margins show.
    let mut rgb = match &src.color {
        Some(c) => accel.warp_rgb(c, &inv, w, h, [150; 3]),
        None => gray_to_rgb(&accel.warp_gray(&src.gray, &inv, w, h, 150)),
    };
    let poly = |r: &RectF| map_points(&to_thumb, &r.corners());
    let outline = map_points(&to_thumb, &frame.outline_in_page());
    // What lies outside the page is not part of it: gray, like what lies outside the scan.
    let mut inside = BinaryImage::filled(w, h, BWColor::Black);
    fill_except(&mut inside, BWColor::White, &outline);
    let row = w as usize * 3;
    let data = rgb.data_mut();
    for y in 0..h {
        for x in 0..w {
            if !inside.get(x, y) {
                let i = y as usize * row + x as usize * 3;
                data[i..i + 3].copy_from_slice(&[150; 3]);
            }
        }
    }
    draw_polygon(&mut rgb, &outline, OUTLINE_COLOR, 1);
    if let Some(r) = &p.paper_box {
        draw_polygon(&mut rgb, &poly(r), PAPER_COLOR, 1);
    }
    draw_polygon(&mut rgb, &poly(&plan.page_rect), PAGE_RECT_COLOR, 1);
    if plan.has_content {
        let c = poly(&plan.content);
        draw_polygon(&mut rgb, &c, CONTENT_COLOR, 2);
        let [tl, tr, br, bl] = [c[0], c[1], c[2], c[3]];
        for (side, _) in ink.sides() {
            let (a, b) = match side {
                "left" => (bl, tl),
                "top" => (tl, tr),
                "right" => (tr, br),
                _ => (br, bl),
            };
            draw_line(&mut rgb, a, b, INK_OUTSIDE_COLOR, 4);
        }
    }
    Ok(rgb)
}

/// What a contact sheet shows of each page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetView {
    /// The deskewed page with its layout ([`page_overlay`]).
    Boxes,
    /// The page as it will be written.
    Output,
}

/// A page of a contact sheet: where it is, and what may need a look.
#[derive(Clone, Debug, Serialize)]
pub struct SheetPage {
    pub page: PageId,
    pub row: u32,
    pub column: u32,
    /// Where its picture is in the sheet: x, y, width and height, pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<[u32; 4]>,
    /// The resolution of the picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpi: Option<f64>,
    /// What the picture shows, in [`SheetView::Boxes`]: x, y, width and height in pixels of the
    /// deskewed page ([`overlay_area`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_area: Option<[f64; 4]>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub blank: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The height of the label under each cell of a contact sheet.
const LABEL: u32 = 22;
const GAP: u32 = 6;

/// A contact sheet of the pages of `plans`: `columns` cells a row (fewer when there are fewer
/// pages), each a picture of at most
/// `cell` pixels with the page's name under it (on orange when the page has warnings). The
/// images are read `jobs` at a time; `progress(done, total)` is called between them and stops
/// the work when it fails.
#[allow(clippy::too_many_arguments)]
pub fn contact_sheet(
    project: &Project,
    accel: &Accelerator,
    plans: &[PagePlan],
    view: SheetView,
    columns: u32,
    cell: u32,
    jobs: usize,
    progress: &mut dyn FnMut(usize, usize) -> Result<()>,
) -> Result<(RgbImage, Vec<SheetPage>)> {
    let columns = columns.clamp(1, plans.len().max(1) as u32);
    let mut pages: Vec<SheetPage> = plans
        .iter()
        .enumerate()
        .map(|(i, plan)| SheetPage {
            page: plan.id,
            row: i as u32 / columns,
            column: i as u32 % columns,
            picture: None,
            dpi: None,
            page_area: None,
            blank: !plan.has_content,
            warnings: Vec::new(),
            error: None,
        })
        .collect();
    // The pages of each image, in the order of the sheet.
    let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
    for (i, plan) in plans.iter().enumerate() {
        match groups.iter_mut().find(|g| g.0 == plan.id.image) {
            Some(g) => g.1.push(i),
            None => groups.push((plan.id.image, vec![i])),
        }
    }
    let mut thumbs: Vec<Option<RgbImage>> = vec![None; plans.len()];
    let mut done = 0;
    for chunk in groups.chunks(jobs.max(1)) {
        progress(done, groups.len())?;
        let results: Vec<Vec<(usize, Result<Cell>)>> = chunk
            .par_iter()
            .map(|(img, items)| {
                let src = project.images[*img].load();
                items
                    .iter()
                    .map(|&i| {
                        let plan = &plans[i];
                        let r = match &src {
                            Ok(src) => sheet_cell(project, accel, plan, src, view, cell),
                            Err(e) => Err(anyhow::anyhow!("{e:#}")),
                        };
                        (i, r)
                    })
                    .collect()
            })
            .collect();
        for (i, r) in results.into_iter().flatten() {
            match r {
                Ok(c) => {
                    let page = &mut pages[i];
                    // Its place in the cell is added below.
                    page.picture = Some([0, 0, c.picture.width(), c.picture.height()]);
                    page.dpi = Some(c.dpi);
                    page.page_area = c.area.map(|r| [r.x, r.y, r.w, r.h]);
                    page.warnings = c.warnings;
                    thumbs[i] = Some(c.picture);
                }
                Err(e) => pages[i].error = Some(format!("{e:#}")),
            }
        }
        done += chunk.len();
    }
    progress(done, groups.len())?;

    let rows = (plans.len() as u32).div_ceil(columns).max(1);
    let (cw, ch) = (cell + GAP, cell + LABEL + GAP);
    let (w, h) = (columns * cw + GAP, rows * ch + GAP);
    let mut sheet = RgbImage::from_raw(w, h, vec![225; (w * h * 3) as usize]);
    for (page, thumb) in pages.iter_mut().zip(&thumbs) {
        let (x0, y0) = (GAP + page.column * cw, GAP + page.row * ch);
        fill(&mut sheet, x0, y0, cell, cell, [255; 3]);
        if let Some(t) = thumb {
            let (tw, th) = (t.width().min(cell), t.height().min(cell));
            let (x, y) = (x0 + (cell - tw) / 2, y0 + (cell - th) / 2);
            blit(&mut sheet, t, x, y);
            page.picture = Some([x, y, tw, th]);
        }
        let flagged = !page.warnings.is_empty() || page.error.is_some();
        let bg = if flagged { [255, 190, 110] } else { [255; 3] };
        fill(&mut sheet, x0, y0 + cell, cell, LABEL, bg);
        let label = page.page.to_string();
        let text_w = label.len() as u32 * 12 - 2;
        draw_text(
            &mut sheet,
            &label,
            x0 + cell.saturating_sub(text_w) / 2,
            y0 + cell + (LABEL - 14) / 2,
            2,
            [0; 3],
        );
    }
    Ok((sheet, pages))
}

/// The picture of a page in a contact sheet, its resolution, the part of the deskewed page it
/// shows ([`SheetPage::page_area`]) and the warnings of the page.
struct Cell {
    picture: RgbImage,
    dpi: f64,
    area: Option<RectF>,
    warnings: Vec<String>,
}

/// The cell of one page of a contact sheet.
fn sheet_cell(
    project: &Project,
    accel: &Accelerator,
    plan: &PagePlan,
    src: &SourceImage,
    view: SheetView,
    cell: u32,
) -> Result<Cell> {
    let ink = project.ink_outside(accel, src, plan)?;
    let (picture, dpi, area) = match view {
        SheetView::Boxes => {
            let area = overlay_area(project.page_analysis(plan.id)?, plan);
            let picture = page_overlay(project, accel, plan, src, cell, &ink)?;
            let work_dpi = project.analysis(plan.id.image)?.work_dpi as f64;
            let dpi = work_dpi * picture.width() as f64 / area.w.max(1.0);
            (picture, dpi, Some(area))
        }
        SheetView::Output => {
            let (img, _) = page_preview(project, accel, plan.id, src, cell, 150)?;
            let out = project.options.output.dpi;
            let dpi = out.x as f64 * img.size().0 as f64 / plan.output_size[0].max(1) as f64;
            let picture = match img {
                OutputImage::Rgb(c) => c,
                other => gray_to_rgb(&other.to_gray()),
            };
            (picture, dpi, None)
        }
    };
    Ok(Cell {
        picture,
        dpi,
        area,
        warnings: ink.warnings(),
    })
}

pub(crate) fn fill(img: &mut RgbImage, x0: u32, y0: u32, w: u32, h: u32, color: [u8; 3]) {
    let (iw, ih) = (img.width(), img.height());
    let row = iw as usize * 3;
    let data = img.data_mut();
    for y in y0..(y0 + h).min(ih) {
        for x in x0..(x0 + w).min(iw) {
            let i = y as usize * row + x as usize * 3;
            data[i..i + 3].copy_from_slice(&color);
        }
    }
}

pub(crate) fn blit(dst: &mut RgbImage, src: &RgbImage, x0: u32, y0: u32) {
    let (dw, dh) = (dst.width(), dst.height());
    let w = src.width().min(dw.saturating_sub(x0)) as usize;
    let src_row = src.width() as usize * 3;
    let dst_row = dw as usize * 3;
    let sd = src.data();
    let dd = dst.data_mut();
    for y in 0..src.height().min(dh.saturating_sub(y0)) as usize {
        let s = y * src_row;
        let d = (y0 as usize + y) * dst_row + x0 as usize * 3;
        dd[d..d + w * 3].copy_from_slice(&sd[s..s + w * 3]);
    }
}

/// Glyphs of 5 x 7 pixels for the names of pages.
fn glyph(c: char) -> Option<[&'static str; 7]> {
    Some(match c {
        '0' => [
            " ### ", "#   #", "#  ##", "# # #", "##  #", "#   #", " ### ",
        ],
        '1' => [
            "  #  ", " ##  ", "  #  ", "  #  ", "  #  ", "  #  ", " ### ",
        ],
        '2' => [
            " ### ", "#   #", "    #", "   # ", "  #  ", " #   ", "#####",
        ],
        '3' => [
            "#####", "   # ", "  #  ", "   # ", "    #", "#   #", " ### ",
        ],
        '4' => [
            "   # ", "  ## ", " # # ", "#  # ", "#####", "   # ", "   # ",
        ],
        '5' => [
            "#####", "#    ", "#### ", "    #", "    #", "#   #", " ### ",
        ],
        '6' => [
            "  ## ", " #   ", "#    ", "#### ", "#   #", "#   #", " ### ",
        ],
        '7' => [
            "#####", "    #", "   # ", "  #  ", " #   ", " #   ", " #   ",
        ],
        '8' => [
            " ### ", "#   #", "#   #", " ### ", "#   #", "#   #", " ### ",
        ],
        '9' => [
            " ### ", "#   #", "#   #", " ####", "    #", "   # ", " ##  ",
        ],
        'L' => [
            "#    ", "#    ", "#    ", "#    ", "#    ", "#    ", "#####",
        ],
        'R' => [
            "#### ", "#   #", "#   #", "#### ", "# #  ", "#  # ", "#   #",
        ],
        _ => return None,
    })
}

/// Writes `text` with its top left corner at (`x`, `y`), each glyph pixel `scale` pixels wide.
pub(crate) fn draw_text(
    img: &mut RgbImage,
    text: &str,
    x: u32,
    y: u32,
    scale: u32,
    color: [u8; 3],
) {
    for (n, c) in text.chars().enumerate() {
        let Some(g) = glyph(c) else { continue };
        let gx = x + n as u32 * 6 * scale;
        for (row, line) in g.iter().enumerate() {
            for (col, b) in line.bytes().enumerate() {
                if b == b'#' {
                    fill(
                        img,
                        gx + col as u32 * scale,
                        y + row as u32 * scale,
                        scale,
                        scale,
                        color,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_imageproc::{BWColor, BinaryImage, Rect};

    /// Reduced four times, a stroke one pixel wide is light gray: it does not go, as it does when
    /// the page is made black and white after it is reduced.
    #[test]
    fn thin_strokes_stay_in_a_reduced_page() {
        let mut page = BinaryImage::new(400, 200);
        page.fill_rect(Rect::new(201, 0, 1, 200), BWColor::Black);
        page.fill_rect(Rect::new(40, 40, 40, 40), BWColor::Black);
        let small = shrink(&OutputImage::Bilevel(page), 100, 50);
        assert_eq!(small.size(), (100, 50));
        let gray = small.to_gray();
        assert!(
            (170..220).contains(&gray.get(50, 25)),
            "{}",
            gray.get(50, 25)
        );
        assert_eq!((gray.get(15, 15), gray.get(80, 25)), (0, 255));
        // At its own size it is the same page.
        assert_eq!(shrink(&small, 100, 50).size(), (100, 50));
    }
}

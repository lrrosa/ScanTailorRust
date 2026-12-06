//! Small images for people and agents: rendered pages, and the analysis drawn over the oriented
//! input image.

use anyhow::Result;
use scantailor_imageproc::{Affine2, PointF, RectF, RgbImage};

use crate::accel::Accelerator;
use crate::geometry::{PageFrame, map_points};
use crate::io::{Dpi, OutputImage, SourceImage};
use crate::project::{PageId, Project};

pub const OUTLINE_COLOR: [u8; 3] = [0, 90, 255];
pub const CONTENT_COLOR: [u8; 3] = [230, 30, 30];
pub const PAGE_RECT_COLOR: [u8; 3] = [0, 160, 0];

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

/// Renders a page at a resolution that fits `max_size` pixels (and at most `max_dpi`).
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
    Ok((project.render_page(accel, src, &plan, Some(dpi))?, dpi))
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

//! Dewarping in the output stage (`OutputGenerator::processWithDewarping`): the model of the page
//! is found on a gray copy of the page at 200 DPI, taken back to the original image, and the
//! page is rendered from the original through it ([`scantailor_imageproc::dewarp`]).
//!
//! The model domain, the rectangle of the output that the dewarped page fills, is that of the
//! original: the bounding box of the model's curves, its height shrunk about the middle of the
//! page by the arc length of the curves, so that the page keeps its proportions. A line is
//! straightened at the height of its highest (or lowest) point, so what is above the top curve
//! moves up with it. Unlike the original, the domain is then moved so that the top of the ink
//! stays where it was, and the ink on the page: pages have no margins of their own by default.
//! Ink that would come out larger than the page is made smaller, rather than cut.
//!
//! The marginal mode takes the curves from the edges of the paper
//! ([`scantailor_imageproc::dewarp::marginal`]), the manual one from the page's own
//! ([`DewarpCurves`]). As in ScanTailor Advanced, a page dewarped by them is deskewed again
//! afterwards ("post deskew"): their curves need not lie along the lines of text. The widths of
//! the letters may be evened out ([`scantailor_imageproc::dewarp::width`], ScanTailor OCR).

use scantailor_imageproc::binarize::otsu_threshold_of;
use scantailor_imageproc::binary::BinaryImage;
use scantailor_imageproc::dewarp::geom::V2;
use scantailor_imageproc::dewarp::marginal::marginal_model;
use scantailor_imageproc::dewarp::model::{Curve, DistortionModel};
use scantailor_imageproc::dewarp::raster::{
    dewarp_gray, dewarp_rgb, output_to_source, source_to_output,
};
use scantailor_imageproc::dewarp::surface::CylindricalSurfaceDewarper;
use scantailor_imageproc::dewarp::{self, Method, width};
use scantailor_imageproc::skew::{Skew, SkewFinder};
use scantailor_imageproc::transform::{warp_gray, warp_rgb};
use scantailor_imageproc::{Affine2, GrayImage, PointF, Rect, RectF, RgbImage};

use crate::accel::Accelerator;
use crate::io::SourceImage;
use crate::params::{DewarpCurves, DewarpMode};

/// What dewarps a page: its settings in the render job. The fields after the depth are left out
/// of the stamps of the output files when they are as by default.
#[derive(Clone, Debug, PartialEq)]
pub struct DewarpJob {
    pub mode: DewarpMode,
    pub depth_perception: f64,
    /// The spine is on the left of the page (a right page): in the marginal mode, where the
    /// curves bend.
    pub spine_left: bool,
    /// In the manual mode, the page's own curves; `None` there takes those of the automatic mode.
    pub curves: Option<DewarpCurves>,
    /// The widths of the letters evened out.
    pub even_widths: bool,
}

/// Points along a curve where one sets it by hand, at first.
pub const CONTROL_POINTS: usize = 5;

impl DewarpCurves {
    /// The model of the curves; `None` for one that can't be.
    pub fn model(&self) -> Option<DistortionModel> {
        let curve = |pts: &[[f64; 2]]| {
            Curve::through(&pts.iter().map(|&[x, y]| V2::new(x, y)).collect::<Vec<_>>())
        };
        let model = DistortionModel::new(curve(&self.top), curve(&self.bottom));
        model.is_valid().then_some(model)
    }

    /// Curves to start setting by hand from: [`CONTROL_POINTS`] points along each of those of
    /// `model`.
    pub fn of_model(model: &DistortionModel) -> DewarpCurves {
        let pts = |c: &Curve| {
            c.control_points(CONTROL_POINTS)
                .into_iter()
                .map(|p| [p.x, p.y])
                .collect()
        };
        DewarpCurves {
            top: pts(&model.top),
            bottom: pts(&model.bottom),
        }
    }
}

/// Resolution the skew of a page is looked for at after the dewarping.
const POST_DESKEW_DPI: f64 = 150.0;
/// Resolution the widths of the letters are measured at.
const WIDTHS_DPI: f64 = 300.0;

/// The resolution the lines of text are traced at.
const TRACING_DPI: f64 = 200.0;

/// The model of a page and how its output is rendered through it.
#[derive(Clone, Debug)]
pub struct Dewarping {
    /// The model, in original image pixels.
    pub model: DistortionModel,
    dewarper: CylindricalSurfaceDewarper,
    /// Where the dewarped page goes in the output.
    domain: RectF,
    /// Output pixels of the page without dewarping -> original image pixels.
    out_to_orig: Affine2,
    /// The rotation of the dewarped page about its middle, after it ("post deskew"), in degrees;
    /// 0 for none.
    rotation: f64,
    /// The output size it was found for.
    size: (u32, u32),
}

impl Dewarping {
    /// The dewarping of a page of `w` x `h` output pixels at `dpi`, whose content box is
    /// `content`; `orig_to_out` maps original image pixels to output ones. `None` when the page
    /// has no model, and is left as it is.
    #[allow(clippy::too_many_arguments)]
    pub fn find(
        accel: &Accelerator,
        src: &SourceImage,
        job: &DewarpJob,
        orig_to_out: &Affine2,
        (w, h): (u32, u32),
        dpi: (u32, u32),
        content: Rect,
    ) -> Option<Dewarping> {
        if job.mode.is_off() {
            return None;
        }
        let (sx, sy) = (
            TRACING_DPI / dpi.0.max(1) as f64,
            TRACING_DPI / dpi.1.max(1) as f64,
        );
        let out_to_trace = Affine2::scale(sx, sy);
        let trace_to_orig = orig_to_out.then(&out_to_trace).inverse()?;
        let (tw, th) = (
            ((w as f64 * sx).round() as u32).max(2),
            ((h as f64 * sy).round() as u32).max(2),
        );
        let page = accel.warp_gray(&src.gray, &trace_to_orig, tw, th, 0xff);
        let content = out_to_trace
            .map_rect_bounds(&content.to_f())
            .to_rect_outer()
            .intersect(&Rect::of_size(tw, th));
        let to_orig = |p: V2| V2::from(trace_to_orig.map(p.into()));
        let ink: Vec<V2> = outer_ink(&page, content).into_iter().map(to_orig).collect();
        let found = |method| {
            let Some(model) = dewarp::find_model(&page, content, method) else {
                log::debug!("dewarping: no model found, the page is left as it is");
                return None;
            };
            Some(DistortionModel::new(
                model.top.mapped(to_orig),
                model.bottom.mapped(to_orig),
            ))
        };
        let model = match job.mode {
            DewarpMode::Off => return None,
            DewarpMode::Auto => found(Method::Auto)?,
            DewarpMode::Trapezoid => found(Method::Trapezoid)?,
            DewarpMode::Manual => match job.curves.as_ref() {
                Some(c) => c.model().or_else(|| {
                    log::debug!("dewarping: the curves set by hand make no model");
                    None
                })?,
                None => found(Method::Auto)?,
            },
            DewarpMode::Marginal => {
                let out_to_orig = orig_to_out.inverse()?;
                let o = |x: f64, y: f64| V2::from(out_to_orig.map(PointF::new(x, y)));
                let c = content.to_f();
                let c = out_to_trace.inverse()?.map_rect_bounds(&c);
                let up = o(0.0, 0.0) - o(0.0, 1.0);
                let model = marginal_model(
                    &src.gray,
                    [o(c.x, c.y), o(c.right(), c.y)],
                    [o(c.x, c.bottom()), o(c.right(), c.bottom())],
                    up,
                    job.spine_left,
                );
                if model.is_none() {
                    log::debug!("dewarping: the edges of the paper make no model");
                }
                model?
            }
        };
        log::debug!(
            "dewarping: a model of {} and {} points, the top curve from {:?} to {:?}",
            model.top.polyline.len(),
            model.bottom.polyline.len(),
            model.top.polyline[0],
            model.top.polyline.last().unwrap()
        );
        let mut d = Self::with_model(model, job.depth_perception, orig_to_out, (w, h), &ink)?;
        let content = out_to_trace
            .inverse()?
            .map_rect_bounds(&content.to_f())
            .to_rect_outer();
        if job.even_widths {
            d.even_out_letter_widths(&src.gray, content, dpi.0);
        }
        if matches!(job.mode, DewarpMode::Marginal | DewarpMode::Manual) {
            d.post_deskew(&src.gray, dpi.0);
        }
        Some(d)
    }

    /// The page at the resolution `dpi` instead of `full` (as large at most), with `domain` and
    /// the scale it was rendered at.
    fn small_gray(&self, gray: &GrayImage, full: u32, dpi: f64) -> Option<(GrayImage, f64)> {
        let s = (dpi / full.max(1) as f64).min(1.0);
        let (w, h) = (
            ((self.size.0 as f64 * s).round() as u32).max(2),
            ((self.size.1 as f64 * s).round() as u32).max(2),
        );
        let dm = &self.domain;
        let domain = RectF::new(dm.x * s, dm.y * s, dm.w * s, dm.h * s);
        let img = dewarp_gray(gray, w, h, &self.dewarper, &domain, 0xff).ok()?;
        Some((img, s))
    }

    /// Evens out the widths of the letters within `content` (the content box of the page
    /// without dewarping, output pixels), measured on the dewarped page.
    fn even_out_letter_widths(&mut self, gray: &GrayImage, content: Rect, dpi: u32) {
        let Some((img, s)) = self.small_gray(gray, dpi, WIDTHS_DPI) else {
            return;
        };
        let area = self.map_rect(content, self.size.0, self.size.1);
        let area = Rect::from_ltrb(
            (area.x as f64 * s).floor() as i32,
            (area.y as f64 * s).floor() as i32,
            (area.right() as f64 * s).ceil() as i32,
            (area.bottom() as f64 * s).ceil() as i32,
        );
        let samples = width::measure(&img, area, (dpi as f64 * s).round() as u32);
        let correction = width::correction(&samples, self.domain.x * s, self.domain.w * s);
        if let Some(c) = &correction {
            log::debug!(
                "dewarping: letter widths evened out, the middle of the page goes to {:.3}",
                c.map(0.5)
            );
        }
        self.dewarper.set_width_correction(correction);
    }

    /// Finds the skew left on the dewarped page and turns it by as much the other way.
    fn post_deskew(&mut self, gray: &GrayImage, dpi: u32) {
        let Some((img, _)) = self.small_gray(gray, dpi, POST_DESKEW_DPI) else {
            return;
        };
        let bw = BinaryImage::from_gray(&img, otsu_threshold_of(&img));
        let skew = SkewFinder::default().find_skew(&bw);
        if skew.angle != 0.0 && skew.confidence >= Skew::GOOD_CONFIDENCE {
            log::debug!("dewarping: deskewed again by {:.2}°", -skew.angle);
            self.rotation = -skew.angle;
        }
    }

    /// The dewarped page -> the page turned by the post deskew.
    fn turn(&self) -> Option<Affine2> {
        (self.rotation != 0.0).then(|| {
            let c = PointF::new(self.size.0 as f64 / 2.0, self.size.1 as f64 / 2.0);
            Affine2::rotate_deg_around(self.rotation, c)
        })
    }

    /// The dewarping by a model in original image pixels, keeping the points `ink` (original
    /// image pixels, the outer ink of the page) as high as they were and on the page; `None` for
    /// a model that can't be.
    pub fn with_model(
        model: DistortionModel,
        depth_perception: f64,
        orig_to_out: &Affine2,
        (w, h): (u32, u32),
        ink: &[V2],
    ) -> Option<Dewarping> {
        if !model.is_valid() {
            return None;
        }
        let dewarper = CylindricalSurfaceDewarper::new(
            &model.top.polyline,
            &model.bottom.polyline,
            depth_perception,
        )
        .ok()?;
        let domain = model.model_domain(
            &dewarper,
            orig_to_out,
            &RectF::new(0.0, 0.0, w as f64, h as f64),
        );
        if domain.is_empty() || !(domain.w.is_finite() && domain.h.is_finite()) {
            return None;
        }
        let mut d = Dewarping {
            model,
            dewarper,
            domain,
            out_to_orig: orig_to_out.inverse()?,
            rotation: 0.0,
            size: (w, h),
        };
        let before: Vec<PointF> = ink.iter().map(|&p| orig_to_out.map(p.into())).collect();
        let after: Vec<PointF> = ink
            .iter()
            .filter_map(|&p| source_to_output(&d.dewarper, &d.domain, p).ok())
            .filter(|q| q.is_finite())
            .map(PointF::from)
            .collect();
        if let (Some(b), Some(mut a)) = (ink_bounds(&before), ink_bounds(&after)) {
            // Ink larger than the page: everything smaller, about the top left of the ink.
            let f = (w as f64 / a.w).min(h as f64 / a.h).min(1.0);
            if f < 1.0 {
                let dm = &mut d.domain;
                (dm.x, dm.y) = (a.x + (dm.x - a.x) * f, a.y + (dm.y - a.y) * f);
                (dm.w, dm.h) = (dm.w * f, dm.h * f);
                (a.w, a.h) = (a.w * f, a.h * f);
            }
            // The least move from `want` that keeps `lo..hi` within `0..size`.
            let keep =
                |want: f64, lo: f64, hi: f64, size: f64| want.clamp(-lo, (size - hi).max(-lo));
            d.domain.x += keep(0.0, a.x, a.right(), w as f64);
            d.domain.y += keep(b.y - a.y, a.y, a.bottom(), h as f64);
        }
        Some(d)
    }

    /// The gray page, `w` x `h`, from the original's gray; `None` if the model fails there.
    pub fn gray(&self, src: &GrayImage, w: u32, h: u32) -> Option<GrayImage> {
        let img = dewarp_gray(src, w, h, &self.dewarper, &self.domain, 0xff).ok()?;
        Some(match self.turn().and_then(|t| t.inverse()) {
            Some(back) => warp_gray(&img, &back, w, h, 0xff),
            None => img,
        })
    }

    /// The color page, `w` x `h`, from the original's colors; `None` if the model fails there.
    pub fn rgb(&self, src: &RgbImage, w: u32, h: u32) -> Option<RgbImage> {
        let img = dewarp_rgb(src, w, h, &self.dewarper, &self.domain, [0xff; 3]).ok()?;
        Some(match self.turn().and_then(|t| t.inverse()) {
            Some(back) => warp_rgb(&img, &back, w, h, [0xff; 3]),
            None => img,
        })
    }

    /// The size of the output it was found for, pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Where a point of the original image (pixels) goes in the dewarped page (output pixels);
    /// `None` where the model fails.
    pub fn original_to_output(&self, p: PointF) -> Option<PointF> {
        let q = source_to_output(&self.dewarper, &self.domain, V2::from(p))
            .ok()
            .filter(|q| q.is_finite())
            .map(PointF::from)?;
        Some(self.turn().map_or(q, |t| t.map(q)))
    }

    /// The point of the original image (pixels) that a point of the dewarped page (output
    /// pixels) shows: the inverse of [`Dewarping::original_to_output`]. `None` where the model
    /// fails.
    pub fn output_to_original(&self, p: PointF) -> Option<PointF> {
        let p = match self.turn() {
            Some(t) => t.inverse()?.map(p),
            None => p,
        };
        output_to_source(&self.dewarper, &self.domain, V2::from(p))
            .ok()
            .filter(|q| q.is_finite())
            .map(PointF::from)
    }

    /// Where a point of the page without dewarping (output pixels) goes in the dewarped one;
    /// `None` where the model fails.
    fn try_map(&self, p: PointF) -> Option<PointF> {
        self.original_to_output(self.out_to_orig.map(p))
    }

    /// Where a point of the page without dewarping (output pixels) goes in the dewarped one;
    /// itself if the model fails there.
    pub fn map_point(&self, p: PointF) -> PointF {
        self.try_map(p).unwrap_or(p)
    }

    /// The box around where the box `r` (output pixels) goes, within `w` x `h`: its edges are
    /// followed every 16 pixels.
    pub fn map_rect(&self, r: Rect, w: u32, h: u32) -> Rect {
        let mut pts = Vec::new();
        let (x0, y0, x1, y1) = (r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64);
        let steps = |len: f64| (len / 16.0).ceil().max(1.0) as usize;
        let (nx, ny) = (steps(x1 - x0), steps(y1 - y0));
        for i in 0..=nx {
            let x = x0 + (x1 - x0) * i as f64 / nx as f64;
            pts.extend(self.try_map(PointF::new(x, y0)));
            pts.extend(self.try_map(PointF::new(x, y1)));
        }
        for i in 0..=ny {
            let y = y0 + (y1 - y0) * i as f64 / ny as f64;
            pts.extend(self.try_map(PointF::new(x0, y)));
            pts.extend(self.try_map(PointF::new(x1, y)));
        }
        if pts.is_empty() {
            return r.intersect(&Rect::of_size(w, h));
        }
        // Rounded outwards, but for what the arithmetic leaves of a whole pixel.
        let b = RectF::bounding(&pts);
        let (l, t) = ((b.x + 1e-6).floor(), (b.y + 1e-6).floor());
        let (r, btm) = ((b.right() - 1e-6).ceil(), (b.bottom() - 1e-6).ceil());
        Rect::from_ltrb(l as i32, t as i32, r as i32, btm as i32).intersect(&Rect::of_size(w, h))
    }
}

/// The outer ink of `page` within `content`: the topmost and bottommost dark pixels of every
/// other column, the leftmost and rightmost ones of every other row (pixel middles). The box is
/// taken a pixel in, which leaves out what its rounding takes of the page around it.
fn outer_ink(page: &GrayImage, content: Rect) -> Vec<V2> {
    let content = Rect::new(
        content.x + 1,
        content.y + 1,
        (content.w - 2).max(0),
        (content.h - 2).max(0),
    )
    .intersect(&Rect::of_size(page.width(), page.height()));
    if content.is_empty() {
        return Vec::new();
    }
    let region = page.crop(content, 0xff);
    let threshold = scantailor_imageproc::binarize::otsu_threshold_of(&region);
    let dark = |x: u32, y: u32| region.get(x, y) < threshold;
    let (w, h) = (region.width(), region.height());
    let at = |x: u32, y: u32| {
        V2::new(
            content.x as f64 + x as f64 + 0.5,
            content.y as f64 + y as f64 + 0.5,
        )
    };
    let mut out = Vec::new();
    for x in (0..w).step_by(2) {
        if let Some(y) = (0..h).find(|&y| dark(x, y)) {
            let y2 = (0..h).rev().find(|&y| dark(x, y)).unwrap_or(y);
            out.extend([at(x, y), at(x, y2)]);
        }
    }
    for y in (0..h).step_by(2) {
        if let Some(x) = (0..w).find(|&x| dark(x, y)) {
            let x2 = (0..w).rev().find(|&x| dark(x, y)).unwrap_or(x);
            out.extend([at(x, y), at(x2, y)]);
        }
    }
    out
}

/// The box of the ink points but for the outermost 0.1% on each side (specks).
fn ink_bounds(points: &[PointF]) -> Option<RectF> {
    if points.is_empty() {
        return None;
    }
    let pick = |f: fn(&PointF) -> f64| {
        let mut v: Vec<f64> = points.iter().map(f).collect();
        v.sort_by(f64::total_cmp);
        let k = v.len() / 1000;
        (v[k], v[v.len() - 1 - k])
    };
    let (l, r) = pick(|p| p.x);
    let (t, b) = pick(|p| p.y);
    Some(RectF::new(l, t, r - l, b - t))
}

#[cfg(test)]
mod tests {
    use super::*;
    use scantailor_imageproc::dewarp::model::Curve;

    /// The middle of the dark pixels of an image.
    fn dark_centroid(img: &GrayImage) -> (f64, f64) {
        let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
        for y in 0..img.height() {
            for x in 0..img.width() {
                let d = 255.0 - img.get(x, y) as f64;
                sx += d * (x as f64 + 0.5);
                sy += d * (y as f64 + 0.5);
                n += d;
            }
        }
        (sx / n, sy / n)
    }

    #[test]
    fn a_flat_model_changes_nothing() {
        // The model of the content of a page shifted into the output: the dewarped page is the
        // page, pixel for pixel.
        let mut src = GrayImage::filled(160, 170, 255);
        for y in 40..60 {
            for x in 50..90 {
                src.set(x, y, (x * 3 % 200) as u8);
            }
        }
        let model = DistortionModel::flat(&RectF::new(20.0, 10.0, 100.0, 140.0));
        let shift = Affine2::translate(-20.0, -10.0);
        let ink = outer_ink(&src, Rect::of_size(160, 170));
        let d = Dewarping::with_model(model.clone(), 2.0, &shift, (120, 150), &ink).unwrap();
        let warped = scantailor_imageproc::transform::warp_gray(
            &src,
            &shift.inverse().unwrap(),
            120,
            150,
            0xff,
        );
        assert_eq!(d.gray(&src, 120, 150).unwrap(), warped);
        // Scaled up, the content stays where the affine warp puts it (only the sampling
        // differs: areas here, bilinear there).
        let orig_to_out = shift.then(&Affine2::scale(2.0, 2.0));
        let (w, h) = (200, 280);
        let d = Dewarping::with_model(model, 2.0, &orig_to_out, (w, h), &ink).unwrap();
        let out = d.gray(&src, w, h).unwrap();
        let warped = scantailor_imageproc::transform::warp_gray(
            &src,
            &orig_to_out.inverse().unwrap(),
            w,
            h,
            0xff,
        );
        let (a, b) = (dark_centroid(&out), dark_centroid(&warped));
        assert!(
            (a.0 - b.0).abs() < 0.05 && (a.1 - b.1).abs() < 0.05,
            "{a:?} {b:?}"
        );
        let p = d.map_point(PointF::new(100.0, 100.0));
        assert!(
            (p.x - 100.0).abs() < 1e-6 && (p.y - 100.0).abs() < 1e-6,
            "{p:?}"
        );
        assert_eq!(
            d.map_rect(Rect::new(10, 20, 100, 50), w, h),
            Rect::new(10, 20, 100, 50)
        );
    }

    #[test]
    fn a_curved_model_straightens_its_curves() {
        // Top and bottom curves sagging by 20 pixels in the middle: points of the top curve all
        // go to one height.
        let sag = |x: f64| 20.0 * (1.0 - ((x - 150.0) / 100.0).powi(2));
        let curve = |y0: f64| {
            Curve::new(
                (0..=20)
                    .map(|i| {
                        let x = 50.0 + i as f64 * 10.0;
                        V2::new(x, y0 + sag(x))
                    })
                    .collect(),
            )
        };
        let model = DistortionModel::new(curve(50.0), curve(250.0));
        let d = Dewarping::with_model(model, 2.0, &Affine2::IDENTITY, (300, 320), &[]).unwrap();
        let ys: Vec<f64> = (0..=10)
            .map(|i| {
                let x = 60.0 + i as f64 * 18.0;
                d.map_point(PointF::new(x, 50.0 + sag(x))).y
            })
            .collect();
        let spread = ys.iter().cloned().fold(f64::MIN, f64::max)
            - ys.iter().cloned().fold(f64::MAX, f64::min);
        assert!(spread < 0.5, "{ys:?}");
    }

    /// What is pointed at on a dewarped page is found in the original, and goes back there.
    #[test]
    fn points_of_the_dewarped_page_go_to_the_original_and_back() {
        // Unlike curves, on a page seen at an angle, its letters evened out and turned
        // afterwards.
        let curve = |y0: f64, sag: f64, slope: f64| {
            let point = |i: i32| {
                let x = 40.0 + i as f64 * 11.0;
                let off = (x - 150.0) / 110.0;
                V2::new(x, y0 + sag * (1.0 - off * off) + slope * off)
            };
            Curve::new((0..=20).map(point).collect())
        };
        let model = DistortionModel::new(curve(60.0, 25.0, 6.0), curve(270.0, -8.0, -4.0));
        let (w, h) = (600, 660);
        let orig_to_out = Affine2::scale(2.0, 2.0);
        let mut d = Dewarping::with_model(model, 2.0, &orig_to_out, (w, h), &[]).unwrap();
        let even = width::WidthCorrection::new(vec![0.0, 0.2, 0.55, 0.8, 1.0]);
        d.dewarper.set_width_correction(even);
        d.rotation = 1.5;
        let mut moved = 0.0f64;
        for y in (0..=h).step_by(20) {
            for x in (0..=w).step_by(20) {
                let p = PointF::new(x as f64, y as f64);
                let o = d.output_to_original(p).expect("a point of the original");
                let q = d.original_to_output(o).expect("a point of the output");
                assert!(
                    (q.x - p.x).hypot(q.y - p.y) < 1e-6,
                    "{p:?} -> {o:?} -> {q:?}"
                );
                let flat = orig_to_out.map(o);
                moved = moved.max((flat.x - p.x).hypot(flat.y - p.y));
                assert_eq!(d.map_point(flat), q);
            }
        }
        assert!(moved > 20.0, "{moved}");
        // As the page is rendered: a mark is where its middle goes.
        let mut src = GrayImage::filled(300, 330, 255);
        for y in 146..154 {
            for x in 124..132 {
                src.set(x, y, 0);
            }
        }
        let seen = dark_centroid(&d.gray(&src, w, h).unwrap());
        let p = d.original_to_output(PointF::new(128.0, 150.0)).unwrap();
        assert!((seen.0 - p.x).hypot(seen.1 - p.y) < 1.0, "{seen:?} {p:?}");
    }

    #[test]
    fn the_ink_keeps_its_top_and_stays_on_the_page() {
        // Curves that rise by 30 pixels to the right on a page without margins, and a heading
        // at the top left, above the top curve: lines are straightened at their highest point,
        // and the heading would leave the page.
        let rise = |x: f64| -30.0 * ((x - 10.0) / 280.0).powi(3);
        let line = |y0: f64| -> Vec<V2> {
            (0..=28)
                .map(|i| {
                    let x = 10.0 + i as f64 * 10.0;
                    V2::new(x, y0 + rise(x) * (1.0 - y0 / 2000.0))
                })
                .collect()
        };
        let model = DistortionModel::new(Curve::new(line(40.0)), Curve::new(line(280.0)));
        let mut ink: Vec<V2> = (0..10)
            .map(|i| V2::new(10.0 + i as f64 * 8.0, 2.0))
            .collect();
        for y in [40.0, 160.0, 280.0] {
            ink.extend(line(y));
        }
        let page = (300, 320);
        let mapped = |d: &Dewarping| -> Vec<PointF> {
            ink.iter().map(|&p| d.map_point(PointF::from(p))).collect()
        };
        let free =
            Dewarping::with_model(model.clone(), 2.0, &Affine2::IDENTITY, page, &[]).unwrap();
        let heading = mapped(&free)[0];
        assert!(heading.y < -10.0, "{heading:?}");
        let kept = Dewarping::with_model(model, 2.0, &Affine2::IDENTITY, page, &ink).unwrap();
        let pts = mapped(&kept);
        let top = pts.iter().map(|p| p.y).fold(f64::MAX, f64::min);
        let bottom = pts.iter().map(|p| p.y).fold(f64::MIN, f64::max);
        assert!((top - 2.0).abs() < 0.5 && bottom < 320.0, "{top} {bottom}");
        // On a page too short for it, all of the ink is made smaller.
        let short = Dewarping::with_model(
            DistortionModel::new(Curve::new(line(40.0)), Curve::new(line(280.0))),
            2.0,
            &Affine2::IDENTITY,
            (300, 250),
            &ink,
        )
        .unwrap();
        let ys: Vec<f64> = mapped(&short).iter().map(|p| p.y).collect();
        let (t, b) = (
            ys.iter().cloned().fold(f64::MAX, f64::min),
            ys.iter().cloned().fold(f64::MIN, f64::max),
        );
        assert!(t >= -0.5 && b <= 250.5 && b - t > 240.0, "{t} {b}");
        // The lines are still straight.
        let first: Vec<f64> = pts[10..39].iter().map(|p| p.y).collect();
        let spread = first.iter().cloned().fold(f64::MIN, f64::max)
            - first.iter().cloned().fold(f64::MAX, f64::min);
        assert!(spread < 0.5, "{first:?}");
    }

    /// A page of 1200 x 1600 pixels at 300 DPI with lines of "words", turned by `deg` about its
    /// middle, on white.
    fn text_page(deg: f64) -> SourceImage {
        let (w, h) = (1200u32, 1600u32);
        let mut flat = GrayImage::filled(w, h, 0xff);
        for row in (200..1400).step_by(50) {
            let mut x = 150;
            while x < 1050 {
                let len = 30 + (x * 7 + row) % 50;
                for y in row..row + 14 {
                    for dx in 0..len.min(1050 - x) {
                        flat.set(x + dx, y, 0);
                    }
                }
                x += len + 18;
            }
        }
        let turn = Affine2::rotate_deg_around(deg, PointF::new(600.0, 800.0));
        let gray =
            scantailor_imageproc::transform::warp_gray(&flat, &turn.inverse().unwrap(), w, h, 0xff);
        SourceImage {
            path: Default::default(),
            page: None,
            gray,
            color: None,
            dpi_from_file: None,
            ignored_file_dpi: None,
        }
    }

    fn skew_of(img: &GrayImage) -> f64 {
        let bw = BinaryImage::from_gray(img, otsu_threshold_of(img));
        SkewFinder::default().find_skew(&bw).angle
    }

    fn manual(curves: DewarpCurves) -> DewarpJob {
        DewarpJob {
            mode: DewarpMode::Manual,
            depth_perception: 2.0,
            spine_left: false,
            curves: Some(curves),
            even_widths: false,
        }
    }

    #[test]
    fn a_page_dewarped_by_hand_is_deskewed_again() {
        // Straight lines of text, and curves set by hand along the edges of the content box,
        // turned 2 degrees from the lines: the dewarping turns the text, the post deskew turns
        // it back.
        let src = text_page(0.0);
        let turn = Affine2::rotate_deg_around(2.0, PointF::new(600.0, 800.0));
        let pt = |x: f64, y: f64| {
            let p = turn.map(PointF::new(x, y));
            [p.x, p.y]
        };
        let curves = DewarpCurves {
            top: vec![pt(150.0, 200.0), pt(600.0, 200.0), pt(1050.0, 200.0)],
            bottom: vec![pt(150.0, 1400.0), pt(600.0, 1400.0), pt(1050.0, 1400.0)],
        };
        let accel = Accelerator::cpu();
        let content = Rect::new(150, 200, 900, 1200);
        let job = manual(curves.clone());
        let size = (1200, 1600);
        let d = Dewarping::find(
            &accel,
            &src,
            &job,
            &Affine2::IDENTITY,
            size,
            (300, 300),
            content,
        )
        .unwrap();
        assert!((d.rotation.abs() - 2.0).abs() < 0.3, "{}", d.rotation);
        let out = d.gray(&src.gray, size.0, size.1).unwrap();
        assert!(skew_of(&out).abs() < 0.2, "{}", skew_of(&out));
        // Without it, the text stays turned.
        let model = curves.model().unwrap();
        let plain = Dewarping::with_model(model, 2.0, &Affine2::IDENTITY, size, &[]).unwrap();
        let turned = plain.gray(&src.gray, size.0, size.1).unwrap();
        assert!(
            (skew_of(&turned).abs() - 2.0).abs() < 0.3,
            "{}",
            skew_of(&turned)
        );
        // Points go where the page turned takes them.
        let p = d.map_point(PointF::new(600.0, 800.0));
        assert!(p.x.is_finite() && p.y.is_finite());
    }

    #[test]
    fn curves_of_a_page_round_trip_through_their_points() {
        let model = DistortionModel::flat(&RectF::new(10.0, 20.0, 300.0, 400.0));
        let curves = DewarpCurves::of_model(&model);
        assert_eq!(curves.top.len(), CONTROL_POINTS);
        assert_eq!(curves.top[2], [160.0, 20.0]);
        let back = curves.model().unwrap();
        assert_eq!(back.top.polyline[0], V2::new(10.0, 20.0));
        assert_eq!(*back.bottom.polyline.last().unwrap(), V2::new(310.0, 420.0));
        // Curves that cross make none.
        let mut crossed = curves.clone();
        crossed.bottom[2] = [160.0, -100.0];
        assert!(crossed.model().is_none());
    }

    #[test]
    fn the_marginal_mode_finds_the_paper() {
        // The text page on a black bed, its paper from 60 to 1140 across and 100 to 1500 down.
        let mut src = text_page(0.0);
        for y in 0..1600 {
            for x in 0..1200 {
                if !(60..1140).contains(&x) || !(100..1500).contains(&y) {
                    src.gray.set(x, y, 0);
                }
            }
        }
        let job = DewarpJob {
            mode: DewarpMode::Marginal,
            ..manual(DewarpCurves {
                top: Vec::new(),
                bottom: Vec::new(),
            })
        };
        let job = DewarpJob {
            curves: None,
            ..job
        };
        let accel = Accelerator::cpu();
        let content = Rect::new(150, 200, 900, 1200);
        let d = Dewarping::find(
            &accel,
            &src,
            &job,
            &Affine2::IDENTITY,
            (1200, 1600),
            (300, 300),
            content,
        )
        .unwrap();
        let top = &d.model.top.polyline;
        assert!((top[0].y - 100.0).abs() <= 1.0, "{:?}", top[0]);
        let bottom = &d.model.bottom.polyline;
        assert!(
            (bottom.last().unwrap().y - 1499.0).abs() <= 1.0,
            "{bottom:?}"
        );
        // The text, straight, stays straight.
        let out = d.gray(&src.gray, 1200, 1600).unwrap();
        assert!(skew_of(&out).abs() < 0.2);
    }
}

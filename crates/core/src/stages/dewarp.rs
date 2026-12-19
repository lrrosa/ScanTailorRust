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

use scantailor_imageproc::dewarp::geom::V2;
use scantailor_imageproc::dewarp::model::DistortionModel;
use scantailor_imageproc::dewarp::raster::{dewarp_gray, dewarp_rgb, source_to_output};
use scantailor_imageproc::dewarp::surface::CylindricalSurfaceDewarper;
use scantailor_imageproc::dewarp::{self, Method};
use scantailor_imageproc::{Affine2, GrayImage, PointF, Rect, RectF, RgbImage};

use crate::accel::Accelerator;
use crate::io::SourceImage;
use crate::params::DewarpMode;

/// What dewarps a page: its settings in the render job.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DewarpJob {
    pub mode: DewarpMode,
    pub depth_perception: f64,
}

/// The resolution the lines of text are traced at.
const TRACING_DPI: f64 = 200.0;

/// The model of a page and how its output is rendered through it.
pub struct Dewarping {
    /// The model, in original image pixels.
    pub model: DistortionModel,
    dewarper: CylindricalSurfaceDewarper,
    /// Where the dewarped page goes in the output.
    domain: RectF,
    /// Output pixels of the page without dewarping -> original image pixels.
    out_to_orig: Affine2,
}

impl Dewarping {
    /// The dewarping of a page of `w` x `h` output pixels at `dpi`, whose content box is
    /// `content`; `orig_to_out` maps original image pixels to output ones. `None` when the page
    /// has no model, and is left as it is.
    #[allow(clippy::too_many_arguments)]
    pub fn find(
        accel: &Accelerator,
        src: &SourceImage,
        job: DewarpJob,
        orig_to_out: &Affine2,
        (w, h): (u32, u32),
        dpi: (u32, u32),
        content: Rect,
    ) -> Option<Dewarping> {
        let method = match job.mode {
            DewarpMode::Off => return None,
            DewarpMode::Auto => Method::Auto,
            DewarpMode::Trapezoid => Method::Trapezoid,
        };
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
        let Some(model) = dewarp::find_model(&page, content, method) else {
            log::debug!("dewarping: no model found, the page is left as it is");
            return None;
        };
        log::debug!(
            "dewarping: a model of {} and {} points, the top curve from {:?} to {:?} (200 DPI)",
            model.top.polyline.len(),
            model.bottom.polyline.len(),
            model.top.polyline[0],
            model.top.polyline.last().unwrap()
        );
        let to_orig = |p: V2| V2::from(trace_to_orig.map(p.into()));
        let model = DistortionModel::new(model.top.mapped(to_orig), model.bottom.mapped(to_orig));
        let ink: Vec<V2> = outer_ink(&page, content).into_iter().map(to_orig).collect();
        Self::with_model(model, job.depth_perception, orig_to_out, (w, h), &ink)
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
        dewarp_gray(src, w, h, &self.dewarper, &self.domain, 0xff).ok()
    }

    /// The color page, `w` x `h`, from the original's colors; `None` if the model fails there.
    pub fn rgb(&self, src: &RgbImage, w: u32, h: u32) -> Option<RgbImage> {
        dewarp_rgb(src, w, h, &self.dewarper, &self.domain, [0xff; 3]).ok()
    }

    /// Where a point of the page without dewarping (output pixels) goes in the dewarped one;
    /// `None` where the model fails.
    fn try_map(&self, p: PointF) -> Option<PointF> {
        let orig = V2::from(self.out_to_orig.map(p));
        source_to_output(&self.dewarper, &self.domain, orig)
            .ok()
            .filter(|q| q.is_finite())
            .map(PointF::from)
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
}

//! `CylindricalSurfaceDewarper`: the page as a part of a cylinder, between two curves, the
//! directrices (the top and the bottom curves of the distortion model).
//!
//! Coordinates: `img` are those of the warped image; `pln` those of the plane of the four ends
//! of the curves, which go to (0, 0), (1, 0) (the top curve) and (0, 1), (1, 1) (the bottom
//! one), linked to `img` by a homography; `crv` are the dewarped coordinates, from 0 to 1 both
//! ways: `crv` x follows the arc length of the cylinder, `crv` y each generatrix (the straight
//! line of the cylinder at that x) by a one-dimensional homography of its own.

use super::geom::{
    ArcLengthMapper, Homography1, Homography2, Line, LineProjector, PolylineIntersector,
    SegmentHint, Unsolvable, V2,
};
use super::width::WidthCorrection;

/// What consecutive mappings remember, to search less.
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    hint1: SegmentHint,
    hint2: SegmentHint,
    arc_hint: SegmentHint,
}

/// A straight line of the cylinder: where it is in the image, and how its `crv` y (0 at the
/// top curve, 1 at the bottom one) maps to a position along it.
#[derive(Clone, Copy, Debug)]
pub struct Generatrix {
    pub img_line: Line,
    pub pln2img: Homography1,
}

impl Generatrix {
    pub fn point_at(&self, crv_y: f64) -> V2 {
        self.img_line.point_at(self.pln2img.map(crv_y))
    }
}

#[derive(Clone, Debug)]
pub struct CylindricalSurfaceDewarper {
    pln2img: Homography2,
    img2pln: Homography2,
    depth_perception: f64,
    pln_straight_line_y: f64,
    directrix_arc_length: f64,
    arc_length_mapper: ArcLengthMapper,
    intersector1: PolylineIntersector,
    intersector2: PolylineIntersector,
    /// Moves the dewarped x positions, to even out the widths of the letters.
    width_correction: Option<WidthCorrection>,
}

impl CylindricalSurfaceDewarper {
    /// `depth_perception`: the distance from the camera to the plane of the two outer
    /// generatrices, in unknown units; values from 1 to 3 do (2 by default). Fails for
    /// directrices of fewer than 2 points or whose ends make no quadrilateral.
    pub fn new(
        directrix1: &[V2],
        directrix2: &[V2],
        depth_perception: f64,
    ) -> Result<Self, Unsolvable> {
        let (Some(intersector1), Some(intersector2)) = (
            PolylineIntersector::new(directrix1),
            PolylineIntersector::new(directrix2),
        ) else {
            return Err(Unsolvable);
        };
        let pln2img = Homography2::from_four_points(&[
            (V2::new(0.0, 0.0), directrix1[0]),
            (V2::new(1.0, 0.0), *directrix1.last().unwrap()),
            (V2::new(0.0, 1.0), directrix2[0]),
            (V2::new(1.0, 1.0), *directrix2.last().unwrap()),
        ])?;
        let img2pln = pln2img.inverse()?;
        let pln_straight_line_y = straight_line_y(directrix1, directrix2, &pln2img, &img2pln);
        let mut d = Self {
            pln2img,
            img2pln,
            depth_perception,
            pln_straight_line_y,
            directrix_arc_length: 1.0,
            arc_length_mapper: ArcLengthMapper::default(),
            intersector1,
            intersector2,
            width_correction: None,
        };
        d.init_arc_length_mapper(directrix1, directrix2);
        Ok(d)
    }

    /// Corrects the dewarped x positions by `correction` (none by default).
    pub fn set_width_correction(&mut self, correction: Option<WidthCorrection>) {
        self.width_correction = correction;
    }

    /// The arc length of a directrix, its chord being 1.
    pub fn directrix_arc_length(&self) -> f64 {
        self.directrix_arc_length
    }

    /// The projections on the generatrix at `pln_x` of where it crosses the directrices and
    /// the line that stays straight, and the generatrix.
    fn generatrix_projections(&self, pln_x: f64, state: &mut State) -> (Line, [f64; 3]) {
        let img_top = self.pln2img.map(V2::new(pln_x, 0.0));
        let img_bottom = self.pln2img.map(V2::new(pln_x, 1.0));
        let generatrix = Line::new(img_top, img_bottom);
        let projector = LineProjector::new(&generatrix);
        let d1 = self.intersector1.intersect(&generatrix, &mut state.hint1);
        let d2 = self.intersector2.intersect(&generatrix, &mut state.hint2);
        let straight = self.pln2img.map(V2::new(pln_x, self.pln_straight_line_y));
        (
            generatrix,
            [
                projector.projection_scalar(d1),
                projector.projection_scalar(d2),
                projector.projection_scalar(straight),
            ],
        )
    }

    /// The y of the straight line in the three-point homography, or the middle when it lies too
    /// near a directrix.
    fn straight_pair(&self, p1: f64, p2: f64, straight: f64) -> (f64, f64) {
        let y = self.pln_straight_line_y;
        if y.abs() < 0.05 || (y - 1.0).abs() < 0.05 {
            (0.5, 0.5 * (p1 + p2))
        } else {
            (y, straight)
        }
    }

    /// The generatrix at the dewarped x `crv_x`.
    pub fn map_generatrix(&self, crv_x: f64, state: &mut State) -> Result<Generatrix, Unsolvable> {
        let crv_x = self
            .width_correction
            .as_ref()
            .map_or(crv_x, |c| c.unmap(crv_x));
        let pln_x = self
            .arc_length_mapper
            .arc_len_to_x(crv_x, &mut state.arc_hint);
        let (img_line, [p1, p2, straight]) = self.generatrix_projections(pln_x, state);
        let (sy, sp) = self.straight_pair(p1, p2, straight);
        let pln2img = Homography1::from_three_points(&[(0.0, p1), (1.0, p2), (sy, sp)])?;
        Ok(Generatrix { img_line, pln2img })
    }

    /// From warped image coordinates to dewarped ones (0 to 1 between the curves).
    pub fn map_to_dewarped_space(&self, img_pt: V2) -> Result<V2, Unsolvable> {
        let mut state = State::default();
        let pln_x = self.img2pln.map(img_pt).x;
        let crv_x = self
            .arc_length_mapper
            .x_to_arc_len(pln_x, &mut state.arc_hint);
        let (img_line, [p1, p2, straight]) = self.generatrix_projections(pln_x, &mut state);
        let (sy, sp) = self.straight_pair(p1, p2, straight);
        let h = Homography1::from_three_points(&[(p1, 0.0), (p2, 1.0), (sp, sy)])?;
        let proj = LineProjector::new(&img_line).projection_scalar(img_pt);
        let crv_x = self
            .width_correction
            .as_ref()
            .map_or(crv_x, |c| c.map(crv_x));
        Ok(V2::new(crv_x, h.map(proj)))
    }

    /// From dewarped coordinates to warped image ones.
    pub fn map_to_warped_space(&self, crv_pt: V2) -> Result<V2, Unsolvable> {
        let mut state = State::default();
        Ok(self
            .map_generatrix(crv_pt.x, &mut state)?
            .point_at(crv_pt.y))
    }

    fn init_arc_length_mapper(&mut self, directrix1: &[V2], directrix2: &[V2]) {
        let mut prev_pln_x = f64::MIN;
        for (img1, img2, pln_x) in
            CoupledPolylines::new(directrix1, directrix2, &self.pln2img, &self.img2pln)
        {
            if pln_x <= prev_pln_x {
                // An S-like surface, which is not supported: such points are skipped.
                continue;
            }
            let projector = LineProjector::new(&Line::new(img1, img2));
            let y1 = projector.projection_scalar(self.pln2img.map(V2::new(pln_x, 0.0)));
            let y2 = projector.projection_scalar(self.pln2img.map(V2::new(pln_x, 1.0)));
            let elevation = (self.depth_perception * (1.0 - (y2 - y1))).clamp(-0.5, 0.5);
            self.arc_length_mapper.add_sample(pln_x, elevation);
            prev_pln_x = pln_x;
        }
        self.directrix_arc_length = self.arc_length_mapper.total_arc_length();
        self.arc_length_mapper.normalize_range(1.0);
    }
}

/// `calcPlnStraightLineY()`: the level between the curves where a line of the page stays
/// straight. In plane coordinates the straight top line is y = 0 and the bottom one y = 1; at a
/// place along them the curves are off these lines by `off1` and `off2`, which changes evenly in
/// between, so it is zero at `off1 / (off1 - off2)`. All places give the y that fits them best
/// (least squares). Two straight curves, or two bent alike, give the middle.
fn straight_line_y(d1: &[V2], d2: &[V2], pln2img: &Homography2, img2pln: &Homography2) -> f64 {
    let mut off_by_difference = 0.0;
    let mut squared_difference = 0.0;
    for (p1, p2, _) in CoupledPolylines::new(d1, d2, pln2img, img2pln) {
        let off1 = img2pln.map(p1).y;
        let off2 = img2pln.map(p2).y - 1.0;
        let difference = off1 - off2;
        off_by_difference += off1 * difference;
        squared_difference += difference * difference;
    }
    if !(squared_difference >= 1e-9) {
        0.5
    } else {
        off_by_difference / squared_difference
    }
}

/// `CoupledPolylinesIterator`: walks both directrices at once, from left to right in plane
/// coordinates, giving at each vertex of either the point of each curve on the generatrix there
/// and its plane x.
struct CoupledPolylines<'a> {
    seq1: &'a [V2],
    seq2: &'a [V2],
    i1: usize,
    i2: usize,
    pln2img: &'a Homography2,
    img2pln: &'a Homography2,
    prev1: V2,
    prev2: V2,
    next1: V2,
    next2: V2,
    next_pln_x1: f64,
    next_pln_x2: f64,
}

impl<'a> CoupledPolylines<'a> {
    fn new(
        seq1: &'a [V2],
        seq2: &'a [V2],
        pln2img: &'a Homography2,
        img2pln: &'a Homography2,
    ) -> Self {
        Self {
            seq1,
            seq2,
            i1: 0,
            i2: 0,
            pln2img,
            img2pln,
            prev1: seq1[0],
            prev2: seq2[0],
            next1: seq1[0],
            next2: seq2[0],
            next_pln_x1: 0.0,
            next_pln_x2: 0.0,
        }
    }

    fn advance1(&mut self) {
        self.i1 += 1;
        if self.i1 == self.seq1.len() {
            return;
        }
        self.prev1 = self.next1;
        self.next1 = self.seq1[self.i1];
        self.next_pln_x1 = self.img2pln.map(self.next1).x;
    }

    fn advance2(&mut self) {
        self.i2 += 1;
        if self.i2 == self.seq2.len() {
            return;
        }
        self.prev2 = self.next2;
        self.next2 = self.seq2[self.i2];
        self.next_pln_x2 = self.img2pln.map(self.next2).x;
    }
}

impl Iterator for CoupledPolylines<'_> {
    type Item = (V2, V2, f64);

    fn next(&mut self) -> Option<Self::Item> {
        if self.next_pln_x1 < self.next_pln_x2 && self.i1 < self.seq1.len() {
            let pln1 = self.img2pln.map(self.next1);
            let img1 = self.next1;
            let imgx = self.pln2img.map(V2::new(pln1.x, pln1.y + 1.0));
            let img2 = Line::new(img1, imgx)
                .intersection(&Line::new(self.next2, self.prev2))
                .unwrap_or(self.next2);
            self.advance1();
            if self.i2 < self.seq2.len() && (self.next2 - img2).squared_norm() < 1.0 {
                self.advance2();
            }
            Some((img1, img2, pln1.x))
        } else if self.i2 < self.seq2.len() {
            let pln2 = self.img2pln.map(self.next2);
            let img2 = self.next2;
            let imgx = self.pln2img.map(V2::new(pln2.x, pln2.y + 1.0));
            let img1 = Line::new(img2, imgx)
                .intersection(&Line::new(self.next1, self.prev1))
                .unwrap_or(self.next1);
            self.advance2();
            if self.i1 < self.seq1.len() && (self.next1 - img1).squared_norm() < 1.0 {
                self.advance1();
            }
            Some((img1, img2, pln2.x))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arc(y0: f64, bend: f64, x0: f64, x1: f64, n: usize) -> Vec<V2> {
        (0..=n)
            .map(|i| {
                let t = i as f64 / n as f64;
                V2::new(x0 + (x1 - x0) * t, y0 + bend * 4.0 * t * (1.0 - t))
            })
            .collect()
    }

    #[test]
    fn a_flat_rectangle_maps_linearly() {
        let top = [V2::new(100.0, 50.0), V2::new(500.0, 50.0)];
        let bottom = [V2::new(100.0, 850.0), V2::new(500.0, 850.0)];
        let d = CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).unwrap();
        assert!((d.directrix_arc_length() - 1.0).abs() < 1e-9);
        for (cx, cy) in [(0.0, 0.0), (0.25, 0.5), (1.0, 1.0), (0.7, 0.1)] {
            let p = d.map_to_warped_space(V2::new(cx, cy)).unwrap();
            assert!(
                (p - V2::new(100.0 + 400.0 * cx, 50.0 + 800.0 * cy)).norm() < 1e-6,
                "{p:?}"
            );
            let back = d.map_to_dewarped_space(p).unwrap();
            assert!((back - V2::new(cx, cy)).norm() < 1e-9, "{back:?}");
        }
    }

    #[test]
    fn a_curved_page_maps_both_ways() {
        let top = arc(100.0, 40.0, 100.0, 900.0, 40);
        let bottom = arc(1300.0, 25.0, 120.0, 880.0, 40);
        let d = CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).unwrap();
        assert!(d.directrix_arc_length() > 1.0);
        // The ends of the curves are the corners of the dewarped page.
        let corner = d.map_to_warped_space(V2::new(0.0, 0.0)).unwrap();
        assert!((corner - top[0]).norm() < 1e-6);
        let corner = d.map_to_warped_space(V2::new(1.0, 1.0)).unwrap();
        assert!((corner - bottom[40]).norm() < 1e-6);
        // The middle of the top curve is on the top of the dewarped page.
        let mid = d.map_to_dewarped_space(top[20]).unwrap();
        assert!(mid.y.abs() < 1e-3 && (mid.x - 0.5).abs() < 0.05, "{mid:?}");
        for (cx, cy) in [(0.1, 0.2), (0.5, 0.5), (0.9, 0.95)] {
            let p = d.map_to_warped_space(V2::new(cx, cy)).unwrap();
            let back = d.map_to_dewarped_space(p).unwrap();
            assert!(
                (back - V2::new(cx, cy)).norm() < 1e-6,
                "{cx} {cy}: {back:?}"
            );
        }
    }

    #[test]
    fn degenerate_curves_are_refused() {
        let top = [V2::new(0.0, 0.0)];
        let bottom = [V2::new(0.0, 10.0), V2::new(10.0, 10.0)];
        assert!(CylindricalSurfaceDewarper::new(&top, &bottom, 2.0).is_err());
        let line = [V2::new(0.0, 0.0), V2::new(10.0, 0.0)];
        assert!(CylindricalSurfaceDewarper::new(&line, &line, 2.0).is_err());
    }
}

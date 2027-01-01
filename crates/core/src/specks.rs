//! The small marks that stand alone on the pages in black and white
//! ([`scantailor_imageproc::lone`]), with a picture of each, for a person or an agent to tell
//! the dirt from the ink. Nothing is erased here: fill zones do that.

use anyhow::Result;
use rayon::prelude::*;
use scantailor_imageproc::lone::{LoneMark, MAX_MARK_MM, lone_marks};
use scantailor_imageproc::scale::scale_to_gray;
use scantailor_imageproc::{BinaryImage, GrayImage, PointF, Rect, RectF, RgbImage};

use crate::accel::Accelerator;
use crate::geometry::MM_PER_INCH;
use crate::io;
use crate::params::ColorMode;
use crate::preview::{blit, draw_polygon, draw_text, fill, gray_to_rgb};
use crate::project::{OutputFiles, OutputStatus, PageId, PagePlan, Project};

pub use scantailor_imageproc::lone::{Doubt, MAX_GAP_MM};

/// What the smallest mark looked for may be, the longer side in millimeters.
pub const SIZES_MM: std::ops::RangeInclusive<f64> = 0.2..=MAX_MARK_MM;
/// From this size on a mark is as large as a period: it shows.
pub const DEFAULT_SIZE_MM: f64 = 0.6;

/// What the picture of a mark shows, millimeters, and its resolution: the lines of text above and
/// below are in it, which tell a dot of theirs from dirt.
const CROP_MM: (f64, f64) = (18.0, 12.0);
const CROP_PX_PER_MM: f64 = 8.0;
/// What is outside the page in a picture.
const OUTSIDE: u8 = 200;

/// The marks looked for.
#[derive(Clone, Copy, Debug)]
pub struct Wanted {
    /// The smallest, one of [`SIZES_MM`].
    pub min_mm: f64,
    /// Those that may be ink too ([`LoneMark::doubt`]).
    pub doubtful: bool,
    /// The most of a page: the largest.
    pub most: usize,
}

/// The marks of a page.
#[derive(Clone, Debug)]
pub struct PageMarks {
    pub page: PageId,
    /// The size of the page as it is written, pixels, and its pixels a millimeter.
    pub size: (u32, u32),
    pub px_per_mm: (f64, f64),
    /// From top to bottom.
    pub marks: Vec<PageMark>,
    /// How many more there are than [`Wanted::most`].
    pub more: usize,
    /// How many that may be ink are not in `marks`.
    pub doubtful: usize,
}

#[derive(Clone, Debug)]
pub struct PageMark {
    pub mark: LoneMark,
    /// The page around it, and where it is there.
    pub picture: GrayImage,
    pub place: RectF,
}

/// The marks of the pages `plans`, looked at all at once; `None` for a page in color or gray.
/// A page whose file is up to date is read from it, which is faster than making it again.
pub fn find(
    project: &Project,
    accel: &Accelerator,
    plans: &[PagePlan],
    wanted: Wanted,
) -> Vec<Result<Option<PageMarks>>> {
    let files = project.output_files();
    plans
        .par_iter()
        .map(|plan| page_marks(project, accel, &files, plan, wanted))
        .collect()
}

fn page_marks(
    project: &Project,
    accel: &Accelerator,
    files: &OutputFiles,
    plan: &PagePlan,
    wanted: Wanted,
) -> Result<Option<PageMarks>> {
    let options = &project.options.output;
    let mode = project.page_overrides(plan.id).color_mode;
    if mode.unwrap_or(options.color_mode) == ColorMode::ColorGrayscale {
        return Ok(None);
    }
    let written = (files.status(plan) == OutputStatus::UpToDate)
        .then(|| io::load_image(&files.path(plan.id)).ok())
        .flatten()
        .map(|img| img.gray)
        .filter(|g| g.size() == (plan.output_size[0], plan.output_size[1]));
    let page = match written {
        Some(gray) => gray,
        None => {
            let src = project.images[plan.id.image].load()?;
            project.render_page(accel, &src, plan, None)?.to_gray()
        }
    };
    let dpi = (options.dpi.x as f64, options.dpi.y as f64);
    Ok(marks_of(plan.id, &page, dpi, wanted))
}

/// The marks of a page as it is written; `None` when it is in color or gray.
fn marks_of(id: PageId, page: &GrayImage, dpi: (f64, f64), wanted: Wanted) -> Option<PageMarks> {
    // A mixed page has gray only in its pictures, which are then large marks.
    let gray = page.data().iter().filter(|v| !matches!(v, 0 | 255)).count();
    if gray > page.data().len() / 2 {
        return None;
    }
    let ink = BinaryImage::from_gray(page, 255);
    let mut marks = lone_marks(&ink, dpi, wanted.min_mm);
    let found = marks.len();
    marks.retain(|m| wanted.doubtful || m.doubt.is_none());
    let doubtful = found - marks.len();
    let more = marks.len().saturating_sub(wanted.most);
    if more > 0 {
        marks.sort_by(|a, b| b.size_mm.total_cmp(&a.size_mm));
        marks.truncate(wanted.most);
        marks.sort_by_key(|m| (m.rect.y, m.rect.x));
    }
    let px_per_mm = (dpi.0 / MM_PER_INCH, dpi.1 / MM_PER_INCH);
    Some(PageMarks {
        page: id,
        size: page.size(),
        px_per_mm,
        marks: marks
            .into_iter()
            .map(|mark| picture_of(page, mark, px_per_mm))
            .collect(),
        more,
        doubtful,
    })
}

fn picture_of(page: &GrayImage, mark: LoneMark, px_per_mm: (f64, f64)) -> PageMark {
    let (w, h) = (CROP_MM.0 * px_per_mm.0, CROP_MM.1 * px_per_mm.1);
    let r = &mark.rect;
    let area = Rect::new(
        (r.x as f64 + (r.w as f64 - w) / 2.0).round() as i32,
        (r.y as f64 + (r.h as f64 - h) / 2.0).round() as i32,
        (w.round() as i32).max(1),
        (h.round() as i32).max(1),
    );
    let side = |mm: f64| (mm * CROP_PX_PER_MM) as u32;
    let picture = scale_to_gray(&page.crop(area, OUTSIDE), side(CROP_MM.0), side(CROP_MM.1));
    let (fx, fy) = (
        picture.width() as f64 / area.w as f64,
        picture.height() as f64 / area.h as f64,
    );
    PageMark {
        mark,
        picture,
        place: RectF::new(
            (r.x - area.x) as f64 * fx,
            (r.y - area.y) as f64 * fy,
            r.w as f64 * fx,
            r.h as f64 * fy,
        ),
    }
}

const AROUND_MARK: [u8; 3] = [230, 30, 30];
const MAY_BE_INK: [u8; 3] = [255, 190, 110];
/// The height of the number under each picture.
const LABEL: u32 = 20;
const GAP: u32 = 4;
const COLUMNS: u32 = 10;

/// The pictures of the marks of `pages` in one, with a red frame around each mark and its number
/// below, from 1 on, on orange for one that may be ink.
pub fn sheet(pages: &[PageMarks]) -> RgbImage {
    let marks: Vec<&PageMark> = pages.iter().flat_map(|p| &p.marks).collect();
    let n = marks.len() as u32;
    let columns = COLUMNS.min(n).max(1);
    let cell = marks.first().map_or((1, 1), |m| m.picture.size());
    let (cw, ch) = (cell.0 + GAP, cell.1 + LABEL + GAP);
    let (w, h) = (columns * cw + GAP, n.div_ceil(columns) * ch + GAP);
    let mut sheet = RgbImage::from_raw(w, h, vec![170; (w * h * 3) as usize]);
    for (i, m) in marks.iter().enumerate() {
        let (x, y) = (GAP + i as u32 % columns * cw, GAP + i as u32 / columns * ch);
        let mut picture = gray_to_rgb(&m.picture);
        let (r, e) = (&m.place, 4.0);
        let corners = [(-e, -e), (r.w + e, -e), (r.w + e, r.h + e), (-e, r.h + e)]
            .map(|(dx, dy)| PointF::new(r.x + dx, r.y + dy));
        draw_polygon(&mut picture, &corners, AROUND_MARK, 1);
        blit(&mut sheet, &picture, x, y);
        let doubt = m.mark.doubt.is_some();
        let background = if doubt { MAY_BE_INK } else { [255; 3] };
        fill(&mut sheet, x, y + cell.1, cell.0, LABEL, background);
        let label = (i + 1).to_string();
        let text_w = label.len() as u32 * 12 - 2;
        let at = x + cell.0.saturating_sub(text_w) / 2;
        draw_text(&mut sheet, &label, at, y + cell.1 + 3, 2, [0; 3]);
    }
    sheet
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stages::split::SubPage;
    use scantailor_imageproc::BWColor;

    const PAGE: PageId = PageId {
        image: 3,
        sub: SubPage::Single,
    };
    const WANTED: Wanted = Wanted {
        min_mm: DEFAULT_SIZE_MM,
        doubtful: false,
        most: 100,
    };

    /// A page of 300 DPI with a row of blots, each larger than the one before, and a dash.
    fn page() -> GrayImage {
        let mut bw = BinaryImage::new(1200, 900);
        for i in 0..5 {
            let side = 10 + 4 * i;
            bw.fill_rect(Rect::new(100 + 200 * i, 300, side, side), BWColor::Black);
        }
        bw.fill_rect(Rect::new(600, 700, 24, 5), BWColor::Black);
        bw.to_gray()
    }

    #[test]
    fn the_marks_of_a_page_come_with_their_pictures() {
        let dpi = (300.0, 300.0);
        let found = marks_of(PAGE, &page(), dpi, WANTED).unwrap();
        assert_eq!((found.marks.len(), found.more, found.doubtful), (5, 0, 1));
        for m in &found.marks {
            assert_eq!(m.picture.size(), (144, 96));
            // In the middle of its picture, and black there.
            let (x, y) = (m.place.x + m.place.w / 2.0, m.place.y + m.place.h / 2.0);
            assert!((x - 72.0).abs() < 1.0 && (y - 48.0).abs() < 1.0, "{x} {y}");
            assert_eq!(m.picture.get(x as u32, y as u32), 0);
            assert_eq!(m.picture.get(72, 90), 255);
        }
        // The largest ones, still from left to right.
        let few = Wanted { most: 2, ..WANTED };
        let found = marks_of(PAGE, &page(), dpi, few).unwrap();
        let x: Vec<i32> = found.marks.iter().map(|m| m.mark.rect.x).collect();
        assert_eq!((x, found.more), (vec![700, 900], 3));
        let all = Wanted {
            doubtful: true,
            ..WANTED
        };
        let found = marks_of(PAGE, &page(), dpi, all).unwrap();
        assert_eq!((found.marks.len(), found.doubtful), (6, 0));
        assert_eq!(found.marks[5].mark.doubt, Some(Doubt::Line));
        let sheet = sheet(&[found.clone(), found]);
        assert_eq!((sheet.width(), sheet.height()), (10 * 148 + 4, 2 * 120 + 4));
    }

    /// The pictures of a mixed page are no marks, nor is what is in them.
    #[test]
    fn pictures_have_no_marks() {
        let mut gray = page();
        for y in 200..500 {
            for x in 50..620 {
                let v = gray.get(x, y);
                gray.set(x, y, v.min(180));
            }
        }
        let found = marks_of(PAGE, &gray, (300.0, 300.0), WANTED).unwrap();
        let x: Vec<i32> = found.marks.iter().map(|m| m.mark.rect.x).collect();
        assert_eq!(x, [700, 900]);
        let all_gray = GrayImage::from_raw(1200, 900, vec![180; 1200 * 900]);
        assert!(marks_of(PAGE, &all_gray, (300.0, 300.0), WANTED).is_none());
    }
}

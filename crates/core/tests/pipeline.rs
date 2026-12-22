//! End-to-end tests: synthetic scans through the whole pipeline.

use std::path::{Path, PathBuf};

use scantailor_core::io::{OutputImage, TiffCompression, load_image, save_image};
use scantailor_core::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("st-e2e-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_spread(dir: &Path, name: &str, dpi: u32, angle: f64, color: bool) -> PathBuf {
    let img = sample::spread(dpi, angle, color);
    let path = dir.join(name);
    let out = if color {
        OutputImage::Rgb(img)
    } else {
        OutputImage::Gray(img.to_gray())
    };
    let format = if name.ends_with(".png") {
        OutputFormat::Png
    } else {
        OutputFormat::Tiff
    };
    save_image(&out, &path, format, Dpi::square(dpi), TiffCompression::Lzw).unwrap();
    path
}

/// Text block size of a sample page, in pixels at `dpi`.
fn text_block(dpi: u32) -> (f64, f64) {
    let [l, t, r, _] = sample::LEFT_TEXT;
    // The last line starts at the last multiple of 0.17 in that fits, and is 0.09 in tall.
    let lines = ((sample::LEFT_TEXT[3] - 0.09 - t) / 0.17 + 1e-9).floor();
    ((r - l) * dpi as f64, (lines * 0.17 + 0.09) * dpi as f64)
}

fn check_spread(accel: &Accelerator, name: &str) {
    let tmp = TempDir::new(name);
    let input = write_spread(&tmp.0, "spread.png", 200, 1.5, false);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(200);
    options.page_layout.margins = Margins::uniform(5.0);
    let mut project = Project::new(&[input], &tmp.0.join("out"), options);
    let report = project.process(accel, None, false, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.outputs.len(), 2);

    let a = project.analysis(0).unwrap();
    assert!(
        matches!(a.split, SplitLayout::TwoPages { .. }),
        "{:?}",
        a.split
    );
    let (tw, th) = text_block(200);
    for p in &a.pages {
        assert!((p.rotation + 1.5).abs() < 0.2, "rotation {}", p.rotation);
        let c = p.content_box.expect("content");
        assert!(
            (c.w - tw).abs() < 6.0 && (c.h - th).abs() < 6.0,
            "content {c:?}, expected {tw}x{th}"
        );
    }
    if let SplitLayout::TwoPages { split } = a.split {
        let x = 0.5 * (split.top + split.bottom) * sample::SPREAD_SIZE.0;
        assert!((x - sample::GUTTER_X).abs() < 0.15, "split at {x} in");
    }

    // Matched layout: both pages have the same size, content + 5 mm margins.
    let (o0, o1) = (&report.outputs[0], &report.outputs[1]);
    assert_eq!((o0.width, o0.height), (o1.width, o1.height));
    let margin = 5.0 / 25.4 * 200.0;
    assert!(
        (o0.width as f64 - (tw + 2.0 * margin)).abs() < 8.0,
        "width {}",
        o0.width
    );
    for o in &report.outputs {
        assert_eq!(o.kind, "bilevel");
        let back = load_image(&o.output).unwrap();
        assert_eq!(back.dpi_from_file, Some(Dpi::square(200)));
        let black = back.gray.data().iter().filter(|&&v| v < 128).count() as f64;
        let frac = black / back.gray.data().len() as f64;
        assert!((0.15..0.6).contains(&frac), "black fraction {frac}");
        // The margins are white.
        let (w, h) = back.gray.size();
        let m = (margin * 0.8) as u32;
        for y in 0..h {
            for x in (0..m).chain(w - m..w) {
                assert_eq!(
                    back.gray.get(x, y),
                    255,
                    "margin pixel ({x}, {y}) of {}",
                    o.output.display()
                );
            }
        }
    }
}

#[test]
fn spread_on_cpu() {
    check_spread(&Accelerator::cpu(), "cpu");
}

#[test]
fn spread_on_gpu() {
    match Accelerator::new(AccelMode::Gpu) {
        Ok(accel) => {
            check_spread(&accel, "gpu");
            let s = accel.stats();
            assert!(s.gpu_ops > 0 && s.gpu_fallbacks == 0, "{s:?}");
        }
        Err(e) => eprintln!("no GPU, test skipped: {e}"),
    }
}

#[test]
fn color_output_and_overrides() {
    let tmp = TempDir::new("color");
    let input = write_spread(&tmp.0, "color.tif", 150, -2.0, true);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    options.output.color_mode = ColorMode::ColorGrayscale;
    options.output.white_margins = true;
    options.output.normalize_illumination = true;
    options.output.format = OutputFormat::Png;
    let mut project = Project::new(&[input], &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let right = PageId {
        image: 0,
        sub: SubPage::Right,
    };
    assert!((project.page_analysis(right).unwrap().rotation - 2.0).abs() < 0.2);

    // Manual rotation and content box for the right page.
    project
        .set_page_overrides(
            right,
            PageOverrides {
                rotation: Some(0.0),
                content_box: Some([10.0, 20.0, 300.0, 400.0]),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        project.images[0].analysis.is_none(),
        "overrides of the analysis must invalidate it"
    );
    let report = project.process(&accel, Some(&[right]), false, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.outputs.len(), 1);
    let p = project.page_analysis(right).unwrap();
    assert_eq!(p.rotation, 0.0);
    assert_eq!(
        p.content_box.map(|r| (r.x, r.y, r.w, r.h)),
        Some((10.0, 20.0, 300.0, 400.0))
    );
    let out = load_image(&report.outputs[0].output).unwrap();
    assert!(out.color.is_some(), "color page expected");

    // A new manual content box alone needs no new analysis: it is clipped to the page and
    // applied in place.
    let mut po = project.page_overrides(right);
    po.content_box = Some([5.0, 5.0, 100.0, 1e6]);
    project.set_page_overrides(right, po).unwrap();
    let p = project.page_analysis(right).expect("still analyzed");
    assert_eq!(
        p.content_box.map(|r| (r.x, r.y, r.w, r.h)),
        Some((5.0, 5.0, 100.0, p.page_size[1] - 5.0))
    );
    assert!(!p.content_detected);

    // The project survives a save/load round trip.
    let file = tmp.0.join("project.json");
    project.save(&file).unwrap();
    let loaded = Project::load(&file).unwrap();
    assert_eq!(loaded, project);
}

/// Settings of one page: a sheet of another size left out of the matched size, a page whose
/// whole is its content, and the illumination evened out on one page only, which turns its
/// cream paper white.
#[test]
fn settings_of_one_page() {
    let tmp = TempDir::new("onepage");
    let book = write_spread(&tmp.0, "a.png", 150, 0.0, true);
    // The same spread twice as large: a larger sheet in the book.
    let big = tmp.0.join("big.png");
    save_image(
        &OutputImage::Rgb(sample::spread(300, 0.0, true)),
        &big,
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::Lzw,
    )
    .unwrap();
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    options.output.color_mode = ColorMode::ColorGrayscale;
    let mut project = Project::new(&[book, big], &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let id = |image, sub| PageId { image, sub };
    let (left, right) = (id(0, SubPage::Left), id(0, SubPage::Right));
    let size = |p: &Project, page| p.plan_for(page).unwrap().size_mm;
    // With match_layout, every page gets the size of the large ones.
    let large = size(&project, id(1, SubPage::Left));
    assert_eq!(size(&project, left), large);

    // Left out of it, the large sheet keeps its size, and the others get theirs back.
    for sub in [SubPage::Left, SubPage::Right] {
        let mut po = project.page_overrides(id(1, sub));
        po.match_layout = Some(false);
        project.set_page_overrides(id(1, sub), po).unwrap();
    }
    assert_eq!(size(&project, id(1, SubPage::Left)), large);
    let small = size(&project, left);
    assert!(small[0] < 0.6 * large[0], "{small:?} {large:?}");
    assert_eq!(size(&project, right), small);

    // The whole page as content, applied without a new analysis.
    let mut po = project.page_overrides(right);
    po.full_page = true;
    project.set_page_overrides(right, po).unwrap();
    let p = project.page_analysis(right).expect("still analyzed");
    assert_eq!(
        p.content_box.map(|r| [r.x, r.y, r.w, r.h]),
        Some([0.0, 0.0, p.page_size[0], p.page_size[1]])
    );

    // The illumination of the left page only: its cream paper becomes white.
    let mut po = project.page_overrides(left);
    po.normalize_illumination = Some(true);
    project.set_page_overrides(left, po).unwrap();
    let paper_blue = |page: PageId| {
        let src = project.images[page.image].load().unwrap();
        let plan = project.plan_for(page).unwrap();
        let job = project.render_job(&plan, None).unwrap();
        let OutputImage::Rgb(rgb) = project.render_page(&accel, &src, &plan, None).unwrap() else {
            panic!("a color page expected")
        };
        let c = job.content.expect("content");
        let mut blue: Vec<u8> = Vec::new();
        for y in c.y..c.bottom() {
            for x in c.x..c.right() {
                let [r, g, b] = rgb.get(x as u32, y as u32);
                if r as u32 + g as u32 > 300 {
                    blue.push(b);
                }
            }
        }
        blue.sort_unstable();
        (
            job.normalize_illumination,
            job.white_margins,
            blue[blue.len() / 2],
        )
    };
    let (normalized, white, blue) = paper_blue(left);
    assert!(normalized && white);
    assert!(blue >= 245, "paper of the left page: blue {blue}");
    let (normalized, _, blue) = paper_blue(id(1, SubPage::Left));
    assert!(!normalized);
    assert!(blue < 225, "cream paper as scanned: blue {blue}");

    // Saved as version 4, and read back.
    let file = tmp.0.join("project.json");
    project.save(&file).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"version\": 4"), "{}", &text[..80]);
    assert_eq!(Project::load(&file).unwrap(), project);
}

/// A camera's 72 DPI is not taken as the resolution of the scan: the default is used, so the
/// page keeps its real size instead of becoming four times as large on each side.
#[test]
fn low_resolution_in_file_gives_the_default() {
    let tmp = TempDir::new("lowdpi");
    let path = tmp.0.join("camera.png");
    let img = sample::spread(150, 0.0, false);
    save_image(
        &OutputImage::Gray(img.to_gray()),
        &path,
        OutputFormat::Png,
        Dpi::square(72),
        TiffCompression::Lzw,
    )
    .unwrap();
    let mut options = ProcessingOptions {
        default_input_dpi: Dpi::square(150),
        ..Default::default()
    };
    options.output.dpi = Dpi::square(150);
    let mut project = Project::new(&[path], &tmp.0.join("out"), options);
    assert!(
        project
            .analyze(&Accelerator::cpu(), None, false, 1)
            .is_empty()
    );
    let a = project.analysis(0).unwrap();
    assert_eq!(a.dpi, Dpi::square(150));
    assert_eq!(a.dpi_source, scantailor_core::project::DpiSource::Default);
    // The spread is 11 inches wide: two pages of about 5.5 inches, not 23.
    for plan in project.plan() {
        assert!(plan.size_mm[0] < 6.0 * 25.4, "{:?}", plan.size_mm);
    }
}

#[test]
fn blank_page_gets_the_size_of_the_others() {
    let tmp = TempDir::new("blank");
    let text = write_spread(&tmp.0, "a.png", 150, 0.0, false);
    let blank = tmp.0.join("b.png");
    let paper = scantailor_core::imageproc::GrayImage::filled(825, 1275, 230);
    save_image(
        &OutputImage::Gray(paper),
        &blank,
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::Lzw,
    )
    .unwrap();
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    let mut project = Project::new(&[text, blank], &tmp.0.join("out"), options);
    let report = project.process(&Accelerator::cpu(), None, false, 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.outputs.len(), 3);
    let blank_page = project
        .page_analysis(PageId {
            image: 1,
            sub: SubPage::Single,
        })
        .unwrap();
    assert!(blank_page.content_box.is_none());
    let sizes: Vec<(u32, u32)> = report.outputs.iter().map(|o| (o.width, o.height)).collect();
    assert!(sizes.iter().all(|s| *s == sizes[0]), "{sizes:?}");
    let out = load_image(
        &report
            .outputs
            .iter()
            .find(|o| o.page.image == 1)
            .unwrap()
            .output,
    )
    .unwrap();
    assert!(out.gray.data().iter().all(|&v| v == 255));
}

/// Paper whose only marks are slanted stripes reaching its left edge, like the texture at the
/// edge of a sheet: the deskew finds an angle in them, the content detection drops them.
fn striped_paper(path: &Path) {
    let mut paper = scantailor_core::imageproc::GrayImage::filled(825, 1275, 230);
    let slope = 3f64.to_radians().tan();
    for k in 0..28 {
        let y0 = 100 + k * 40;
        for x in 0..150u32 {
            let y = y0 + (x as f64 * slope) as u32;
            // Soft edges, so that a global threshold falls between paper and stripes.
            for (dy, v) in [60, 15, 15, 15, 15, 60].into_iter().enumerate() {
                paper.set(x, y + dy as u32, v);
            }
        }
    }
    save_image(
        &OutputImage::Gray(paper),
        path,
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::Lzw,
    )
    .unwrap();
}

/// A detected skew is not applied to a page without content, whether it was found blank or
/// marked blank.
#[test]
fn blank_pages_are_not_deskewed() {
    let tmp = TempDir::new("blank-deskew");
    let text = write_spread(&tmp.0, "a.png", 150, 1.5, false);
    let striped = tmp.0.join("b.png");
    striped_paper(&striped);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    let mut project = Project::new(&[text, striped], &tmp.0.join("out"), options);
    // Not split: the stripes at the edge would make an offcut.
    project.images[1].overrides.layout = Some(LayoutType::SinglePageUncut);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 2).is_empty());

    let found_blank = project
        .page_analysis(PageId {
            image: 1,
            sub: SubPage::Single,
        })
        .unwrap();
    let skew = found_blank.skew.expect("a detected skew");
    assert!(skew.reliable && skew.angle.abs() > 2.0, "{skew:?}");
    assert!(found_blank.content_box.is_none(), "{found_blank:?}");
    assert_eq!(found_blank.rotation, 0.0);
    assert!(!found_blank.skew_applied());

    let left = PageId {
        image: 0,
        sub: SubPage::Left,
    };
    let right = PageId {
        image: 0,
        sub: SubPage::Right,
    };
    let p = project.page_analysis(left).unwrap();
    assert!(p.skew_applied() && (p.rotation + 1.5).abs() < 0.2, "{p:?}");

    // Marked blank: the rotation changes, so the image is analyzed again.
    let blank = PageOverrides {
        blank: true,
        ..Default::default()
    };
    project.set_page_overrides(left, blank.clone()).unwrap();
    assert!(project.analysis(0).is_err());
    assert!(project.analyze(&accel, None, false, 2).is_empty());
    let p = project.page_analysis(left).unwrap();
    assert!(p.content_box.is_none() && p.rotation == 0.0, "{p:?}");
    assert!(p.skew.is_some_and(|s| s.reliable) && !p.skew_applied());
    let plan = project.plan_for(left).unwrap();
    assert!(!plan.has_content);
    let r = project.page_analysis(right).unwrap();
    assert!((r.rotation + 1.5).abs() < 0.2 && r.content_box.is_some());

    // A content box brings the detected deskew back: analyzed again.
    let boxed = PageOverrides {
        content_box: Some([100.0, 100.0, 300.0, 400.0]),
        ..Default::default()
    };
    project.set_page_overrides(left, boxed).unwrap();
    assert!(project.analysis(0).is_err());
    assert!(project.analyze(&accel, None, false, 2).is_empty());
    let p = project.page_analysis(left).unwrap();
    assert!(p.skew_applied() && (p.rotation + 1.5).abs() < 0.2, "{p:?}");
    assert_eq!(
        p.content_box,
        Some(scantailor_core::imageproc::RectF::new(
            100.0, 100.0, 300.0, 400.0
        ))
    );

    // With a manual rotation, blank or not is applied in place.
    let manual = PageOverrides {
        rotation: Some(1.0),
        ..Default::default()
    };
    project.set_page_overrides(left, manual.clone()).unwrap();
    assert!(project.analyze(&accel, None, false, 2).is_empty());
    project
        .set_page_overrides(
            left,
            PageOverrides {
                blank: true,
                ..manual
            },
        )
        .unwrap();
    let p = project.page_analysis(left).expect("still analyzed");
    assert!(p.content_box.is_none() && p.rotation == 1.0, "{p:?}");

    // The page is written blank.
    let report = project.process(&accel, None, false, 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let out = report.outputs.iter().find(|o| o.page == left).unwrap();
    let out = load_image(&out.output).unwrap();
    assert!(out.gray.data().iter().all(|&v| v == 255));
}

#[test]
fn images_in_another_orientation_are_reported() {
    let tmp = TempDir::new("aspect");
    let mut inputs = Vec::new();
    for (i, (w, h)) in [(300, 420), (310, 425), (420, 300), (298, 421)]
        .into_iter()
        .enumerate()
    {
        let path = tmp.0.join(format!("{i}.png"));
        let paper = scantailor_core::imageproc::GrayImage::filled(w, h, 230);
        save_image(
            &OutputImage::Gray(paper),
            &path,
            OutputFormat::Png,
            Dpi::square(100),
            TiffCompression::Lzw,
        )
        .unwrap();
        inputs.push(path);
    }
    let options = ProcessingOptions {
        layout: LayoutType::SinglePageUncut,
        ..Default::default()
    };
    let mut project = Project::new(&inputs, &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 2).is_empty());
    let odd = project.aspect_outliers();
    assert_eq!(odd.len(), 1, "{odd:?}");
    assert_eq!(odd[0].image, 2);
    assert!(
        (odd[0].aspect - 1.4).abs() < 0.01 && odd[0].median < 0.75,
        "{odd:?}"
    );

    // Turned by hand, it is no longer reported, whatever its orientation.
    let mut o = project.images[2].overrides.clone();
    o.orientation = Some(Orientation::Right);
    project.set_image_overrides(2, o).unwrap();
    assert!(project.analyze(&accel, None, false, 2).is_empty());
    assert!(project.aspect_outliers().is_empty());
}

/// A page at 150 DPI with lines of "letters": a middle band, with stems rising above it more
/// often than hanging below it, like Latin text.
fn latin_page() -> scantailor_core::imageproc::GrayImage {
    let mut g = scantailor_core::imageproc::GrayImage::filled(1200, 1600, 235);
    let mut put = |x0: u32, y0: u32, x1: u32, y1: u32| {
        for y in y0..y1 {
            for x in x0..x1 {
                g.set(x, y, 25);
            }
        }
    };
    let mut seed = 11u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (seed >> 16) % 100
    };
    for line in 0..45 {
        let base = 120 + line * 30;
        let mut x = 100;
        while x + 8 < 1100 {
            if next() < 15 {
                x += 8;
                continue;
            }
            put(x, base - 8, x + 6, base);
            match next() {
                0..=34 => put(x, base - 14, x + 2, base - 8),
                35..=44 => put(x + 4, base, x + 6, base + 5),
                _ => {}
            }
            x += 8;
        }
    }
    g
}

/// A page scanned lying on its side is turned upright, unless its orientation is set by hand or
/// the detection is off; it keeps the detected orientation while it waits for a new analysis.
#[test]
fn pages_lying_on_their_side_are_turned() {
    let tmp = TempDir::new("orientation");
    let path = tmp.0.join("lying.png");
    // Scanned turned clockwise: it needs a turn counter-clockwise.
    let lying = scantailor_core::imageproc::transform::rotate_orthogonal_gray(&latin_page(), 1);
    save_image(
        &OutputImage::Gray(lying),
        &path,
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::Lzw,
    )
    .unwrap();
    let options = ProcessingOptions {
        layout: LayoutType::SinglePageUncut,
        ..Default::default()
    };
    let mut project = Project::new(&[path], &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let a = project.images[0].analysis.as_ref().unwrap();
    assert_eq!(
        (a.orientation, a.orientation_source),
        (Orientation::Left, OrientationSource::Detected)
    );
    assert_eq!(a.work_size, [1200, 1600]);

    // Another layout drops the analysis, not the orientation.
    let mut o = project.options.clone();
    o.layout = LayoutType::Auto;
    project.set_options(o);
    assert!(project.images[0].analysis.is_none());
    assert_eq!(
        project.orientation_of(0),
        (Orientation::Left, OrientationSource::Detected)
    );
    let g = project
        .image_geometry(0, (1600, 1200), Some(Dpi::square(150)))
        .unwrap();
    assert_eq!(g.work().size, (1200, 1600));

    // Set by hand.
    let mut io = project.images[0].overrides.clone();
    io.orientation = Some(Orientation::None);
    project.set_image_overrides(0, io).unwrap();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let a = project.images[0].analysis.as_ref().unwrap();
    assert_eq!(
        (a.orientation, a.orientation_source),
        (Orientation::None, OrientationSource::Override)
    );

    // Detection off.
    project
        .set_image_overrides(0, ImageOverrides::default())
        .unwrap();
    let mut o = project.options.clone();
    o.detect_orientation = false;
    project.set_options(o);
    assert_eq!(
        project.orientation_of(0),
        (Orientation::None, OrientationSource::Settings)
    );
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let a = project.images[0].analysis.as_ref().unwrap();
    assert_eq!(
        (a.orientation, a.orientation_source),
        (Orientation::None, OrientationSource::Settings)
    );
}

/// Ink just outside a content box that cuts the text is reported when the page is written, and
/// in contact sheets; a padding keeps it, and needs no new analysis.
#[test]
fn ink_outside_the_content_box() {
    let tmp = TempDir::new("ink");
    let input = write_spread(&tmp.0, "a.png", 150, 0.5, false);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    let mut project = Project::new(&[input], &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let left = PageId {
        image: 0,
        sub: SubPage::Left,
    };
    let right = PageId {
        image: 0,
        sub: SubPage::Right,
    };
    // The box of the left page loses the lower tenth of its text.
    let c = project.page_analysis(left).unwrap().content_box.unwrap();
    let cut = PageOverrides {
        content_box: Some([c.x, c.y, c.w, c.h * 0.9]),
        ..Default::default()
    };
    project.set_page_overrides(left, cut).unwrap();

    let report = project.process(&accel, None, false, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let of = |id| report.outputs.iter().find(|o| o.page == id).unwrap();
    let ink = of(left).ink_outside;
    assert!(ink.bottom > 20.0, "{ink:?}");
    assert!(
        ink.top == 0.0 && ink.left == 0.0 && ink.right == 0.0,
        "{ink:?}"
    );
    assert_eq!(of(left).warnings.len(), 1);
    // A detected box leaves nothing out.
    assert!(of(right).warnings.is_empty(), "{:?}", of(right).ink_outside);

    let plans = project.plan();
    let mut calls = 0;
    let (sheet, pages) = preview::contact_sheet(
        &project,
        &accel,
        &plans,
        preview::SheetView::Boxes,
        6,
        120,
        2,
        &mut |_, _| {
            calls += 1;
            Ok(())
        },
    )
    .unwrap();
    // Two pages: two columns.
    assert_eq!(sheet.size(), (2 * 126 + 6, 120 + 22 + 12));
    assert!(calls >= 2);
    assert_eq!((pages[1].row, pages[1].column), (0, 1));
    assert_eq!(pages[0].warnings.len(), 1);
    assert!(pages[1].warnings.is_empty() && pages[1].error.is_none());

    // A padding of 3 mm grows every box, without a new analysis; a box that cuts more than
    // that still leaves ink out.
    let before = project.plan_for(right).unwrap();
    let mut options = project.options.clone();
    options.content.padding = 3.0;
    project.set_options(options);
    assert!(project.analysis(0).is_ok());
    let after = project.plan_for(right).unwrap();
    let pad = 3.0 * 150.0 / 25.4;
    assert!((after.content.w - before.content.w - 2.0 * pad).abs() < 0.01);
    assert!((after.content.x - before.content.x + pad).abs() < 0.01);
    let report = project.process(&accel, Some(&[left]), false, 1);
    assert!(report.outputs[0].ink_outside.bottom > 20.0);
}

/// The project remembers what each output file was written from: only the pages whose settings
/// (or layout, or input) changed since, or whose files are gone, are written again.
#[test]
fn only_changed_pages_are_written_again() {
    let tmp = TempDir::new("changed");
    let a = write_spread(&tmp.0, "a.png", 150, 0.5, false);
    let b = write_spread(&tmp.0, "b.png", 150, -0.5, false);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    options.page_layout.match_layout = false;
    let mut project = Project::new(&[a, b], &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    let id = |image, sub| PageId { image, sub };
    let (a_left, b_right) = (id(0, SubPage::Left), id(1, SubPage::Right));
    let status = |p: &Project, page| p.output_status(&p.plan_for(page).unwrap());

    assert!(project.analyze(&accel, None, false, 1).is_empty());
    assert_eq!(status(&project, a_left), OutputStatus::NotWritten);
    let report = project.process(&accel, None, true, 1);
    assert_eq!(report.outputs.len(), 4);
    assert!(report.up_to_date.is_empty());
    assert_eq!(status(&project, a_left), OutputStatus::UpToDate);
    // Saved and loaded with the project.
    let file = tmp.0.join("book.json");
    project.save(&file).unwrap();
    let mut project = Project::load(&file).unwrap();
    assert_eq!(status(&project, a_left), OutputStatus::UpToDate);
    let report = project.process(&accel, None, true, 1);
    assert!(report.outputs.is_empty());
    assert_eq!(report.up_to_date.len(), 4);

    // A page setting, and a lost file.
    let o = PageOverrides {
        margins: Some(Margins::uniform(2.0)),
        ..Default::default()
    };
    project.set_page_overrides(a_left, o).unwrap();
    std::fs::remove_file(project.output_path(b_right)).unwrap();
    assert_eq!(status(&project, a_left), OutputStatus::Outdated);
    assert_eq!(status(&project, b_right), OutputStatus::Missing);
    let report = project.process(&accel, None, true, 1);
    let mut written: Vec<PageId> = report.outputs.iter().map(|o| o.page).collect();
    written.sort();
    assert_eq!(written, [a_left, b_right]);

    // A filter that is off changes no page; one that is on changes every page.
    let all_up_to_date = |project: &Project| {
        project
            .plan()
            .iter()
            .filter(|p| p.id != a_left && p.id != b_right)
            .all(|p| project.output_status(p) == OutputStatus::UpToDate)
    };
    assert!(all_up_to_date(&project));
    let mut options = project.options.clone();
    options.output.filters = vec![FilterSetting::new(Filter::Knn, None, 0.0)];
    project.set_options(options.clone());
    assert!(all_up_to_date(&project));

    // The depth of a dewarping that is off changes no page; a page dewarped is written again,
    // alone.
    let mut depth = project.options.clone();
    depth.output.depth_perception = 2.5;
    project.set_options(depth);
    assert!(all_up_to_date(&project));
    let a_right = id(0, SubPage::Right);
    let o = PageOverrides {
        dewarping: Some(DewarpMode::Auto),
        ..Default::default()
    };
    project.set_page_overrides(a_right, o).unwrap();
    assert_eq!(status(&project, a_right), OutputStatus::Outdated);
    let others_up_to_date = project
        .plan()
        .iter()
        .filter(|p| ![a_left, b_right, a_right].contains(&p.id))
        .all(|p| project.output_status(p) == OutputStatus::UpToDate);
    assert!(others_up_to_date);
    let report = project.process(&accel, Some(&[a_right]), true, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(status(&project, a_right), OutputStatus::UpToDate);

    // The pictures change only a page that may be mixed: their shape and a picture zone leave a
    // black-and-white page as it is, and write a mixed one again, with a picture in the zone.
    let mut shape = project.options.clone();
    shape.output.picture_shape = PictureShape::Rectangular;
    project.set_options(shape);
    assert!(all_up_to_date(&project));
    let c = project.plan_for(a_right).unwrap().content;
    let mut o = project.page_overrides(a_right);
    o.picture_zones
        .push(scantailor_core::project::PictureZone::rect(
            [c.x, c.y, c.w / 2.0, c.h / 2.0],
            PictureZoneKind::Picture,
        ));
    project.set_page_overrides(a_right, o.clone()).unwrap();
    assert_eq!(status(&project, a_right), OutputStatus::UpToDate);
    o.color_mode = Some(ColorMode::Mixed);
    project.set_page_overrides(a_right, o).unwrap();
    assert_eq!(status(&project, a_right), OutputStatus::Outdated);
    let report = project.process(&accel, Some(&[a_right]), true, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.outputs[0].kind, "grayscale");
    assert_eq!(status(&project, a_right), OutputStatus::UpToDate);
    options.output.picture_shape = PictureShape::Rectangular;
    options.output.filters[0].coef = 0.5;
    project.set_options(options);
    assert_eq!(
        project.output_status(&project.plan_for(id(0, SubPage::Right)).unwrap()),
        OutputStatus::Outdated
    );

    // An output option changes every page.
    let mut options = project.options.clone();
    options.output.dpi = Dpi::square(100);
    project.set_options(options);
    assert!(
        project
            .plan()
            .iter()
            .all(|p| project.output_status(p) == OutputStatus::Outdated)
    );
}

/// The files written stay up to date when the folder of the book moves.
#[test]
fn pages_stay_up_to_date_when_the_book_moves() {
    let tmp = TempDir::new("moved");
    let book = tmp.0.join("book");
    std::fs::create_dir_all(book.join("scans")).unwrap();
    let a = write_spread(&book.join("scans"), "a.png", 100, 0.5, false);
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(100);
    let mut project = Project::new(&[a], &book.join("out"), options);
    let accel = Accelerator::cpu();
    let report = project.process(&accel, None, false, 1);
    assert_eq!((report.outputs.len(), report.errors.len()), (2, 0));
    let statuses = |p: &Project| -> Vec<OutputStatus> {
        p.plan().iter().map(|plan| p.output_status(plan)).collect()
    };
    assert_eq!(statuses(&project), [OutputStatus::UpToDate; 2]);
    project.save(&book.join("book.json")).unwrap();

    let moved = tmp.0.join("moved here");
    std::fs::rename(&book, &moved).unwrap();
    let mut project = Project::load(&moved.join("book.json")).unwrap();
    assert_eq!(project.output_dir, moved.join("out"));
    assert_eq!(statuses(&project), [OutputStatus::UpToDate; 2]);
    // Another folder may hold files of the same names, written with other settings.
    project.output_dir = moved.join("scans");
    assert_eq!(statuses(&project), [OutputStatus::Outdated; 2]);
}

/// A page is not written over the input file of another one, whatever the names.
#[test]
fn no_page_is_written_over_an_input() {
    let tmp = TempDir::new("inputs");
    for dir in ["a", "b", "out"] {
        std::fs::create_dir_all(tmp.0.join(dir)).unwrap();
    }
    let a = write_spread(&tmp.0.join("a"), "scan.png", 100, 0.5, false);
    let b = write_spread(&tmp.0.join("b"), "scan.png", 100, 0.5, false);
    // The left page of the first image is written to out/scan_0_1L.tif.
    let c = write_spread(&tmp.0.join("out"), "scan_0_1L.tif", 100, 0.5, false);
    let before = std::fs::read(&c).unwrap();
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(100);
    let mut project = Project::new(&[a, b, c.clone()], &tmp.0.join("out"), options);
    let report = project.process(&Accelerator::cpu(), None, false, 2);
    assert_eq!(std::fs::read(&c).unwrap(), before);
    let failed: Vec<usize> = report.errors.iter().map(|e| e.image).collect();
    assert_eq!(failed, [0], "{:?}", report.errors);
    assert!(report.errors[0].error.contains("would overwrite an input"));
    assert_eq!(report.outputs.len(), 4);
}

/// A PDF of the written pages, in the order of the book: the pages not written, not analyzed or
/// whose files are gone are left out, those written before their last changes go in with a
/// warning. The settings of the PDF do not make the output files out of date.
#[test]
fn pdf_of_the_written_pages() {
    use scantailor_core::pdf::write::SkipCause;
    let tmp = TempDir::new("pdf");
    let inputs: Vec<PathBuf> = ["a.png", "b.png", "c.png"]
        .iter()
        .map(|n| write_spread(&tmp.0, n, 150, 0.5, false))
        .collect();
    let mut options = ProcessingOptions::default();
    options.output.dpi = Dpi::square(150);
    options.output.tiff_compression = TiffCompression::G4;
    // The sizes of the pages do not depend on the analysis of the others.
    options.page_layout.match_layout = false;
    let mut project = Project::new(&inputs, &tmp.0.join("out"), options);
    let accel = Accelerator::cpu();
    let id = |image, sub| PageId { image, sub };
    let (a_left, a_right) = (id(0, SubPage::Left), id(0, SubPage::Right));
    let (b_left, b_right) = (id(1, SubPage::Left), id(1, SubPage::Right));
    assert!(project.analyze(&accel, Some(&[0, 1]), false, 1).is_empty());
    let report = project.process(&accel, Some(&[a_left, a_right, b_right]), false, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(
        project.images[2].analysis.is_some(),
        "process analyzes every image"
    );
    project.images[2].analysis = None;

    let mut pdf_options = project.options.clone();
    pdf_options.pdf.jpeg_quality = 50;
    pdf_options.pdf.bilevel_compression = PdfBilevelCompression::CcittG4;
    project.set_options(pdf_options);
    assert_eq!(
        project.output_status(&project.plan_for(a_left).unwrap()),
        OutputStatus::UpToDate
    );
    let o = PageOverrides {
        threshold_adjustment: Some(20),
        ..Default::default()
    };
    project.set_page_overrides(a_right, o).unwrap();
    std::fs::remove_file(project.output_path(b_right)).unwrap();

    let file = tmp.0.join("book.pdf");
    let mut calls = 0;
    let report = project
        .export_pdf(&file, None, 2, &mut |_, _, _| {
            calls += 1;
            true
        })
        .unwrap();
    assert!(calls >= 2);
    let pages: Vec<PageId> = report.pages.iter().map(|p| p.page).collect();
    assert_eq!(pages, [a_left, a_right]);
    assert!(report.pages.iter().all(|p| p.encoding == "ccitt_g4"));
    assert_eq!(report.pages[0].warning, None);
    assert!(report.pages[1].warning.is_some(), "a_right is out of date");
    let skipped: Vec<(PageId, SkipCause)> =
        report.skipped.iter().map(|s| (s.page, s.cause)).collect();
    assert_eq!(
        skipped,
        [
            (b_left, SkipCause::NotWritten),
            (b_right, SkipCause::FileGone),
            (id(2, SubPage::Single), SkipCause::NotAnalyzed),
        ]
    );
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(bytes.len() as u64, report.bytes);
    let text = String::from_utf8_lossy(&bytes);
    assert_eq!(text.matches("/Type /Page ").count(), 2);
    assert_eq!(text.matches("/Filter /CCITTFaxDecode").count(), 2);
    // The G4 data of the files goes in as it is: a page 2 x 150 DPI = 2 points per 3 pixels.
    let size = report.pages[0].width as f64 * 72.0 / 150.0;
    assert!(text.contains(&format!("/MediaBox [0 0 {}", (size * 1e4).round() / 1e4)));

    // Only some pages; none written is an error, and no file is left.
    let only = project
        .export_pdf(&file, Some(&[a_right]), 1, &mut |_, _, _| true)
        .unwrap();
    assert_eq!(only.pages.len(), 1);
    let none = tmp.0.join("none.pdf");
    assert!(
        project
            .export_pdf(&none, Some(&[b_left]), 1, &mut |_, _, _| true)
            .is_err()
    );
    assert!(!none.exists());
}

#[test]
fn analysis_again_from_a_stage_keeps_the_stages_before() {
    let tmp = TempDir::new("start-filter");
    let input = write_spread(&tmp.0, "spread.png", 150, 1.5, false);
    let mut project = Project::new(&[input], &tmp.0.join("out"), ProcessingOptions::default());
    let accel = Accelerator::cpu();
    assert!(project.analyze(&accel, None, false, 1).is_empty());
    let left = PageId {
        image: 0,
        sub: SubPage::Left,
    };
    let found = project.page_analysis(left).unwrap().clone();
    assert!((found.rotation + 1.5).abs() < 0.2 && found.content_box.is_some());
    // Results that differ from what the detection finds, to see which stages run again.
    let tamper = |p: &mut Project| {
        let a = p.images[0].analysis.as_mut().unwrap();
        a.split_detected = false;
        for page in &mut a.pages {
            page.skew = Some(SkewInfo {
                angle: 0.5,
                confidence: 10.0,
                reliable: true,
            });
            page.rotation = -0.5;
            page.content_box = None;
        }
    };
    let page = |p: &Project| p.page_analysis(left).unwrap().clone();

    // From the margins on, nothing is analyzed again.
    tamper(&mut project);
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::Margins, 1)
            .is_empty()
    );
    assert!(page(&project).content_box.is_none());
    // From the content, the deskew and the split stay.
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::SelectContent, 1)
            .is_empty()
    );
    let p = page(&project);
    assert!(p.content_box.is_some() && p.rotation == -0.5, "{p:?}");
    assert!(!project.analysis(0).unwrap().split_detected);
    // From the deskew, the split stays.
    tamper(&mut project);
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::Deskew, 1)
            .is_empty()
    );
    let p = page(&project);
    assert!(
        (p.rotation + 1.5).abs() < 0.2 && p.content_box.is_some(),
        "{p:?}"
    );
    assert!(!project.analysis(0).unwrap().split_detected);
    // From the split, all of it again but the orientation.
    tamper(&mut project);
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::SplitPages, 1)
            .is_empty()
    );
    assert!(project.analysis(0).unwrap().split_detected);
    assert_eq!(page(&project), found);
    // An analysis dropped for new options or settings is still what the stages keep.
    tamper(&mut project);
    project.invalidate(0);
    assert!(project.analysis(0).is_err());
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::Output, 1)
            .is_empty()
    );
    assert!(page(&project).content_box.is_none());
    project.invalidate(0);
    assert!(
        project
            .analyze_from(&accel, None, PipelineStage::SelectContent, 1)
            .is_empty()
    );
    let p = page(&project);
    assert!(p.content_box.is_some() && p.rotation == -0.5, "{p:?}");
    assert!(project.images[0].previous_analysis.is_none());
    assert_eq!(PipelineStage::from_number(3), Some(PipelineStage::Deskew));
    assert_eq!(PipelineStage::from_number(7), None);
    assert_eq!(PipelineStage::Output.number(), 6);
}

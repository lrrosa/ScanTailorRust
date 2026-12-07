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
    let report = project.process(accel, None, 1);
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
    let report = project.process(&accel, Some(&[right]), 1);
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
    let report = project.process(&Accelerator::cpu(), None, 2);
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

//! The command line, run as a program on small sample pages.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

use scantailor_core::io::{Dpi, OutputFormat, OutputImage, TiffCompression, save_image};
use scantailor_core::sample;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("st-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// Writes a sample spread to `name`.
    fn scan(&self, name: &str) -> PathBuf {
        let path = self.path(name);
        let page = OutputImage::Gray(sample::spread(72, 0.0, false).to_gray());
        let none = TiffCompression::None;
        save_image(&page, &path, OutputFormat::Png, Dpi::square(72), none).unwrap();
        path
    }

    /// The names of the files in folder `name`, sorted; empty when there is no such folder.
    fn files(&self, name: &str) -> Vec<String> {
        let Ok(dir) = std::fs::read_dir(self.path(name)) else {
            return Vec::new();
        };
        let mut names: Vec<String> = dir
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the program with `args` on the CPU: whether it succeeded, and what it wrote to stderr.
fn run(args: &[&OsStr]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_scantailor-cli"))
        .args(["--accel", "cpu", "--dpi", "72"])
        .args(args)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    (out.status.success(), text)
}

/// A PDF or a project file is not written over an input, which is known before the work begins.
#[test]
fn inputs_are_not_written_over() {
    let tmp = TempDir::new("inputs");
    let scan = tmp.scan("scan.png");
    let (before, out) = (std::fs::read(&scan).unwrap(), tmp.path("out"));
    for option in ["--pdf", "--output-project"] {
        let (ok, text) = run(&[option.as_ref(), scan.as_ref(), scan.as_ref(), out.as_ref()]);
        assert!(!ok && text.contains("would overwrite an input"), "{text}");
        assert_eq!(std::fs::read(&scan).unwrap(), before);
        assert!(tmp.files("out").is_empty());
    }
}

/// Numbers that would give pages of any size are refused before the work begins.
#[test]
fn numbers_out_of_their_ranges() {
    let tmp = TempDir::new("numbers");
    let (scan, out) = (tmp.scan("scan.png"), tmp.path("out"));
    for (option, why) in [
        (
            "--margins=1001",
            "is not a margin from 0 to 1000 millimeters",
        ),
        ("--margins-left=-1", "is not a margin from 0 to 1000"),
        ("--margins-top=nan", "is not a margin from 0 to 1000"),
        ("--threshold-coef=nan", "threshold.coef"),
        ("--content-box=0x0:0x10", "invalid content box"),
    ] {
        let (ok, text) = run(&[option.as_ref(), scan.as_ref(), out.as_ref()]);
        assert!(!ok && text.contains(why), "{option}: {text}");
        assert!(tmp.files("out").is_empty());
    }
}

/// The thickness that each page needs is an option of the project, beside the one of all.
#[test]
fn an_automatic_threshold() {
    let tmp = TempDir::new("threshold");
    let (scan, out, project) = (tmp.scan("scan.png"), tmp.path("out"), tmp.path("book.json"));
    let (ok, text) = run(&[
        "--threshold-auto".as_ref(),
        "--threshold=10".as_ref(),
        "--output-project".as_ref(),
        project.as_ref(),
        scan.as_ref(),
        out.as_ref(),
    ]);
    assert!(ok, "{text}");
    let project = scantailor_core::Project::load(&project).unwrap();
    let threshold = project.options.output.threshold;
    assert_eq!((threshold.auto, threshold.adjustment), (true, 10));
    let page = &project.images[0].analysis.as_ref().unwrap().pages[0];
    assert!(page.light_print.is_some());
}

/// What the PDF says of the book is kept with its project, and a language that is none is refused
/// before the work begins.
#[test]
fn a_pdf_with_a_title() {
    let tmp = TempDir::new("title");
    let (scan, out) = (tmp.scan("scan.png"), tmp.path("out"));
    let (pdf, project) = (tmp.path("book.pdf"), tmp.path("book.json"));
    let args = |more: &[&str]| {
        let mut args: Vec<std::ffi::OsString> = more.iter().map(Into::into).collect();
        args.extend(["--pdf".into(), pdf.clone().into()]);
        args.extend(["--output-project".into(), project.clone().into()]);
        args
    };
    let run = |args: Vec<std::ffi::OsString>| {
        run(&args.iter().map(|a| a.as_os_str()).collect::<Vec<_>>())
    };
    let inputs = [scan.as_os_str(), out.as_os_str()];
    let with_inputs = |more: &[&str]| {
        let mut args = args(more);
        args.extend(inputs.map(Into::into));
        args
    };
    let (ok, text) = run(with_inputs(&["--pdf-language=português"]));
    assert!(!ok && text.contains("is not a language"), "{text}");
    assert!(tmp.files("out").is_empty());

    let (ok, text) = run(with_inputs(&[
        "--pdf-title= A (small) book ",
        "--pdf-author=Érico",
        "--pdf-language=pt_br",
        "--pdf-ocr-min-confidence=50",
        "--pdf-ocr-skip-drawings",
    ]));
    assert!(ok, "{text}");
    let says = |what: &str| {
        let bytes = std::fs::read(&pdf).unwrap();
        bytes.windows(what.len()).any(|w| w == what.as_bytes())
    };
    assert!(says("/Title (A \\(small\\) book) /Author <FEFF00C9"));
    assert!(says("/Lang (pt-BR)"));
    let options = || {
        let p = scantailor_core::Project::load(&project).unwrap();
        p.options.pdf
    };
    let o = options();
    assert_eq!(o.title.as_deref(), Some("A (small) book"));
    assert_eq!(o.language.as_deref(), Some("pt-BR"));
    assert_eq!((o.ocr_min_confidence, o.ocr_skip_drawings), (50, true));

    // The project has them, and they can be taken back.
    let mut again = args(&["--pdf-title="]);
    again.extend(["--project".into(), project.clone().into()]);
    let (ok, text) = run(again);
    assert!(ok, "{text}");
    assert!(!says("/Title") && says("/Author <FEFF00C9"));
    assert_eq!(options().title, None);
}

/// The overlays of images of the same name are different files, and a folder that cannot be made
/// for them does not cost the project.
#[test]
fn overlays_of_images_of_the_same_name() {
    let tmp = TempDir::new("overlays");
    let (a, b) = (tmp.scan("a/scan.png"), tmp.scan("b/scan.png"));
    let (out, project) = (tmp.path("out"), tmp.path("book.json"));
    let analyze = |overlays: &Path| {
        run(&[
            "--analyze-only".as_ref(),
            "--overlay-dir".as_ref(),
            overlays.as_ref(),
            "--output-project".as_ref(),
            project.as_ref(),
            a.as_ref(),
            b.as_ref(),
            out.as_ref(),
        ])
    };
    let (ok, text) = analyze(&tmp.path("ov"));
    assert!(ok, "{text}");
    assert_eq!(
        tmp.files("ov"),
        ["scan_0_analysis.png", "scan_1_analysis.png"]
    );

    std::fs::remove_file(&project).unwrap();
    let (ok, text) = analyze(&a);
    assert!(!ok && text.contains("cannot create"), "{text}");
    assert!(project.exists());
}

/// Damaged files that ask for more memory than there is cost their own page: the scans before and
/// after them are written, and the program says which failed.
#[test]
fn damaged_files_among_good_ones() {
    let tmp = TempDir::new("damaged");
    for name in ["in/1.png", "in/4.png"] {
        tmp.scan(name);
    }
    // A bitmap of 203 x -150994793 pixels (its rows go down), 92 GB.
    let mut bmp = b"BM\x3a\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
    for v in [203, -150_994_793, 24 << 16 | 1, 0, 0, 0, 0, 0, 0, 0] {
        bmp.extend(i32::to_le_bytes(v));
    }
    std::fs::write(tmp.path("in/2.bmp"), bmp).unwrap();
    // The header of a TGA of 65535 x 65535 pixels in color.
    let tga = [
        0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 255, 255, 255, 24, 0,
    ];
    std::fs::write(tmp.path("in/3.tga"), tga).unwrap();
    let (input, out) = (tmp.path("in"), tmp.path("out"));
    let (ok, text) = run(&["-j".as_ref(), "4".as_ref(), input.as_ref(), out.as_ref()]);
    assert!(!ok, "{text}");
    for (file, size) in [("2.bmp", "203x150994793"), ("3.tga", "65535x65535")] {
        let what = format!("{file}: an image of {size} pixels is too large");
        assert!(text.contains(&what), "{text}");
    }
    assert_eq!(
        tmp.files("out"),
        ["1_1L.tif", "1_2R.tif", "4_1L.tif", "4_2R.tif"]
    );
}

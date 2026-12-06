//! ScanTailor: the desktop application.

// No console window on Windows in release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod doc;
mod interact;
mod panels;
mod scene;
mod stage;
mod view;
mod worker;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use eframe::egui;
use scantailor_core::{AccelMode, PageId};

use crate::app::{App, Startup};
use crate::stage::Stage;

const USAGE: &str = "\
Usage: scantailor-gui [OPTIONS] [PROJECT.json | IMAGES AND FOLDERS...]

Opens a project file, or makes a new project from images and folders of images.

Options:
  --accel auto|cpu|gpu   where the heavy image work runs (default: as in the settings)
  --jobs N               images processed at the same time
  --output DIR           output folder of a new project (default: out, next to the images)
  --stage N              stage to show: 1 to 6, or a name (orientation, split, deskew,
                         content, margins, output)
  --page ID              page to show: 3, 3L or 3R (images are counted from 0)
  --size WxH             size of the window, in points
  --screenshot FILE.png  once the page is shown, save a picture of the window and quit
  -h, --help             print this help
  -V, --version          print the version
";

struct Args {
    startup: Startup,
    size: Option<[f32; 2]>,
}

enum Parsed {
    Run(Args),
    Help,
    Version,
}

fn parse_size(s: &str) -> Option<[f32; 2]> {
    let (w, h) = s.split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
    (w >= 200.0 && h >= 200.0).then_some([w, h])
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, String> {
    let mut startup = Startup::default();
    let mut size = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let s = arg.to_string_lossy().into_owned();
        let (name, inline) = match s.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n.to_string(), Some(v.to_string())),
            _ => (s.clone(), None),
        };
        let mut value = || -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().map(|v| v.to_string_lossy().into_owned()))
                .ok_or_else(|| format!("{name} needs a value (see --help)"))
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-V" | "--version" => return Ok(Parsed::Version),
            "--accel" => {
                let v = value()?;
                startup.accel =
                    Some(AccelMode::parse(&v).ok_or_else(|| format!("invalid --accel {v:?}"))?);
            }
            "--jobs" => {
                let v = value()?;
                let n = v
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or_else(|| format!("invalid --jobs {v:?}"))?;
                startup.jobs = Some(n);
            }
            "--output" => startup.output = Some(PathBuf::from(value()?)),
            "--stage" => {
                let v = value()?;
                startup.stage =
                    Some(Stage::parse(&v).ok_or_else(|| format!("invalid --stage {v:?}"))?);
            }
            "--page" => {
                let v = value()?;
                startup.page = Some(v.parse::<PageId>().map_err(|e| e.to_string())?);
            }
            "--size" => {
                let v = value()?;
                size = Some(
                    parse_size(&v)
                        .ok_or_else(|| format!("invalid --size {v:?} (e.g. 1400x900)"))?,
                );
            }
            "--screenshot" => startup.screenshot = Some(PathBuf::from(value()?)),
            _ if s.starts_with('-') && s.len() > 1 => {
                return Err(format!("unknown option {s} (see --help)"));
            }
            _ => startup.open.push(PathBuf::from(arg)),
        }
    }
    Ok(Parsed::Run(Args { startup, size }))
}

/// Shows a message on the terminal, and in a dialog in Windows release builds, which have no
/// console.
fn tell(text: &str, error: bool) {
    if error {
        eprintln!("{text}");
    } else {
        println!("{text}");
    }
    #[cfg(all(windows, not(debug_assertions)))]
    rfd::MessageDialog::new()
        .set_title("ScanTailor")
        .set_description(text)
        .set_level(if error {
            rfd::MessageLevel::Error
        } else {
            rfd::MessageLevel::Info
        })
        .show();
}

fn init_logging() {
    let mut b = env_logger::Builder::new();
    b.filter_level(log::LevelFilter::Warn)
        .filter_module("scantailor_gui", log::LevelFilter::Info)
        .filter_module("scantailor_core", log::LevelFilter::Info)
        .format_target(false)
        .format_timestamp(None);
    // The graphics stack is chatty (Vulkan loader messages etc.).
    for noisy in ["wgpu", "wgpu_core", "wgpu_hal", "naga"] {
        b.filter_module(noisy, log::LevelFilter::Error);
    }
    b.parse_default_env().init();
}

fn main() -> ExitCode {
    init_logging();
    let args = match parse_args(std::env::args_os().skip(1)) {
        Ok(Parsed::Run(a)) => a,
        Ok(Parsed::Help) => {
            tell(USAGE.trim_end(), false);
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Version) => {
            tell(
                &format!("scantailor-gui {}", env!("CARGO_PKG_VERSION")),
                false,
            );
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            tell(&format!("scantailor-gui: {e}"), true);
            return ExitCode::from(2);
        }
    };
    let shot = args.startup.screenshot.is_some();
    let viewport = egui::ViewportBuilder::default()
        .with_title("ScanTailor")
        .with_app_id("scantailor-rust")
        .with_inner_size(args.size.unwrap_or([1440.0, 900.0]))
        .with_min_inner_size([800.0, 500.0])
        .with_drag_and_drop(true);
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        // A size given on the command line wins over the one of the last run.
        persist_window: !shot && args.size.is_none(),
        // Screenshots must not depend on (or change) what the user's runs remember.
        persistence_path: shot.then(|| std::env::temp_dir().join("scantailor-gui-screenshot")),
        ..Default::default()
    };
    let startup = args.startup;
    let result = eframe::run_native(
        "ScanTailor",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, startup)))),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tell(
                &format!("scantailor-gui: cannot open the window: {e}"),
                true,
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        match parse_args(args.iter().map(OsString::from))? {
            Parsed::Run(a) => Ok(a),
            _ => Err("no arguments to run with".into()),
        }
    }

    /// The characters outside ASCII in the strings of the GUI must be in the default fonts: a
    /// missing one shows as a box.
    #[test]
    fn strings_have_glyphs() {
        let ctx = egui::Context::default();
        let font = egui::FontId::proportional(14.0);
        let sources = [
            ("app.rs", include_str!("app.rs")),
            ("doc.rs", include_str!("doc.rs")),
            ("interact.rs", include_str!("interact.rs")),
            ("panels.rs", include_str!("panels.rs")),
            ("scene.rs", include_str!("scene.rs")),
            ("stage.rs", include_str!("stage.rs")),
        ];
        for (name, text) in sources {
            for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
                let strings = line.split('"').skip(1).step_by(2);
                for c in strings.flat_map(str::chars).filter(|c| !c.is_ascii()) {
                    assert!(
                        ctx.fonts_mut(|f| f.has_glyph(&font, c)),
                        "{name}: no glyph for U+{:04X} in {line:?}",
                        c as u32
                    );
                }
            }
        }
    }

    #[test]
    fn arguments() {
        let a = parse(&[
            "--stage",
            "deskew",
            "--page=3L",
            "--size",
            "1200x800",
            "p.json",
        ])
        .unwrap();
        assert_eq!(a.startup.stage, Some(Stage::Deskew));
        assert_eq!(
            a.startup.page.map(|p| p.to_string()),
            Some("3L".to_string())
        );
        assert_eq!(a.size, Some([1200.0, 800.0]));
        assert_eq!(a.startup.open, vec![PathBuf::from("p.json")]);
        assert!(parse(&["--jobs", "0"]).is_err());
        assert!(parse(&["--stage"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        let help = parse_args(["--help"].iter().map(OsString::from));
        assert!(matches!(help, Ok(Parsed::Help)));
    }
}

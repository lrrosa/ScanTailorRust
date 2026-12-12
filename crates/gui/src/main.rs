//! ScanTailor: the desktop application.

// No console window on Windows in release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod doc;
mod fonts;
mod i18n;
mod interact;
mod panels;
mod scene;
mod stage;
mod update;
mod view;
mod worker;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use eframe::egui;
use scantailor_core::{AccelMode, PageId};

use crate::app::{App, Startup};
use crate::i18n::tr;
use crate::stage::Stage;

/// The help of the command line.
fn usage() -> String {
    // Nine codes to a line, under the description of the option (every catalog has it 25
    // columns in).
    let codes: Vec<&str> = i18n::LANGUAGES.iter().map(|l| l.code).collect();
    let languages = codes
        .chunks(9)
        .map(|line| line.join(", "))
        .collect::<Vec<_>>()
        .join(&format!(",\n{:25}", ""));
    tr!(
        "\
Usage: scantailor-gui [OPTIONS] [PROJECT.json | IMAGES AND FOLDERS...]

Opens a project file, or makes a new project from images and folders of images.

Options:
  --accel auto|cpu|gpu   where the heavy image work runs (default: as in the settings)
  --jobs N               images processed at the same time
  --output DIR           output folder of a new project (default: out, next to the images)
  --stage N              stage to show: 1 to 6, or a name (orientation, split, deskew,
                         content, margins, output)
  --page ID              page to show: 3, 3L or 3R (images are counted from 0)
  --lang CODE            language of the interface:
                         {languages}
                         (default: as chosen in the View menu, or the one of the system)
  --size WxH             size of the window, in points
  --screenshot FILE.png  once the page is shown, save a picture of the window and quit
  -h, --help             print this help
  -V, --version          print the version
",
        languages = languages
    )
}

struct Args {
    startup: Startup,
    size: Option<[f32; 2]>,
    help: bool,
    version: bool,
}

fn parse_size(s: &str) -> Option<[f32; 2]> {
    let (w, h) = s.split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<f32>().ok()?, h.trim().parse::<f32>().ok()?);
    (w >= 200.0 && h >= 200.0).then_some([w, h])
}

fn invalid(option: &str, value: &str) -> String {
    tr!(
        "invalid {option} {value} (see --help)",
        option = option,
        value = format!("{value:?}")
    )
}

fn parse_args(args: impl IntoIterator<Item = OsString>) -> Result<Args, String> {
    let mut a = Args {
        startup: Startup::default(),
        size: None,
        help: false,
        version: false,
    };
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
                .ok_or_else(|| tr!("{option} needs a value (see --help)", option = name))
        };
        match name.as_str() {
            "-h" | "--help" => a.help = true,
            "-V" | "--version" => a.version = true,
            "--accel" => {
                let v = value()?;
                a.startup.accel = Some(AccelMode::parse(&v).ok_or_else(|| invalid(&name, &v))?);
            }
            "--jobs" => {
                let v = value()?;
                let n = v.parse::<usize>().ok().filter(|&n| n >= 1);
                a.startup.jobs = Some(n.ok_or_else(|| invalid(&name, &v))?);
            }
            "--output" => a.startup.output = Some(PathBuf::from(value()?)),
            "--stage" => {
                let v = value()?;
                a.startup.stage = Some(Stage::parse(&v).ok_or_else(|| invalid(&name, &v))?);
            }
            "--page" => {
                let v = value()?;
                let page = v.parse::<PageId>();
                a.startup.page = Some(page.map_err(|e| format!("{}: {e}", invalid(&name, &v)))?);
            }
            "--lang" => {
                let v = value()?;
                a.startup.lang = Some(i18n::find(&v).ok_or_else(|| invalid(&name, &v))?);
            }
            "--size" => {
                let v = value()?;
                a.size = Some(parse_size(&v).ok_or_else(|| invalid(&name, &v))?);
            }
            "--screenshot" => a.startup.screenshot = Some(PathBuf::from(value()?)),
            _ if s.starts_with('-') && s.len() > 1 => {
                return Err(tr!("unknown option {option} (see --help)", option = s));
            }
            _ => a.startup.open.push(PathBuf::from(arg)),
        }
    }
    Ok(a)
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

/// The icon of the window and of the taskbar, made from `packaging/icons/scantailor-rust.svg`.
/// On macOS it is the icon of the Dock, in place of the one of the application bundle: the same
/// one, with the margins of macOS icons.
fn window_icon() -> egui::IconData {
    #[cfg(target_os = "macos")]
    let png = include_bytes!("../../../packaging/icons/png/scantailor-rust-macos-512.png");
    #[cfg(not(target_os = "macos"))]
    let png = include_bytes!("../../../packaging/icons/png/scantailor-rust-256.png");
    eframe::icon_data::from_png_bytes(png).expect("the icon is a PNG")
}

fn main() -> ExitCode {
    init_logging();
    // The language of the messages below; the application chooses again with its settings.
    i18n::set_language(i18n::system());
    let args = match parse_args(std::env::args_os().skip(1)) {
        Ok(a) => a,
        Err(e) => {
            tell(&format!("scantailor-gui: {e}"), true);
            return ExitCode::from(2);
        }
    };
    if let Some(lang) = args.startup.lang {
        i18n::set_language(lang);
    }
    if args.help {
        tell(usage().trim_end(), false);
        return ExitCode::SUCCESS;
    }
    if args.version {
        tell(
            &format!("scantailor-gui {}", env!("CARGO_PKG_VERSION")),
            false,
        );
        return ExitCode::SUCCESS;
    }
    let shot = args.startup.screenshot.is_some();
    let viewport = egui::ViewportBuilder::default()
        .with_title("ScanTailor")
        .with_app_id("scantailor-rust")
        .with_icon(window_icon())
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
        // The application installs the fonts of the system itself, for the language of the
        // interface (fonts.rs).
        system_font_fallback: false,
        ..Default::default()
    };
    let startup = args.startup;
    let result = eframe::run_native(
        "ScanTailor",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, startup)))),
    );
    match result {
        Ok(()) => {
            // The new version, when the window closed for an update. Now the settings are
            // saved: the new version reads them.
            if let Err(e) = update::restart() {
                tell(
                    &tr!(
                        "scantailor-gui: cannot start the new version: {error}",
                        error = e
                    ),
                    true,
                );
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            tell(
                &tr!("scantailor-gui: cannot open the window: {error}", error = e),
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
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn window_icon_is_square() {
        let icon = window_icon();
        assert!(icon.width >= 256);
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.rgba.len(), 4 * (icon.width * icon.height) as usize);
    }

    #[test]
    fn arguments() {
        let a = parse(&[
            "--stage",
            "deskew",
            "--page=3L",
            "--size",
            "1200x800",
            "--lang",
            "pt_BR",
            "p.json",
        ])
        .unwrap();
        assert_eq!(a.startup.stage, Some(Stage::Deskew));
        assert_eq!(
            a.startup.page.map(|p| p.to_string()),
            Some("3L".to_string())
        );
        assert_eq!(a.size, Some([1200.0, 800.0]));
        assert_eq!(a.startup.lang.map(|l| l.code), Some("pt-BR"));
        assert_eq!(a.startup.open, vec![PathBuf::from("p.json")]);
        assert!(!a.help && !a.version);
        assert!(parse(&["--jobs", "0"]).is_err());
        assert!(parse(&["--stage"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--lang", "xx"]).is_err());
        assert!(parse(&["--help"]).unwrap().help);
        let help = usage();
        assert!(help.contains(
            "\n                         en, bg, cs, de, es, fr, hr, it, ja,\n                         ko, pl, pt-BR, ru, sk, uk, zh-CN, zh-TW\n"
        ));
        assert!(help.lines().all(|l| l.chars().count() <= 92), "{help}");
    }
}

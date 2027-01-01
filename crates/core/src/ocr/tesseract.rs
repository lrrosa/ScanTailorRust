//! Tesseract, the program that reads the text: where it is, its languages, and the hOCR of an
//! image.
//!
//! The program is the one set with [`set_program`] (the `--tesseract` option of the command
//! line), or named by the environment variable `SCANTAILOR_TESSERACT`, or `tesseract` on the
//! `PATH`, or one in the folders its installers use (`C:\Program Files\Tesseract-OCR` on
//! Windows, Homebrew's and MacPorts' on macOS). Each page is read by one run, with one thread
//! (`OMP_THREAD_LIMIT=1`): the pages are read in parallel instead. The image goes through the
//! standard input, so that any file name works.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::RwLock;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::io::Dpi;

/// Where to download Tesseract.
pub const INSTALL_URL: &str = "https://tesseract-ocr.github.io/tessdoc/Installation.html";

/// The environment variable that names the program.
pub const PROGRAM_VARIABLE: &str = "SCANTAILOR_TESSERACT";

static PROGRAM: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Makes [`Tesseract::find`] take `program` (`None`: look for it).
pub fn set_program(program: Option<PathBuf>) {
    *PROGRAM.write().unwrap_or_else(|e| e.into_inner()) = program;
}

/// The Tesseract program and its version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Tesseract {
    pub program: PathBuf,
    /// As `tesseract --version` gives it, without the `v`: `5.4.0.20240606`.
    pub version: String,
}

/// How the text of an image is laid out, for Tesseract to find it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextLayout {
    /// A page: columns, paragraphs and lines, in their order.
    Page,
    /// Labels here and there, as in a drawing: as much text as there is, in no order
    /// (`--psm 11`).
    Labels,
}

impl Tesseract {
    /// The program set with [`set_program`] or [`PROGRAM_VARIABLE`], else the first that runs
    /// of `tesseract` on the `PATH` and in the usual folders.
    pub fn find() -> Result<Self> {
        let set = PROGRAM.read().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(p) = set {
            return Self::at(&p);
        }
        if let Some(p) = std::env::var_os(PROGRAM_VARIABLE).filter(|v| !v.is_empty()) {
            return Self::at(Path::new(&p))
                .with_context(|| format!("{PROGRAM_VARIABLE} names {}", p.to_string_lossy()));
        }
        for p in candidates() {
            if let Ok(t) = Self::at(&p) {
                return Ok(t);
            }
        }
        bail!(
            "Tesseract was not found: install it ({INSTALL_URL}), or name its program with \
             {PROGRAM_VARIABLE}"
        )
    }

    /// The program `program`, if it runs and says it is Tesseract.
    pub fn at(program: &Path) -> Result<Self> {
        let out = command(program)
            .arg("--version")
            .output()
            .with_context(|| format!("cannot run {}", program.display()))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let version = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("tesseract "))
            .map(|v| v.trim().trim_start_matches('v').to_string())
            .filter(|v| !v.is_empty())
            .with_context(|| format!("{} is not Tesseract", program.display()))?;
        Ok(Self {
            program: program.to_path_buf(),
            version,
        })
    }

    /// The languages it has data for (`eng`, `por`, ..., and `osd`, which finds the
    /// orientation and the script rather than reading a language).
    pub fn languages(&self) -> Result<Vec<String>> {
        let out = command(&self.program)
            .arg("--list-langs")
            .output()
            .with_context(|| format!("cannot run {}", self.program.display()))?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut langs: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with("List of available languages"))
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect();
        if langs.is_empty() && !out.status.success() {
            bail!(
                "Tesseract cannot list its languages: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        langs.sort();
        langs.dedup();
        Ok(langs)
    }

    /// `languages` (`por+eng`, or `por, eng`), all of which it must have, joined with `+`.
    pub fn check_languages(&self, languages: &str) -> Result<String> {
        let wanted = split_languages(languages);
        if wanted.is_empty() {
            bail!("no language to read the text in");
        }
        let have = self.languages()?;
        let missing: Vec<&str> = wanted
            .iter()
            .copied()
            .filter(|l| !have.iter().any(|h| h == l))
            .collect();
        if !missing.is_empty() {
            bail!(
                "Tesseract has no data for the language(s) {} (it has {}): add their \
                 .traineddata files to its tessdata folder",
                missing.join(", "),
                have.join(", ")
            );
        }
        Ok(wanted.join("+"))
    }

    /// The hOCR of the image `image` (the bytes of a TIFF, PNG or JPEG file) at `dpi`, read in
    /// `languages`, its text laid out as `layout` says.
    pub fn hocr(
        &self,
        image: &[u8],
        languages: &str,
        dpi: Dpi,
        layout: TextLayout,
    ) -> Result<String> {
        let segmentation: &[&str] = match layout {
            TextLayout::Page => &[],
            TextLayout::Labels => &["--psm", "11"],
        };
        let mut child = command(&self.program)
            .args(["stdin", "stdout", "-l", languages, "--dpi"])
            .arg(dpi.x.max(1).to_string())
            .args(segmentation)
            // As the `hocr` configuration file would, which a folder of languages may not have.
            .args([
                "-c",
                "tessedit_create_hocr=1",
                "-c",
                "tessedit_create_txt=0",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("cannot run {}", self.program.display()))?;
        let mut stdin = child.stdin.take().context("no standard input")?;
        let (written, out) = std::thread::scope(|s| {
            let writer = s.spawn(move || stdin.write_all(image));
            let out = child.wait_with_output();
            (writer.join(), out)
        });
        let out = out.context("Tesseract stopped")?;
        if !out.status.success() {
            bail!(
                "Tesseract failed ({}): {}",
                out.status,
                last_lines(&out.stderr)
            );
        }
        if let Ok(Err(e)) = written {
            bail!("cannot give the image to Tesseract: {e}");
        }
        let hocr =
            String::from_utf8(out.stdout).context("Tesseract wrote text that is not UTF-8")?;
        if !hocr.contains("ocr_page") {
            bail!("Tesseract read no page: {}", last_lines(&out.stderr));
        }
        Ok(hocr)
    }
}

/// The last lines Tesseract wrote on its standard error, which say why it failed.
fn last_lines(stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match &lines[lines.len().saturating_sub(3)..] {
        [] => "it said nothing".into(),
        last => last.join(" / "),
    }
}

/// The languages of `s`, separated by `+`, commas or spaces, each once.
pub fn split_languages(s: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for l in s.split(|c: char| c == '+' || c == ',' || c.is_whitespace()) {
        if !l.is_empty() && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// A command running `program` without a window, with one thread.
fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.stdin(Stdio::null()).env("OMP_THREAD_LIMIT", "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: no console window flashing over the application.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Where Tesseract may be: on the `PATH`, then in the folders of its installers.
fn candidates() -> Vec<PathBuf> {
    let exe = if cfg!(windows) {
        "tesseract.exe"
    } else {
        "tesseract"
    };
    let mut out: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).map(|d| d.join(exe)).collect())
        .unwrap_or_default();
    let env_dir =
        |var: &str, rest: &str| std::env::var_os(var).map(|d| PathBuf::from(d).join(rest));
    if cfg!(windows) {
        out.extend(
            [
                env_dir("ProgramFiles", "Tesseract-OCR"),
                env_dir("ProgramFiles(x86)", "Tesseract-OCR"),
                env_dir("LOCALAPPDATA", "Programs\\Tesseract-OCR"),
                env_dir("LOCALAPPDATA", "Tesseract-OCR"),
                env_dir("USERPROFILE", "scoop\\shims"),
                env_dir("ProgramData", "chocolatey\\bin"),
            ]
            .into_iter()
            .flatten()
            .map(|d| d.join(exe)),
        );
    } else {
        out.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/opt/local/bin",
                "/usr/bin",
                "/snap/bin",
            ]
            .iter()
            .map(|d| Path::new(d).join(exe)),
        );
    }
    let mut seen = Vec::new();
    out.retain(|p| {
        p.is_file() && !seen.contains(p) && {
            seen.push(p.clone());
            true
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_lists() {
        assert_eq!(split_languages("por+eng"), ["por", "eng"]);
        assert_eq!(
            split_languages(" por, eng+por  deu "),
            ["por", "eng", "deu"]
        );
        assert!(split_languages(" + ").is_empty());
    }

    #[test]
    fn not_tesseract() {
        assert!(Tesseract::at(Path::new("no such program here")).is_err());
    }

    /// With Tesseract installed (SCANTAILOR_TESSERACT, the PATH or the usual folders), a page
    /// of text is read. Without it, nothing is checked.
    #[test]
    fn reads_a_page_when_installed() {
        let Ok(t) = Tesseract::find() else {
            eprintln!("Tesseract not found: not tried");
            return;
        };
        let langs = t.languages().unwrap();
        assert!(langs.iter().any(|l| l == "eng"), "{langs:?}");
        assert_eq!(t.check_languages("eng").unwrap(), "eng");
        assert!(t.check_languages("eng+xx_none").is_err());
        assert!(t.check_languages("").is_err());
        let png = crate::ocr::tests::text_png("HELLO WORLD 2024");
        let dpi = Dpi::square(300);
        for layout in [TextLayout::Page, TextLayout::Labels] {
            let hocr = t.hocr(&png, "eng", dpi, layout).unwrap();
            let page = crate::ocr::hocr::parse(&hocr).unwrap();
            assert_eq!(page.text().trim(), "HELLO WORLD 2024", "{hocr}");
        }
        // What is not an image is an error.
        let none = t.hocr(b"not an image", "eng", dpi, TextLayout::Page);
        assert!(none.is_err());
    }
}

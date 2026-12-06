//! Intermediate images for debugging (ScanTailor's `DebugImages`): when the environment
//! variable `SCANTAILOR_DEBUG_DIR` names a directory, the stages write PNGs of their
//! intermediate results there.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use scantailor_imageproc::{BinaryImage, GrayImage};

use crate::io::{Dpi, OutputImage, encode_png};

fn dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = PathBuf::from(std::env::var_os("SCANTAILOR_DEBUG_DIR")?);
        std::fs::create_dir_all(&d).ok()?;
        Some(d)
    })
    .as_ref()
}

pub fn enabled() -> bool {
    dir().is_some()
}

fn write(name: &str, img: OutputImage) {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let Some(d) = dir() else { return };
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = d.join(format!("{n:04}_{name}.png"));
    match encode_png(&img, Dpi::square(72)).map(|png| std::fs::write(&path, png)) {
        Ok(Ok(())) => log::debug!("debug image {}", path.display()),
        _ => log::warn!("cannot write debug image {}", path.display()),
    }
}

pub fn binary(name: &str, img: &BinaryImage) {
    if enabled() {
        write(name, OutputImage::Bilevel(img.clone()));
    }
}

pub fn gray(name: &str, img: &GrayImage) {
    if enabled() {
        write(name, OutputImage::Gray(img.clone()));
    }
}

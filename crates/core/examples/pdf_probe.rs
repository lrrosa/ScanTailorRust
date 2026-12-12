//! Reads every page of PDF files as the programs do, and tells, file by file, how many pages
//! gave their scanned image and how many were rendered, at what resolutions, and how long it
//! took: for trying the PDF input on a collection of files.
//!
//! `cargo run --release -p scantailor-core --example pdf_probe -- [--max-pages N] [--dump DIR]
//! FILE... [--list FILE]`
//!
//! A line per file, tab-separated: `OK` (every page its scan), `RND` (some pages rendered) or
//! `ERR`, then the counts, the resolutions (`r` for rendered pages), the time and the path.
//! `--list` reads the paths of a file, one a line; `--dump` writes the pages there as PNG files.
//! `RUST_LOG=info` tells why each rendered page was.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use scantailor_core::io::{OutputImage, encode_png};
use scantailor_core::pdf::read::{Pixels, load_page, page_count};

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let mut args = std::env::args().skip(1);
    let mut files = Vec::new();
    let mut max_pages = u32::MAX;
    let mut dump: Option<PathBuf> = None;
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--max-pages" => max_pages = value()?.parse().context("--max-pages")?,
            "--dump" => dump = Some(value()?.into()),
            "--list" => {
                let list = value()?;
                let text = std::fs::read_to_string(&list).with_context(|| list.clone())?;
                files.extend(text.lines().filter(|l| !l.is_empty()).map(PathBuf::from));
            }
            _ if a.starts_with("--") => bail!("unknown option {a}"),
            _ => files.push(a.into()),
        }
    }
    if files.is_empty() {
        bail!("usage: pdf_probe [--max-pages N] [--dump DIR] FILE... [--list FILE]");
    }
    if let Some(dir) = &dump {
        std::fs::create_dir_all(dir)?;
    }
    for f in &files {
        let t = Instant::now();
        let n = match page_count(f) {
            Ok(n) => n,
            Err(e) => {
                println!("ERR\t{}\t{e:#}", f.display());
                continue;
            }
        };
        let (mut scans, mut rendered, mut errors, mut color) = (0, 0, 0, 0);
        let mut dpis = BTreeMap::new();
        let mut first_error = String::new();
        for i in 1..=n.min(max_pages) {
            let p = match load_page(f, i) {
                Ok(p) => p,
                Err(e) => {
                    errors += 1;
                    if first_error.is_empty() {
                        first_error = format!("page {i}: {e:#}");
                    }
                    continue;
                }
            };
            if p.rendered {
                rendered += 1;
            } else {
                scans += 1;
            }
            if matches!(p.pixels, Pixels::Rgb(_)) {
                color += 1;
            }
            let r = if p.rendered { "r" } else { "" };
            *dpis
                .entry(format!("{r}{}x{}", p.dpi.x, p.dpi.y))
                .or_insert(0) += 1;
            if let Some(dir) = &dump {
                let stem = f.file_stem().unwrap_or_default().to_string_lossy();
                let out = match p.pixels {
                    Pixels::Rgb(c) => OutputImage::Rgb(c),
                    Pixels::Gray(g) => OutputImage::Gray(g),
                };
                std::fs::write(
                    dir.join(format!("{stem}_p{i:04}.png")),
                    encode_png(&out, p.dpi)?,
                )?;
            }
        }
        let status = if errors > 0 {
            "ERR"
        } else if rendered > 0 {
            "RND"
        } else {
            "OK"
        };
        println!(
            "{status}\t{n} pages\tscan {scans}\trendered {rendered}\terrors {errors}\t\
             color {color}\t{dpis:?}\t{:.1}s\t{}\t{first_error}",
            t.elapsed().as_secs_f64(),
            f.display()
        );
    }
    Ok(())
}

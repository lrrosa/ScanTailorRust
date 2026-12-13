//! Reads every page of comic book archives (cbz, cbr, cb7) as the programs do, and tells, file
//! by file, the format, how many pages it has and at what resolutions, and how long it took: for
//! trying the archive input on a collection of files.
//!
//! `cargo run --release -p scantailor-core --example archive_probe -- [--max-pages N] [--names]
//! FILE... [--list FILE]`
//!
//! A line per file, tab-separated: `OK` or `ERR`, the format (`solid` when a file is decoded
//! with the ones before it), the pages read, the errors, the resolutions, the time and the path,
//! then the first error. `--list` reads the paths of a file, one a line; `--names` prints the
//! pages of each archive, in order.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use scantailor_core::archive;
use scantailor_core::io::load_page;

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let mut args = std::env::args().skip(1);
    let mut files = Vec::new();
    let mut max_pages = u32::MAX;
    let mut names = false;
    while let Some(a) = args.next() {
        let mut value = || args.next().with_context(|| format!("{a} needs a value"));
        match a.as_str() {
            "--max-pages" => max_pages = value()?.parse().context("--max-pages")?,
            "--names" => names = true,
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
        bail!("usage: archive_probe [--max-pages N] [--names] FILE... [--list FILE]");
    }
    for f in &files {
        let t = Instant::now();
        let info = match archive::info(f) {
            Ok(i) => i,
            Err(e) => {
                println!("ERR\t{}\t{e:#}", f.display());
                continue;
            }
        };
        if names {
            for (i, n) in archive::page_names(f)?.iter().enumerate() {
                println!("  {:4}  {n}", i + 1);
            }
        }
        let n = info.pages;
        let (mut read, mut errors) = (0, 0);
        let mut dpis = BTreeMap::new();
        let mut first_error = String::new();
        for i in 1..=n.min(max_pages) {
            match load_page(f, Some(i)) {
                Ok(p) => {
                    read += 1;
                    let dpi = match (p.dpi_from_file, p.ignored_file_dpi) {
                        (Some(d), _) => format!("{}", d.x),
                        (None, Some(d)) => format!("{}?", d.x),
                        (None, None) => "-".into(),
                    };
                    *dpis.entry(dpi).or_insert(0) += 1;
                }
                Err(e) => {
                    errors += 1;
                    if first_error.is_empty() {
                        first_error = format!("page {i}: {e:#}");
                    }
                }
            }
        }
        let dpis: Vec<String> = dpis.iter().map(|(d, c)| format!("{d}x{c}")).collect();
        println!(
            "{}\t{:?}{}\t{read}/{n}\t{errors}\t{}\t{:.1}s\t{}\t{first_error}",
            if errors == 0 && n > 0 { "OK" } else { "ERR" },
            info.format,
            if info.solid { " solid" } else { "" },
            dpis.join(","),
            t.elapsed().as_secs_f64(),
            f.display(),
        );
    }
    Ok(())
}

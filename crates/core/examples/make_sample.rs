//! Writes a synthetic scan for trying the pipeline: an open book (two pages) with skewed
//! text, uneven lighting, a gutter shadow, a dark scanner border and some specks.
//!
//! `cargo run -p scantailor-core --example make_sample -- sample.png [dpi] [angle] [color]`

use scantailor_core::io::{OutputFormat, OutputImage, TiffCompression, save_image};
use scantailor_core::{Dpi, sample};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().map(String::as_str).unwrap_or("sample.png");
    let dpi: u32 = args.get(1).map(|s| s.parse()).transpose()?.unwrap_or(300);
    let angle: f64 = args.get(2).map(|s| s.parse()).transpose()?.unwrap_or(1.5);
    let color = args.get(3).is_some_and(|s| s == "color");
    let img = sample::spread(dpi, angle, color);
    let format = if path.to_ascii_lowercase().ends_with(".png") {
        OutputFormat::Png
    } else {
        OutputFormat::Tiff
    };
    let out = if color {
        OutputImage::Rgb(img)
    } else {
        OutputImage::Gray(img.to_gray())
    };
    save_image(
        &out,
        path.as_ref(),
        format,
        Dpi::square(dpi),
        TiffCompression::Lzw,
    )?;
    let (w, h) = out.size();
    println!("wrote {path} ({w}x{h} at {dpi} DPI, content rotated {angle} degrees)");
    Ok(())
}

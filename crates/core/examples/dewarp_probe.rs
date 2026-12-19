//! Traces the lines of text of a page as the automatic dewarping does, and draws what it found
//! over the page: the traced lines (red), the vertical bounds (blue) and the curves of the model
//! (green). For looking into the dewarping of a page.
//!
//! `cargo run --release -p scantailor-core --example dewarp_probe -- IMAGE DPI OUT.png`
//!
//! The page is taken at 200 DPI, as the output stage does, and its content box is the whole
//! image; the drawing is at 200 DPI too.

use anyhow::{Context, Result, bail};
use scantailor_core::imageproc::dewarp::builder::ModelBuilder;
use scantailor_core::imageproc::dewarp::geom::V2;
use scantailor_core::imageproc::dewarp::tracer::{Traced, trace_text_lines};
use scantailor_core::imageproc::transform::warp_gray;
use scantailor_core::imageproc::{Affine2, GrayImage, Rect};

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [path, dpi, out] = args.as_slice() else {
        bail!("usage: dewarp_probe IMAGE DPI OUT.png");
    };
    let dpi: f64 = dpi.parse().context("DPI")?;
    let img = image::open(path).with_context(|| path.clone())?.to_luma8();
    let src = GrayImage::from_raw(img.width(), img.height(), img.into_raw());
    let s = 200.0 / dpi;
    let (w, h) = (
        (src.width() as f64 * s).round() as u32,
        (src.height() as f64 * s).round() as u32,
    );
    let page = warp_gray(&src, &Affine2::scale(1.0 / s, 1.0 / s), w, h, 0xff);
    let traced = trace_text_lines(&page, Rect::of_size(w, h)).context("nothing traced")?;
    let mut rgb: Vec<[u8; 3]> = page.data().iter().map(|&v| [v / 2 + 127; 3]).collect();
    let mut put = |p: V2, c: [u8; 3]| {
        let (x, y) = (p.x.round(), p.y.round());
        if x >= 0.0 && y >= 0.0 && (x as u32) < w && (y as u32) < h {
            rgb[y as usize * w as usize + x as usize] = c;
        }
    };
    let mut draw = |line: &[V2], c: [u8; 3]| {
        for seg in line.windows(2) {
            let n = ((seg[1] - seg[0]).norm() * 2.0).ceil().max(1.0) as usize;
            for i in 0..=n {
                put(seg[0] + (seg[1] - seg[0]) * (i as f64 / n as f64), c);
            }
        }
    };
    println!("{} traced lines", traced.polylines.len());
    for line in &traced.polylines {
        draw(line, [255, 0, 0]);
    }
    let (l, r) = traced.vert_bounds;
    for b in [l, r] {
        draw(&[b.p1, b.p2], [0, 0, 255]);
    }
    let model = match traced.auto() {
        Traced::Flat(model) => {
            println!("flat");
            Some(model)
        }
        Traced::Curved(None) => {
            println!("curved, but no lines to build a model of");
            None
        }
        Traced::Curved(Some((lines, bounds))) => {
            println!("curved: {} lines for the model", lines.len());
            let mut builder = ModelBuilder::new(V2::new(0.0, 1.0));
            builder.set_vertical_bounds(bounds.0, bounds.1);
            for line in &lines {
                builder.add_horizontal_curve(line);
            }
            Some(builder.try_build_model())
        }
    };
    if let Some(model) = model {
        println!("model valid: {}", model.is_valid());
        for (name, c) in [("top", &model.top), ("bottom", &model.bottom)] {
            let p = &c.polyline;
            let show: Vec<String> = p
                .iter()
                .step_by((p.len() / 8).max(1))
                .map(|v| format!("({:.1}, {:.1})", v.x, v.y))
                .collect();
            println!("{name}: {} points {}", p.len(), show.join(" "));
            draw(p, [0, 160, 0]);
        }
    }
    let flat: Vec<u8> = rgb.into_iter().flatten().collect();
    image::RgbImage::from_raw(w, h, flat)
        .context("image")?
        .save(out)
        .with_context(|| out.clone())?;
    Ok(())
}

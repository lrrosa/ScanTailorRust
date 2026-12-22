//! Small PDF files for the tests.

use std::fmt::Write as _;

/// An image of a test PDF.
pub struct TestImage {
    pub width: u32,
    pub height: u32,
    /// `/DeviceGray`, `/DeviceRGB`, or another color space.
    pub color_space: &'static str,
    pub bits: u32,
    /// `/FlateDecode`, `/DCTDecode`, `/CCITTFaxDecode`, or none.
    pub filter: Option<&'static str>,
    pub decode_parms: Option<String>,
    /// Extra entries of the image dictionary, such as `/Decode [1 0]` or `/ImageMask true`.
    pub extra: &'static str,
    pub data: Vec<u8>,
}

/// A page of a test PDF.
pub struct TestPage {
    /// The media box size, points.
    pub size: (f64, f64),
    pub rotate: i32,
    pub images: Vec<TestImage>,
    /// The content stream; it draws the images as `/Im0`, `/Im1`, ... and may use the font
    /// `/F1` (Helvetica).
    pub content: String,
}

/// The bytes of a PDF of `pages`.
pub fn pdf(pages: &[TestPage]) -> Vec<u8> {
    build(pages, None, None)
}

/// The bytes of a PDF of `pages`, each of which shows only the part of it within `crop` (its
/// left, bottom, right and top, in points).
pub fn pdf_with_crop_box(pages: &[TestPage], crop: [f64; 4]) -> Vec<u8> {
    build(pages, None, Some(crop))
}

/// The bytes of a PDF of `pages`, each with a stamp annotation over the whole page, drawn by
/// the content stream `stamp`.
pub fn pdf_with_stamp(pages: &[TestPage], stamp: &str) -> Vec<u8> {
    build(pages, Some(stamp), None)
}

fn build(pages: &[TestPage], stamp: Option<&str>, crop: Option<[f64; 4]>) -> Vec<u8> {
    let mut objects: Vec<Vec<u8>> = Vec::new();
    // 1: catalog, 2: pages, 3: font; then for each page: the page, its content, its images,
    // and its stamp and the stamp's appearance.
    let mut kids = Vec::new();
    let mut next = 4;
    let mut page_objects = Vec::new();
    for p in pages {
        let page_id = next;
        let content_id = next + 1;
        let image_ids: Vec<usize> = (0..p.images.len()).map(|i| next + 2 + i).collect();
        next += 2 + p.images.len();
        let stamp_id = next;
        if stamp.is_some() {
            next += 2;
        }
        kids.push(format!("{page_id} 0 R"));
        let xobjects: String = image_ids
            .iter()
            .enumerate()
            .map(|(i, id)| format!("/Im{i} {id} 0 R "))
            .collect();
        let mut page = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /XObject << \
             {xobjects}>> /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R",
            p.size.0, p.size.1
        );
        if p.rotate != 0 {
            write!(page, " /Rotate {}", p.rotate).unwrap();
        }
        if let Some([left, bottom, right, top]) = crop {
            write!(page, " /CropBox [{left} {bottom} {right} {top}]").unwrap();
        }
        if stamp.is_some() {
            write!(page, " /Annots [{stamp_id} 0 R]").unwrap();
        }
        page.push_str(" >>");
        let mut objs = vec![page.into_bytes(), stream("", p.content.as_bytes())];
        for img in &p.images {
            let mut dict = format!(
                "/Type /XObject /Subtype /Image /Width {} /Height {} /BitsPerComponent {} {}",
                img.width, img.height, img.bits, img.extra
            );
            if !img.color_space.is_empty() {
                write!(dict, " /ColorSpace {}", img.color_space).unwrap();
            }
            if let Some(f) = img.filter {
                write!(dict, " /Filter {f}").unwrap();
            }
            if let Some(d) = &img.decode_parms {
                write!(dict, " /DecodeParms {d}").unwrap();
            }
            objs.push(stream(&dict, &img.data));
        }
        if let Some(content) = stamp {
            let (w, h) = p.size;
            objs.push(
                format!(
                    "<< /Type /Annot /Subtype /Stamp /Rect [0 0 {w} {h}] /AP << /N {} 0 R >> >>",
                    stamp_id + 1
                )
                .into_bytes(),
            );
            objs.push(stream(
                &format!("/Type /XObject /Subtype /Form /BBox [0 0 {w} {h}]"),
                content.as_bytes(),
            ));
        }
        page_objects.push(objs);
    }
    objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objects.push(
        format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            pages.len()
        )
        .into_bytes(),
    );
    objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    objects.extend(page_objects.into_iter().flatten());

    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for o in offsets {
        writeln!(table, "{o:010} 00000 n ").unwrap();
    }
    write!(
        table,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    )
    .unwrap();
    out.extend_from_slice(table.as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

/// The content stream that draws `/Im0` over a page of `size` points.
pub fn full_page(size: (f64, f64)) -> String {
    format!("q {} 0 0 {} 0 0 cm /Im0 Do Q", size.0, size.1)
}

/// A glyph of the text of a page, as a PDF reader finds it.
#[derive(Debug)]
pub struct TextGlyph {
    /// What its `ToUnicode` map gives.
    pub text: String,
    /// Its origin, points from the top left corner of the page.
    pub at: (f64, f64),
    /// Its height on the page (the font size), points.
    pub size: f64,
    /// Drawn in text render mode 3.
    pub invisible: bool,
}

/// The glyphs of page `page` (counted from 1) of the PDF file `path`, in the order drawn.
pub fn page_text(path: &std::path::Path, page: usize) -> Vec<TextGlyph> {
    use hayro::hayro_interpret::font::GlyphRun;
    use hayro::hayro_interpret::{
        BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps,
        InterpreterCache, InterpreterSettings, SoftMask, TransformExt, interpret_page,
    };
    use hayro::hayro_syntax::Pdf;
    use hayro::kurbo::{BezPath, Point, Rect};

    struct Collect(Vec<TextGlyph>);
    impl<'a> Device<'a> for Collect {
        fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
        fn push_clip_path(&mut self, _: &ClipPath) {}
        fn push_transparency_group(
            &mut self,
            _: f32,
            _: Option<SoftMask<'a>>,
            _: BlendMode,
            _: bool,
            _: bool,
        ) {
        }
        fn draw_glyph_run(
            &mut self,
            run: &GlyphRun<'_, 'a>,
            props: DrawProps<'a>,
            mode: &DrawMode,
        ) {
            for g in run.glyphs() {
                let t = props.transform * g.transform();
                let at = t * Point::ZERO;
                // Glyph space is in thousandths of an em.
                let up = t * Point::new(0.0, 1000.0);
                let text = match g.as_unicode() {
                    Some(hayro::hayro_interpret::hayro_cmap::BfString::Char(c)) => c.to_string(),
                    Some(hayro::hayro_interpret::hayro_cmap::BfString::String(s)) => s,
                    None => String::from("\u{0}"),
                };
                self.0.push(TextGlyph {
                    text,
                    at: (at.x, at.y),
                    size: (up - at).hypot(),
                    invisible: matches!(mode, DrawMode::Invisible),
                });
            }
        }
        fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
        fn pop_clip(&mut self) {}
        fn pop_transparency_group(&mut self) {}
    }

    let pdf = Pdf::new(std::sync::Arc::new(std::fs::read(path).unwrap())).unwrap();
    let pages = pdf.pages();
    let page = &pages[page - 1];
    let (w, h) = page.render_dimensions();
    let cache = InterpreterCache::new();
    let mut ctx = Context::new(
        page.initial_transform(true).to_kurbo(),
        Rect::new(0.0, 0.0, w as f64, h as f64),
        &cache,
        page.xref(),
        InterpreterSettings::default(),
    );
    let mut collect = Collect(Vec::new());
    interpret_page(page, &mut ctx, &mut collect);
    collect.0
}

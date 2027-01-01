//! PDF files: the pages of input PDFs are read by [`read`], and the written output pages are
//! put in one by [`write`].

pub mod info;
pub(crate) mod jbig2;
mod limits;
pub mod read;
pub(crate) mod text;
pub mod write;

#[cfg(test)]
pub(crate) mod testing;

#[cfg(test)]
mod tests {
    use scantailor_imageproc::{BinaryImage, GrayImage, RgbImage};

    use super::read::{Pixels, load_page, page_count};
    use super::write::{PdfImageCompression, PdfOptions, PdfSource, write_pdf};
    use crate::io::{Dpi, OutputFormat, OutputImage, TiffCompression, save_image};
    use crate::project::PageId;
    use crate::stages::split::SubPage;

    /// The pages of an exported PDF are read back as the output files they were made from, at
    /// their resolution: a scanned book can go through the program again.
    #[test]
    fn exported_pages_read_back() {
        let dir = std::env::temp_dir().join(format!("st-pdf-back-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bw = crate::io::tests::busy_bilevel(700, 900, 5);
        let rgb = RgbImage::from_raw(
            64,
            48,
            (0..64 * 48 * 3).map(|i| (i * 7 % 251) as u8).collect(),
        );
        let mut gray = GrayImage::new(40, 30);
        for (i, v) in gray.data_mut().iter_mut().enumerate() {
            *v = (i % 200) as u8 + 20;
        }
        let files = [
            (OutputImage::Bilevel(bw.clone()), "a.tif", 300),
            (OutputImage::Rgb(rgb.clone()), "b.tif", 200),
            (OutputImage::Gray(gray.clone()), "c.png", 150),
        ];
        let mut sources = Vec::new();
        for (i, (img, name, dpi)) in files.iter().enumerate() {
            let p = dir.join(name);
            let format = if name.ends_with("png") {
                OutputFormat::Png
            } else {
                OutputFormat::Tiff
            };
            save_image(img, &p, format, Dpi::square(*dpi), TiffCompression::G4).unwrap();
            sources.push(PdfSource {
                page: PageId {
                    image: i,
                    sub: SubPage::Single,
                },
                file: p,
                warning: None,
                ocr: Default::default(),
            });
        }
        let pdf = dir.join("book.pdf");
        let options = PdfOptions {
            image_compression: PdfImageCompression::Flate,
            ..Default::default()
        };
        write_pdf(
            &sources,
            &pdf,
            &options,
            Dpi::square(600),
            1,
            None,
            &mut |_, _, _| true,
        )
        .unwrap();

        assert_eq!(page_count(&pdf).unwrap(), 3);
        let pages: Vec<_> = (1..=3).map(|n| load_page(&pdf, n).unwrap()).collect();
        let dpis: Vec<Dpi> = pages.iter().map(|p| p.dpi).collect();
        assert_eq!(dpis, [300, 200, 150].map(Dpi::square));
        assert!(pages.iter().all(|p| !p.rendered));
        let Pixels::Gray(g) = &pages[0].pixels else {
            panic!("a black-and-white page is gray")
        };
        assert_eq!(BinaryImage::from_gray(g, 128), bw);
        let Pixels::Rgb(c) = &pages[1].pixels else {
            panic!("a color page is RGB")
        };
        assert_eq!(c, &rgb);
        let Pixels::Gray(g) = &pages[2].pixels else {
            panic!("a grayscale page is gray")
        };
        assert_eq!(g, &gray);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A mixed page (text in pure black and white, a picture in other tones) goes in as two
    /// layers, the picture cut to its box and the text as a mask: with Flate it reads back as
    /// it was; with JPEG it is smaller than as one image, and its text stays pure black.
    #[test]
    fn mixed_pages_go_in_as_two_layers() {
        let dir = std::env::temp_dir().join(format!("st-pdf-mrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (900u32, 1200u32);
        let text = crate::io::tests::busy_bilevel(w, h, 7);
        let mut gray = GrayImage::from_raw(
            w,
            h,
            text.to_bytes()
                .iter()
                .map(|&b| if b == 1 { 0 } else { 255 })
                .collect(),
        );
        let picture = (500..850, 100..400);
        for y in picture.1.clone() {
            for x in picture.0.clone() {
                gray.set(x, y, (1 + (x * 3 + y * 5) % 253) as u8);
            }
        }
        let rgb = RgbImage::from_raw(
            w,
            h,
            gray.data()
                .iter()
                .enumerate()
                .flat_map(|(i, &v)| {
                    let (x, y) = (i as u32 % w, i as u32 / w);
                    if picture.0.contains(&x) && picture.1.contains(&y) {
                        [v, v / 2 + 1, 255 - v]
                    } else {
                        [v; 3]
                    }
                })
                .collect(),
        );
        let mut sources = Vec::new();
        for (i, img) in [
            OutputImage::Gray(gray.clone()),
            OutputImage::Rgb(rgb.clone()),
        ]
        .iter()
        .enumerate()
        {
            let p = dir.join(format!("{i}.png"));
            save_image(
                img,
                &p,
                OutputFormat::Png,
                Dpi::square(300),
                TiffCompression::Lzw,
            )
            .unwrap();
            sources.push(PdfSource {
                page: PageId {
                    image: i,
                    sub: SubPage::Single,
                },
                file: p,
                warning: None,
                ocr: Default::default(),
            });
        }
        let export = |compression, name: &str| {
            let pdf = dir.join(name);
            let options = PdfOptions {
                image_compression: compression,
                ..Default::default()
            };
            let r = write_pdf(
                &sources,
                &pdf,
                &options,
                Dpi::square(300),
                1,
                None,
                &mut |_, _, _| true,
            )
            .unwrap();
            (pdf, r)
        };
        let (pdf, report) = export(PdfImageCompression::Flate, "flate.pdf");
        let encodings: Vec<&str> = report.pages.iter().map(|p| p.encoding).collect();
        assert_eq!(encodings, ["flate+jbig2", "flate+jbig2"]);
        // A page of two images is rendered, in RGB.
        let rgb_of = |pdf: &std::path::Path, n| match load_page(pdf, n).unwrap() {
            p if p.dpi != Dpi::square(300) => panic!("{:?}", p.dpi),
            p => match p.pixels {
                Pixels::Rgb(c) => c,
                Pixels::Gray(g) => RgbImage::from_raw(
                    g.width(),
                    g.height(),
                    g.data().iter().flat_map(|&v| [v; 3]).collect(),
                ),
            },
        };
        let differ = |a: &RgbImage, b: &RgbImage| {
            a.data()
                .iter()
                .zip(b.data())
                .filter(|(x, y)| x != y)
                .count()
        };
        let back = rgb_of(&pdf, 1);
        let g = back.to_gray();
        let bad: Vec<(u32, u32, u8, u8)> = (0..w * h)
            .filter(|&i| g.data()[i as usize] != gray.data()[i as usize])
            .map(|i| (i % w, i / w, g.data()[i as usize], gray.data()[i as usize]))
            .collect();
        // The renderer smears the edges of an image by a pixel; the rest is as it was.
        let edge = |&(x, y, _, _): &(u32, u32, u8, u8)| {
            [499, 500, 849, 850].contains(&x) || [99, 100, 399, 400].contains(&y)
        };
        assert!(bad.iter().all(edge), "{:?}", bad.iter().find(|b| !edge(b)));
        let back = rgb_of(&pdf, 2);
        assert!(
            differ(&back, &rgb) <= 3 * bad.len(),
            "{}",
            differ(&back, &rgb)
        );

        let (pdf, report) = export(PdfImageCompression::Jpeg, "jpeg.pdf");
        assert_eq!(report.pages[0].encoding, "jpeg+jbig2");
        let mut one = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut one, 85)
            .encode(gray.data(), w, h, image::ExtendedColorType::L8)
            .unwrap();
        assert!(
            report.pages[0].bytes * 2 < one.len() as u64,
            "{} {}",
            report.pages[0].bytes,
            one.len()
        );
        // The text is pure black where it was, and the paper outside the picture pure white.
        let g = rgb_of(&pdf, 1).to_gray();
        let outside = |i: usize| {
            let (x, y) = (i as u32 % w, i as u32 / w);
            !(498..852).contains(&x) || !(98..402).contains(&y)
        };
        assert!(
            gray.data()
                .iter()
                .zip(g.data())
                .enumerate()
                .all(|(i, (&a, &b))| { (a != 0 || b == 0) && (!outside(i) || a == b) })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A page of text in a few colors goes in as a mask for each, and reads back as it was.
    #[test]
    fn pages_of_a_few_colors_go_in_as_masks() {
        let dir = std::env::temp_dir().join(format!("st-pdf-masks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (900u32, 1200u32);
        let text = crate::io::tests::busy_bilevel(w, h, 3);
        let rgb = RgbImage::from_raw(
            w,
            h,
            text.to_bytes()
                .iter()
                .enumerate()
                .flat_map(|(i, &b)| match (b, i as u32 / w) {
                    (0, _) => [255; 3],
                    (_, y) if y < 300 => [30, 40, 170],
                    (_, y) if y < 600 => [200, 30, 30],
                    _ => [0; 3],
                })
                .collect(),
        );
        let p = dir.join("0.png");
        save_image(
            &OutputImage::Rgb(rgb.clone()),
            &p,
            OutputFormat::Png,
            Dpi::square(300),
            TiffCompression::Lzw,
        )
        .unwrap();
        let sources = [PdfSource {
            page: PageId {
                image: 0,
                sub: SubPage::Single,
            },
            file: p,
            warning: None,
            ocr: Default::default(),
        }];
        let pdf = dir.join("masks.pdf");
        let report = write_pdf(
            &sources,
            &pdf,
            &PdfOptions::default(),
            Dpi::square(300),
            1,
            None,
            &mut |_, _, _| true,
        )
        .unwrap();
        assert_eq!(report.pages[0].encoding, "jbig2_colors");
        let Pixels::Rgb(back) = load_page(&pdf, 1).unwrap().pixels else {
            panic!("a page of two images is rendered in RGB")
        };
        let bad: Vec<_> = (0..w * h)
            .filter(|&i| back.get(i % w, i / w) != rgb.get(i % w, i / w))
            .map(|i| (i % w, i / w, back.get(i % w, i / w), rgb.get(i % w, i / w)))
            .collect();
        // hayro smears the edges of an image by a pixel (Ghostscript does not): here the
        // boxes of the colors, which meet at rows 300 and 600.
        assert!(
            bad.iter().all(|b| [299, 300, 599, 600].contains(&b.1)),
            "{:?}",
            bad.iter().find(|b| ![299, 300, 599, 600].contains(&b.1))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads a line of two words on each page, from the top left corner of the image down to
    /// a third of its height; the text of `c.png` cannot be read, and that of `b.tif` was kept.
    struct FakeOcr;

    impl crate::ocr::Recognizer for FakeOcr {
        fn recognize(
            &self,
            path: &std::path::Path,
            _dpi: Dpi,
            _settings: &crate::ocr::OcrSettings,
        ) -> anyhow::Result<crate::ocr::Recognized> {
            use crate::ocr::{OcrLine, OcrPage, OcrWord};
            anyhow::ensure!(!path.ends_with("c.png"), "no text here");
            let (w, h) = image::image_dimensions(path)?;
            let (w, h) = (w as f64, h as f64);
            let word = |x0: f64, x1: f64, text: &str| OcrWord {
                bbox: [x0, 0.0, x1, h / 3.0],
                text: text.into(),
                confidence: Some(90.0),
            };
            Ok(crate::ocr::Recognized {
                page: OcrPage {
                    width: w,
                    height: h,
                    lines: vec![OcrLine {
                        bbox: [0.0, 0.0, w, h / 3.0],
                        size: h / 3.0,
                        words: vec![word(0.0, w * 0.4, "Olá"), word(w * 0.5, w, "mundo")],
                        ..Default::default()
                    }],
                },
                drawings: 0,
                cached: path.ends_with("b.tif"),
            })
        }

        fn engine(&self) -> String {
            "Fake 1".into()
        }

        fn languages(&self) -> String {
            "por".into()
        }
    }

    /// With OCR, the text of each page is over its image, invisible, where the image shows
    /// it, and readers find it; the pages still read back as their images.
    #[test]
    fn searchable_pages() {
        use super::testing::page_text;
        use super::write::PdfStep;
        let dir = std::env::temp_dir().join(format!("st-pdf-ocr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bw = crate::io::tests::busy_bilevel(600, 900, 2);
        let rgb = RgbImage::from_raw(60, 90, vec![200; 60 * 90 * 3]);
        let gray = GrayImage::from_raw(60, 90, vec![180; 60 * 90]);
        let files = [
            (OutputImage::Bilevel(bw), "a.tif", 300),
            (OutputImage::Rgb(rgb), "b.tif", 30),
            (OutputImage::Gray(gray), "c.png", 30),
        ];
        let mut sources = Vec::new();
        for (i, (img, name, dpi)) in files.iter().enumerate() {
            let p = dir.join(name);
            let format = if name.ends_with("png") {
                OutputFormat::Png
            } else {
                OutputFormat::Tiff
            };
            save_image(img, &p, format, Dpi::square(*dpi), TiffCompression::G4).unwrap();
            sources.push(PdfSource {
                page: PageId {
                    image: i,
                    sub: SubPage::Single,
                },
                file: p,
                warning: None,
                ocr: Default::default(),
            });
        }
        let pdf = dir.join("book.pdf");
        let mut steps = Vec::new();
        let report = write_pdf(
            &sources,
            &pdf,
            &PdfOptions::default(),
            Dpi::square(600),
            1,
            Some(&FakeOcr),
            &mut |step, done, total| {
                steps.push((step, done, total));
                true
            },
        )
        .unwrap();
        // A PDF without a title has none, and the language its text was read in.
        let says = |pdf: &std::path::Path, what: &str| {
            let bytes = std::fs::read(pdf).unwrap();
            bytes.windows(what.len()).any(|w| w == what.as_bytes())
        };
        assert!(says(&pdf, " /Lang (pt) >>") && !says(&pdf, "/Title"));
        let recognizing: Vec<_> = steps
            .iter()
            .take_while(|s| s.0 == PdfStep::Recognizing)
            .map(|s| s.1)
            .collect();
        assert_eq!(recognizing, [0, 1, 2, 3]);
        assert_eq!(steps.last(), Some(&(PdfStep::Writing, 3, 3)));
        let sum = report.ocr.as_ref().unwrap();
        assert_eq!(sum.engine, "Fake 1");
        assert_eq!(sum.languages, "por");
        assert_eq!(
            (sum.recognized, sum.cached, sum.failed, sum.words),
            (1, 1, 1, 4)
        );
        let ocr: Vec<_> = report
            .pages
            .iter()
            .map(|p| p.ocr.clone().unwrap())
            .collect();
        assert_eq!((ocr[0].words, ocr[0].cached), (2, false));
        assert_eq!((ocr[1].words, ocr[1].cached), (2, true));
        assert!(ocr[2].error.as_ref().unwrap().contains("no text here"));

        // Words that are not sure enough are left out of the PDF, and counted.
        let options = PdfOptions {
            ocr_min_confidence: 91,
            title: Some("Manual (técnico)".into()),
            author: Some(" A. \n Author ".into()),
            language: Some("pt_br".into()),
            ..Default::default()
        };
        let strict = dir.join("strict.pdf");
        let dpi = Dpi::square(600);
        let ocr_of = Some(&FakeOcr as &dyn crate::ocr::Recognizer);
        let report = write_pdf(
            &sources,
            &strict,
            &options,
            dpi,
            1,
            ocr_of,
            &mut |_, _, _| true,
        );
        let report = report.unwrap();
        let sum = report.ocr.as_ref().unwrap();
        assert_eq!((sum.words, sum.dropped_words, sum.unsure_words), (0, 4, 0));
        assert_eq!(report.pages[0].ocr.as_ref().unwrap().dropped_words, 2);
        assert!(page_text(&strict, 1).is_empty());
        assert!(says(
            &strict,
            "/Title <FEFF004D0061006E00750061006C00200028007400E9"
        ));
        assert!(says(&strict, "/Author (A. Author) /Producer "));
        assert!(says(
            &strict,
            " /Lang (pt-BR) /ViewerPreferences << /DisplayDocTitle true >> >>"
        ));
        let wrong = PdfOptions {
            language: Some("português".into()),
            ..Default::default()
        };
        assert!(wrong.check().is_err() && options.check().is_ok());

        // Pages of 144 x 216 points: the line 72 points high, its baseline 72 points down.
        for n in [1, 2] {
            let glyphs = page_text(&pdf, n);
            let text: String = glyphs.iter().map(|g| g.text.as_str()).collect();
            assert_eq!(text, "Olá mundo");
            assert!(glyphs.iter().all(|g| g.invisible));
            assert!((glyphs[0].at.0).abs() < 0.01 && (glyphs[0].at.1 - 72.0).abs() < 0.01);
            assert!((glyphs[4].at.0 - 72.0).abs() < 0.01, "{:?}", glyphs[4]);
            assert!(
                glyphs.iter().all(|g| (g.size - 72.0).abs() < 0.01),
                "{glyphs:?}"
            );
        }
        assert!(page_text(&pdf, 3).is_empty());
        let pages: Vec<_> = (1..=3).map(|n| load_page(&pdf, n).unwrap()).collect();
        assert!(pages.iter().all(|p| !p.rendered), "still scans");

        // Stopped while reading the text: no file.
        let stopped = dir.join("stopped.pdf");
        let r = write_pdf(
            &sources,
            &stopped,
            &PdfOptions::default(),
            Dpi::square(600),
            1,
            Some(&FakeOcr),
            &mut |step, done, _| step == PdfStep::Recognizing && done < 1,
        );
        assert!(r.unwrap_err().is::<super::write::Cancelled>());
        assert!(!stopped.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

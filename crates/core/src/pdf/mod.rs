//! PDF files: the pages of input PDFs are read by [`read`], and the written output pages are
//! put in one by [`write`].

pub(crate) mod jbig2;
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

    /// Reads a line of two words on each page, from the top left corner of the image down to
    /// a third of its height; the text of `c.png` cannot be read, and that of `b.tif` was kept.
    struct FakeOcr;

    impl crate::ocr::Recognizer for FakeOcr {
        fn recognize(
            &self,
            path: &std::path::Path,
            _dpi: Dpi,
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
                        slope: 0.0,
                        offset: 0.0,
                        size: h / 3.0,
                        words: vec![word(0.0, w * 0.4, "Olá"), word(w * 0.5, w, "mundo")],
                    }],
                },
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

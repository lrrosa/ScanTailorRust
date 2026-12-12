//! PDF files: the pages of input PDFs are read by [`read`], and the written output pages are
//! put in one by [`write`].

pub mod read;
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
            &mut |_, _| true,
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
}

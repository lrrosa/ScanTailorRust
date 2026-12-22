//! 8-bit grayscale and 24-bit RGB images (stand-ins for `GrayImage` and `QImage`).

use crate::binary::BinaryImage;
use crate::geom::Rect;

#[derive(Clone, PartialEq, Eq)]
pub struct GrayImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl std::fmt::Debug for GrayImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "GrayImage({}x{})", self.width, self.height)
    }
}

impl GrayImage {
    /// A black image.
    pub fn new(width: u32, height: u32) -> Self {
        Self::filled(width, height, 0)
    }

    pub fn filled(width: u32, height: u32, value: u8) -> Self {
        Self {
            width,
            height,
            data: vec![value; width as usize * height as usize],
        }
    }

    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Self {
        assert_eq!(
            data.len(),
            width as usize * height as usize,
            "gray buffer size mismatch"
        );
        Self {
            width,
            height,
            data,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn rect(&self) -> Rect {
        Rect::of_size(self.width, self.height)
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.data[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn set(&mut self, x: u32, y: u32, v: u8) {
        let w = self.width as usize;
        self.data[y as usize * w + x as usize] = v;
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.width as usize;
        &self.data[y as usize * w..(y as usize + 1) * w]
    }

    pub fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let w = self.width as usize;
        &mut self.data[y as usize * w..(y as usize + 1) * w]
    }

    pub fn histogram(&self) -> [u32; 256] {
        let mut h = [0u32; 256];
        for &v in &self.data {
            h[v as usize] += 1;
        }
        h
    }

    /// Histogram of the pixels that are black in `mask` (`GrayscaleHistogram(img, mask)`).
    pub fn histogram_masked(&self, mask: &BinaryImage) -> [u32; 256] {
        assert_eq!(self.size(), mask.size());
        let mut h = [0u32; 256];
        for y in 0..self.height {
            let row = self.row(y);
            let line = mask.line(y);
            for (x, &v) in row.iter().enumerate() {
                if line[x >> 5] & ((1u32 << 31) >> (x & 31)) != 0 {
                    h[v as usize] += 1;
                }
            }
        }
        h
    }

    pub fn darkest(&self) -> u8 {
        self.data.iter().copied().min().unwrap_or(255)
    }

    pub fn crop(&self, rect: Rect, outside: u8) -> GrayImage {
        let mut out = GrayImage::filled(rect.w.max(0) as u32, rect.h.max(0) as u32, outside);
        let r = rect.intersect(&self.rect());
        for y in r.y..r.bottom() {
            let src = &self.row(y as u32)[r.x as usize..r.right() as usize];
            let dx = (r.x - rect.x) as usize;
            out.row_mut((y - rect.y) as u32)[dx..dx + src.len()].copy_from_slice(src);
        }
        out
    }
}

/// 24-bit RGB image, 3 bytes per pixel, no row padding.
#[derive(Clone, PartialEq, Eq)]
pub struct RgbImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl std::fmt::Debug for RgbImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RgbImage({}x{})", self.width, self.height)
    }
}

impl RgbImage {
    pub fn filled(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        let mut data = Vec::with_capacity(width as usize * height as usize * 3);
        for _ in 0..width as usize * height as usize {
            data.extend_from_slice(&rgb);
        }
        Self {
            width,
            height,
            data,
        }
    }

    pub fn from_raw(width: u32, height: u32, data: Vec<u8>) -> Self {
        assert_eq!(
            data.len(),
            width as usize * height as usize * 3,
            "rgb buffer size mismatch"
        );
        Self {
            width,
            height,
            data,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn get(&self, x: u32, y: u32) -> [u8; 3] {
        let i = (y as usize * self.width as usize + x as usize) * 3;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }

    pub fn row(&self, y: u32) -> &[u8] {
        let w = self.width as usize * 3;
        &self.data[y as usize * w..(y as usize + 1) * w]
    }

    pub fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let w = self.width as usize * 3;
        &mut self.data[y as usize * w..(y as usize + 1) * w]
    }

    /// Copy of the part of the image inside `rect` (clipped to the image).
    pub fn crop(&self, rect: Rect) -> RgbImage {
        let r = rect.intersect(&Rect::of_size(self.width, self.height));
        let (w, h) = (r.w.max(0) as u32, r.h.max(0) as u32);
        let row = r.x.max(0) as usize * 3..(r.x.max(0) as usize + w as usize) * 3;
        let data = (0..h)
            .flat_map(|y| &self.row(r.y as u32 + y)[row.clone()])
            .copied()
            .collect();
        RgbImage::from_raw(w, h, data)
    }

    /// Converts to grayscale with Qt's `qGray()` weights, as ScanTailor's `toGrayscale()` does.
    pub fn to_gray(&self) -> GrayImage {
        let data = self
            .data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|p| qgray(p[0], p[1], p[2]))
            .collect();
        GrayImage::from_raw(self.width, self.height, data)
    }

    /// True if all pixels have R == G == B.
    pub fn is_grayscale(&self) -> bool {
        self.data
            .as_chunks::<3>()
            .0
            .iter()
            .all(|p| p[0] == p[1] && p[1] == p[2])
    }
}

/// Qt's `qGray()`: (r*11 + g*16 + b*5) / 32.
#[inline]
pub fn qgray(r: u8, g: u8, b: u8) -> u8 {
    ((r as u32 * 11 + g as u32 * 16 + b as u32 * 5) / 32) as u8
}

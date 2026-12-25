//! TIFF input: the pages of a file, and their images, of the kinds that scanners, fax programs
//! and image editors write.
//!
//! The decoders (`image`, and `tiff` under it) read the first image of a file, and only some
//! kinds of them. The page wanted is given to them as the only image of another file, which
//! exists only while it is read: a new directory followed by the bytes of the file itself
//! ([`Framed`]), or by its strips or tiles uncompressed when they are of a compression that the
//! decoders do not have (CCITT Huffman and Group 3, LZMA, and LZW in tiles, on which `tiff`
//! fails). The indexes of a palette, gray levels of 2 and 4 bits, colors with an opacity or
//! something else after them, and luminance with chrominance are read as they are stored, and
//! turned into gray levels and colors here.

use std::collections::HashSet;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};

use anyhow::{Context, Result, anyhow, bail};
use tiff::decoder::DecodingResult;

use crate::decode::{self, Pixels};
use crate::io::Dpi;
use crate::memory;

const NEW_SUBFILE_TYPE: u16 = 254;
const SUBFILE_TYPE: u16 = 255;
const WIDTH: u16 = 256;
const LENGTH: u16 = 257;
const BITS_PER_SAMPLE: u16 = 258;
const COMPRESSION: u16 = 259;
const PHOTOMETRIC: u16 = 262;
const FILL_ORDER: u16 = 266;
const STRIP_OFFSETS: u16 = 273;
const SAMPLES_PER_PIXEL: u16 = 277;
const ROWS_PER_STRIP: u16 = 278;
const STRIP_BYTE_COUNTS: u16 = 279;
const X_RESOLUTION: u16 = 282;
const Y_RESOLUTION: u16 = 283;
const PLANAR: u16 = 284;
const T4_OPTIONS: u16 = 292;
const RESOLUTION_UNIT: u16 = 296;
const PREDICTOR: u16 = 317;
const COLOR_MAP: u16 = 320;
const TILE_WIDTH: u16 = 322;
const TILE_LENGTH: u16 = 323;
const TILE_OFFSETS: u16 = 324;
const TILE_BYTE_COUNTS: u16 = 325;
const EXTRA_SAMPLES: u16 = 338;
const SAMPLE_FORMAT: u16 = 339;
const JPEG_TABLES: u16 = 347;
const YCBCR_SUBSAMPLING: u16 = 530;

/// The tags that the decoders need as they are; the others are written anew or left out.
const COPIED: [u16; 14] = [
    WIDTH,
    LENGTH,
    BITS_PER_SAMPLE,
    SAMPLES_PER_PIXEL,
    ROWS_PER_STRIP,
    PLANAR,
    PREDICTOR,
    TILE_WIDTH,
    TILE_LENGTH,
    EXTRA_SAMPLES,
    SAMPLE_FORMAT,
    JPEG_TABLES,
    YCBCR_SUBSAMPLING,
    COMPRESSION,
];

/// Values of `Compression`.
const UNCOMPRESSED: u64 = 1;
const CCITT_HUFFMAN: u64 = 2;
const CCITT_GROUP_3: u64 = 3;
const CCITT_GROUP_4: u64 = 4;
const LZW: u64 = 5;
const OLD_JPEG: u64 = 6;
const JPEG: u64 = 7;
const LZMA: u64 = 34925;

/// Values of `PhotometricInterpretation`.
const WHITE_IS_ZERO: u64 = 0;
const BLACK_IS_ZERO: u64 = 1;
const RGB: u64 = 2;
const PALETTE: u64 = 3;
const YCBCR: u64 = 6;

/// More image directories than this are taken for a damaged file.
const MAX_PAGES: usize = 100_000;

/// More entries than this in a directory are passed over.
const MAX_ENTRIES: u64 = 4096;

/// The most bytes that the value of a tag may take: the places of the tiles of a very large
/// image are some megabytes.
const MAX_VALUE: u64 = 256 << 20;

/// Whether a file starts as a TIFF, classic or BigTIFF.
pub(crate) fn is_tiff(start: &[u8]) -> bool {
    matches!(
        start.get(..4),
        Some(b"II*\0" | b"MM\0*" | b"II+\0" | b"MM\0+")
    )
}

/// A TIFF file.
pub(crate) struct TiffFile<R> {
    inner: R,
    big_endian: bool,
    /// BigTIFF: 64-bit offsets.
    big: bool,
    /// The offset of the first image directory.
    first: u64,
}

/// A tag of an image directory.
#[derive(Clone, Debug)]
struct Entry {
    tag: u16,
    kind: u16,
    count: u64,
    /// The value if it fits (4 bytes, or 8 in a BigTIFF), else its offset.
    field: [u8; 8],
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl<R: Read + Seek> TiffFile<R> {
    pub(crate) fn new(mut inner: R) -> Result<Self> {
        let not_tiff = || anyhow!("not a TIFF file");
        let mut head = [0u8; 16];
        inner.rewind()?;
        inner.read_exact(&mut head[..8]).map_err(|_| not_tiff())?;
        if !is_tiff(&head) {
            return Err(not_tiff());
        }
        let big = head[2] == 43 || head[3] == 43;
        if big {
            inner.read_exact(&mut head[8..])?;
        }
        let mut file = Self {
            inner,
            big_endian: head[0] == b'M',
            big,
            first: 0,
        };
        file.first = file.offset(&head[if big { 8 } else { 4 }..]);
        Ok(file)
    }

    fn u16(&self, b: &[u8]) -> u16 {
        let b = [b[0], b[1]];
        match self.big_endian {
            true => u16::from_be_bytes(b),
            false => u16::from_le_bytes(b),
        }
    }

    fn u32(&self, b: &[u8]) -> u32 {
        let b = [b[0], b[1], b[2], b[3]];
        match self.big_endian {
            true => u32::from_be_bytes(b),
            false => u32::from_le_bytes(b),
        }
    }

    fn u64(&self, b: &[u8]) -> u64 {
        let b = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
        match self.big_endian {
            true => u64::from_be_bytes(b),
            false => u64::from_le_bytes(b),
        }
    }

    fn offset(&self, b: &[u8]) -> u64 {
        match self.big {
            true => self.u64(b),
            false => self.u32(b).into(),
        }
    }

    /// The tags of the image directory at `at`, and the offset of the next one.
    fn directory(&mut self, at: u64) -> io::Result<(Vec<Entry>, u64)> {
        let (count_len, entry_len, offset_len) = if self.big { (8, 20, 8) } else { (2, 12, 4) };
        self.inner.seek(SeekFrom::Start(at))?;
        let mut n = [0u8; 8];
        self.inner.read_exact(&mut n[..count_len])?;
        let n = if self.big {
            self.u64(&n)
        } else {
            self.u16(&n).into()
        };
        let mut raw = vec![0u8; n.min(MAX_ENTRIES) as usize * entry_len];
        self.inner.read_exact(&mut raw)?;
        if n > MAX_ENTRIES {
            // A damaged count may be any number: past the end of the file, it ends the chain.
            let rest = (n - MAX_ENTRIES)
                .checked_mul(entry_len as u64)
                .and_then(|s| i64::try_from(s).ok())
                .ok_or_else(|| invalid("too many entries"))?;
            self.inner.seek(SeekFrom::Current(rest))?;
        }
        let mut next = [0u8; 8];
        self.inner.read_exact(&mut next[..offset_len])?;
        let entries = raw
            .chunks_exact(entry_len)
            .map(|e| {
                let mut field = [0u8; 8];
                field[..offset_len].copy_from_slice(&e[entry_len - offset_len..]);
                Entry {
                    tag: self.u16(e),
                    kind: self.u16(&e[2..]),
                    count: match self.big {
                        true => self.u64(&e[4..]),
                        false => self.u32(&e[4..]).into(),
                    },
                    field,
                }
            })
            .collect();
        Ok((entries, self.offset(&next)))
    }

    /// The bytes of the value of a tag, in the byte order of the file.
    fn value(&mut self, e: &Entry) -> io::Result<Vec<u8>> {
        let size = match e.kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 | 16..=18 => 8,
            _ => return Err(invalid("a tag of an unknown type")),
        };
        let len = e
            .count
            .checked_mul(size)
            .filter(|&n| n <= MAX_VALUE)
            .ok_or_else(|| invalid("a tag with too many values"))?;
        if len <= if self.big { 8 } else { 4 } {
            return Ok(e.field[..len as usize].to_vec());
        }
        let at = self.offset(&e.field);
        self.read_at(at, len)
    }

    /// `len` bytes of the file, which takes no more memory than there is of the file.
    fn read_at(&mut self, at: u64, len: u64) -> io::Result<Vec<u8>> {
        self.inner.seek(SeekFrom::Start(at))?;
        let mut data = Vec::new();
        self.inner.by_ref().take(len).read_to_end(&mut data)?;
        if (data.len() as u64) < len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(data)
    }

    /// The numbers of the value of a tag, if they are whole and not negative.
    fn numbers(&mut self, e: &Entry) -> io::Result<Vec<u64>> {
        let v = self.value(e)?;
        match e.kind {
            1 | 7 => Ok(v.iter().map(|&b| b.into()).collect()),
            3 => {
                let v = v.as_chunks::<2>().0;
                Ok(v.iter().map(|b| self.u16(b).into()).collect())
            }
            4 | 13 => {
                let v = v.as_chunks::<4>().0;
                Ok(v.iter().map(|b| self.u32(b).into()).collect())
            }
            16 | 18 => {
                let v = v.as_chunks::<8>().0;
                Ok(v.iter().map(|b| self.u64(b)).collect())
            }
            _ => Err(invalid("a tag of the wrong type")),
        }
    }

    /// The first number of the value of a tag, of any type.
    fn real(&mut self, e: &Entry) -> Option<f64> {
        let v = self.value(e).ok()?;
        let quotient = |n: f64, d: f64| (d != 0.0).then_some(n / d);
        match e.kind {
            5 => {
                let (n, d) = (v.get(..4)?, v.get(4..8)?);
                quotient(self.u32(n).into(), self.u32(d).into())
            }
            10 => {
                let (n, d) = (v.get(..4)?, v.get(4..8)?);
                quotient((self.u32(n) as i32).into(), (self.u32(d) as i32).into())
            }
            11 => Some(f32::from_bits(self.u32(v.get(..4)?)).into()),
            12 => Some(f64::from_bits(self.u64(v.get(..8)?))),
            _ => Some(*self.numbers(e).ok()?.first()? as f64),
        }
    }

    /// Whether the image of a directory is not a page: a copy of another at a lower resolution
    /// (a thumbnail), or the mask of another.
    fn is_auxiliary(&mut self, entries: &[Entry]) -> bool {
        let mut number = |tag: u16| {
            let e = entries.iter().find(|e| e.tag == tag)?;
            self.numbers(e).ok()?.first().copied()
        };
        // Bits 0 and 2 of the tag of today, or value 2 of the one before it.
        number(NEW_SUBFILE_TYPE).is_some_and(|v| v & 5 != 0) || number(SUBFILE_TYPE) == Some(2)
    }

    /// The offsets of the image directories of the pages: without those of the thumbnails and
    /// masks, unless the file has nothing else.
    pub(crate) fn pages(&mut self) -> Result<Vec<u64>> {
        let mut pages = Vec::new();
        let mut seen = HashSet::new();
        let mut next = self.first;
        while next != 0 && seen.insert(next) && seen.len() <= MAX_PAGES {
            // A damaged chain ends the pages found so far.
            let Ok((entries, after)) = self.directory(next) else {
                if seen.len() == 1 {
                    bail!("the TIFF file is damaged");
                }
                break;
            };
            if !self.is_auxiliary(&entries) {
                pages.push(next);
            }
            next = after;
        }
        if pages.is_empty() && self.first != 0 {
            pages.push(self.first);
        }
        Ok(pages)
    }

    /// The image of the directory at `at` (one of [`TiffFile::pages`]).
    pub(crate) fn page(mut self, at: u64) -> Result<TiffImage<R>> {
        let (entries, _) = self.directory(at).context("the TIFF file is damaged")?;
        Ok(TiffImage {
            file: self,
            entries,
        })
    }

    pub(crate) fn first_page(mut self) -> Result<TiffImage<R>> {
        let pages = self.pages()?;
        let first = *pages
            .first()
            .ok_or_else(|| anyhow!("the TIFF file has no images"))?;
        self.page(first)
    }
}

/// An image of a TIFF file.
pub(crate) struct TiffImage<R> {
    file: TiffFile<R>,
    entries: Vec<Entry>,
}

/// How the pixels of an image are stored.
struct Layout {
    width: u32,
    height: u32,
    bits: u64,
    samples: u64,
    /// A plane per sample, rather than all the samples of a pixel together.
    planar: bool,
    tiled: bool,
    /// The size of its strips or tiles.
    chunk: (u64, u64),
}

impl Layout {
    /// The samples that each strip or tile has of a pixel.
    fn chunk_samples(&self) -> u64 {
        if self.planar { 1 } else { self.samples }
    }

    /// The size in bytes of the rows of a strip or tile, uncompressed.
    fn row_bytes(&self) -> u64 {
        self.chunk
            .0
            .saturating_mul(self.chunk_samples())
            .saturating_mul(self.bits)
            .div_ceil(8)
    }

    /// The number of strips or tiles across the image, down, and of planes.
    fn grid(&self) -> [u64; 3] {
        [
            u64::from(self.width).div_ceil(self.chunk.0),
            u64::from(self.height).div_ceil(self.chunk.1),
            if self.planar { self.samples } else { 1 },
        ]
    }

    fn chunk_count(&self) -> u64 {
        let [across, down, planes] = self.grid();
        across.saturating_mul(down).saturating_mul(planes)
    }

    /// The number of rows of strip or tile `i`: the last strip has those that are left, and the
    /// last tiles all of them.
    fn chunk_rows(&self, i: u64) -> u64 {
        let [_, down, _] = self.grid();
        match self.tiled {
            true => self.chunk.1,
            false => self
                .chunk
                .1
                .min(u64::from(self.height) - (i % down) * self.chunk.1),
        }
    }
}

impl<R: Read + Seek> TiffImage<R> {
    fn entry(&self, tag: u16) -> Option<Entry> {
        self.entries.iter().find(|e| e.tag == tag).cloned()
    }

    /// The numbers of a tag; `None` if the image does not have it.
    fn numbers(&mut self, tag: u16) -> Result<Option<Vec<u64>>> {
        let Some(e) = self.entry(tag) else {
            return Ok(None);
        };
        let v = self
            .file
            .numbers(&e)
            .with_context(|| format!("cannot read tag {tag} of the TIFF file"))?;
        Ok(Some(v))
    }

    fn number(&mut self, tag: u16) -> Result<Option<u64>> {
        Ok(self.numbers(tag)?.and_then(|v| v.first().copied()))
    }

    /// The resolution of the image, if the file has one.
    pub(crate) fn dpi(&mut self) -> Option<Dpi> {
        let factor = match self.number(RESOLUTION_UNIT).ok().flatten().unwrap_or(2) {
            2 => 1.0,  // inch
            3 => 2.54, // centimeter
            _ => return None,
        };
        let mut axis = |tag: u16| {
            let e = self.entry(tag)?;
            Some((self.file.real(&e)? * factor).round() as u32)
        };
        let x = axis(X_RESOLUTION)?;
        Some(Dpi::new(x, axis(Y_RESOLUTION).unwrap_or(x)))
    }

    fn layout(&mut self) -> Result<Layout> {
        let mut size = |tag: u16, name: &str| -> Result<u32> {
            self.number(tag)?
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0)
                .ok_or_else(|| anyhow!("the image has no {name}"))
        };
        let (width, height) = (size(WIDTH, "width")?, size(LENGTH, "height")?);
        let tile_width = self.number(TILE_WIDTH)?;
        let tiled = tile_width.is_some();
        let chunk = match tile_width {
            Some(w) => (w, self.number(TILE_LENGTH)?.unwrap_or(0)),
            None => {
                let rows = self.number(ROWS_PER_STRIP)?.unwrap_or(u64::MAX);
                // Any large number stands for all the rows.
                (width.into(), rows.min(height.into()))
            }
        };
        let possible = 1..=u64::from(u32::MAX);
        if !possible.contains(&chunk.0) || !possible.contains(&chunk.1) {
            bail!(
                "strips or tiles of {}x{} pixels are not possible",
                chunk.0,
                chunk.1
            );
        }
        Ok(Layout {
            width,
            height,
            bits: self.number(BITS_PER_SAMPLE)?.unwrap_or(1),
            samples: self.number(SAMPLES_PER_PIXEL)?.unwrap_or(1),
            planar: self.number(PLANAR)? == Some(2),
            tiled,
            chunk,
        })
    }

    /// Decodes the image.
    pub(crate) fn decode(mut self) -> Result<Pixels> {
        let layout = self.layout()?;
        let compression = self.number(COMPRESSION)?.unwrap_or(UNCOMPRESSED);
        let fax = matches!(compression, CCITT_HUFFMAN | CCITT_GROUP_3 | CCITT_GROUP_4);
        // A tag that must be there, and that some fax programs leave out.
        let assumed = if fax { WHITE_IS_ZERO } else { BLACK_IS_ZERO };
        let photometric = self.number(PHOTOMETRIC)?.unwrap_or(assumed);
        check_compression(compression)?;
        // Before anything is read: `image` checks what it decodes, too.
        let stored = layout.samples.saturating_mul(layout.bits.div_ceil(8));
        let (w, h) = (layout.width.into(), layout.height.into());
        memory::check_image(w, h, stored, stored)?;

        if photometric == YCBCR && (layout.planar || layout.samples < 3 || layout.bits != 8) {
            bail!("luminance and chrominance stored this way are not supported");
        }
        let as_stored = match photometric {
            PALETTE | YCBCR => true,
            WHITE_IS_ZERO | BLACK_IS_ZERO => layout.samples > 1 || matches!(layout.bits, 2 | 4),
            // `tiff` leaves out what is after the colors before it undoes the differences
            // between pixels (`Predictor`), which are then of others.
            RGB => layout.samples > 3 && !layout.planar && matches!(layout.bits, 8 | 16),
            _ => false,
        };
        let extra = self.numbers(EXTRA_SAMPLES)?.unwrap_or_default();
        let opacity = matches!(extra.first(), Some(1 | 2));
        let premultiplied = extra.first() == Some(&1);
        let palette = match photometric {
            PALETTE => Some(self.palette(layout.bits)?),
            _ => None,
        };
        let interpretation = match photometric {
            YCBCR => YCBCR,
            // Read as numbers, whatever they mean.
            _ if as_stored => BLACK_IS_ZERO,
            v => v,
        };

        let (offsets, counts) = self.chunks(&layout)?;
        let mut tags = Vec::new();
        for tag in COPIED {
            if let Some(e) = self.entry(tag) {
                let data = self
                    .file
                    .value(&e)
                    .with_context(|| format!("cannot read tag {tag} of the TIFF file"))?;
                tags.push(Tag {
                    tag,
                    kind: e.kind,
                    count: e.count,
                    data,
                });
            }
        }
        let reversed = self.number(FILL_ORDER)? == Some(2) && compression != JPEG;
        let big_endian = self.file.big_endian;
        let mut head = Head {
            big_endian,
            tiled: layout.tiled,
            tags,
        };
        head.set_short(PHOTOMETRIC, interpretation as u16);

        let how = How {
            layout: &layout,
            photometric,
            as_stored,
            palette,
            opacity,
            premultiplied,
        };
        if matches!(compression, CCITT_HUFFMAN | CCITT_GROUP_3 | LZMA)
            || compression == LZW && layout.tiled
        {
            let two_dimensional =
                compression == CCITT_GROUP_3 && self.number(T4_OPTIONS)?.unwrap_or(0) & 1 != 0;
            let unpack = Unpack {
                compression,
                two_dimensional,
                reversed,
            };
            let (data, offsets, counts) =
                self.file.unpacked(&layout, &unpack, &offsets, &counts)?;
            head.set_short(COMPRESSION, UNCOMPRESSED as u16);
            head.place(&offsets, &counts)?;
            how.read(Framed::new(head.bytes(), Cursor::new(data), false))
        } else {
            head.place(&offsets, &counts)?;
            how.read(Framed::new(head.bytes(), self.file.inner, reversed))
        }
    }

    /// The offsets and the sizes of the strips or tiles.
    fn chunks(&mut self, layout: &Layout) -> Result<(Vec<u64>, Vec<u64>)> {
        let (offsets, counts, what) = match layout.tiled {
            true => (TILE_OFFSETS, TILE_BYTE_COUNTS, "tiles"),
            false => (STRIP_OFFSETS, STRIP_BYTE_COUNTS, "strips"),
        };
        // Some programs write the tags of the strips for tiles.
        let mut read = |tag: u16, other: u16| -> Result<Vec<u64>> {
            let found = match self.numbers(tag)? {
                Some(v) => Some(v),
                None => self.numbers(other)?,
            };
            found.ok_or_else(|| anyhow!("the TIFF file does not say where its {what} are"))
        };
        let offsets = read(offsets, STRIP_OFFSETS)?;
        let counts = read(counts, STRIP_BYTE_COUNTS)?;
        let (n, found) = (layout.chunk_count(), offsets.len().min(counts.len()));
        if (found as u64) < n {
            bail!("the TIFF file has {found} of the {n} {what} of the image");
        }
        Ok((
            offsets[..n as usize].to_vec(),
            counts[..n as usize].to_vec(),
        ))
    }

    /// The colors of a palette of `2^bits` colors.
    fn palette(&mut self, bits: u64) -> Result<Vec<[u8; 3]>> {
        if !matches!(bits, 1 | 2 | 4 | 8) {
            bail!("a palette with indexes of {bits} bits is not supported");
        }
        let n = 1usize << bits;
        // All the reds, then the greens and the blues.
        let map = self.numbers(COLOR_MAP)?.unwrap_or_default();
        if map.len() < 3 * n {
            bail!("the image has no palette");
        }
        // 16 bits each, but some programs write 8.
        let shift = if map.iter().all(|&v| v < 256) { 0 } else { 8 };
        Ok((0..n)
            .map(|i| [i, n + i, 2 * n + i].map(|k| (map[k] >> shift) as u8))
            .collect())
    }
}

/// An error for the compressions that no decoder here has.
fn check_compression(compression: u64) -> Result<()> {
    let name = match compression {
        // PackBits and the two numbers of Deflate; WebP.
        1..=5 | JPEG | 8 | 32773 | 32946 | LZMA | 50001 => return Ok(()),
        OLD_JPEG => "the JPEG of TIFF 6.0, before it was corrected",
        9 | 10 => "JBIG",
        32766 | 32809 => "NeXT or ThunderScan",
        32771 => "CCITT Huffman aligned to words",
        33003 | 33005 | 34712 => "JPEG 2000",
        34661 => "JBIG",
        34676 | 34677 => "SGI LogLuv",
        34887 => "LERC",
        50000 => "Zstandard",
        50002 | 52546 => "JPEG XL",
        _ => bail!("TIFF compression {compression} is not supported"),
    };
    bail!("TIFF compression {compression} ({name}) is not supported");
}

// ---- strips and tiles of the compressions the decoders do not have ---------------------------

struct Unpack {
    compression: u64,
    /// Group 3 with rows coded from the row above.
    two_dimensional: bool,
    /// The bits of each byte come from the lowest to the highest.
    reversed: bool,
}

impl<R: Read + Seek> TiffFile<R> {
    /// The strips or tiles uncompressed, one after the other, with their offsets and sizes.
    fn unpacked(
        &mut self,
        layout: &Layout,
        unpack: &Unpack,
        offsets: &[u64],
        counts: &[u64],
    ) -> Result<(Vec<u8>, Vec<u64>, Vec<u64>)> {
        let row = layout.row_bytes();
        let sizes = (0..layout.chunk_count()).map(|i| layout.chunk_rows(i).saturating_mul(row));
        let total = sizes.fold(0u64, |t, size| t.saturating_add(size));
        if total > memory::MAX_IMAGE_BYTES || !memory::is_available(total) {
            bail!("the strips or tiles of the image are too large: the file may be damaged");
        }
        let mut data = vec![0u8; total as usize];
        let (mut starts, mut sizes) = (Vec::new(), Vec::new());
        let mut at = 0usize;
        for (i, (&offset, &count)) in offsets.iter().zip(counts).enumerate() {
            let rows = layout.chunk_rows(i as u64);
            let mut packed = self
                .read_at(offset, count)
                .context("the image is cut off")?;
            if unpack.reversed {
                for b in &mut packed {
                    *b = b.reverse_bits();
                }
            }
            let size = (rows * row) as usize;
            let out = &mut data[at..at + size];
            match unpack.compression {
                LZMA => lzma_rust2::XzReader::new(packed.as_slice(), true)
                    .read_exact(out)
                    .context("cannot decode the LZMA data")?,
                LZW => lzw(&packed, out)?,
                _ => fax(&packed, layout, rows as u32, unpack, out)?,
            }
            starts.push(at as u64);
            sizes.push(size as u64);
            at += size;
        }
        Ok((data, starts, sizes))
    }
}

fn lzw(mut data: &[u8], mut out: &mut [u8]) -> Result<()> {
    let mut decoder = weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8);
    while !out.is_empty() {
        let step = decoder.decode_bytes(data, out);
        data = &data[step.consumed_in..];
        out = &mut out[step.consumed_out..];
        if step.status.is_err() || step.consumed_in + step.consumed_out == 0 {
            bail!("cannot decode the LZW data: it is cut off or damaged");
        }
    }
    Ok(())
}

/// Decodes a strip or tile of a fax: the bits of what is black are 1.
fn fax(data: &[u8], layout: &Layout, rows: u32, unpack: &Unpack, out: &mut [u8]) -> Result<()> {
    if layout.bits != 1 || layout.chunk_samples() != 1 {
        bail!("an image with fax compression that is not black and white");
    }
    struct Rows<'a> {
        out: std::slice::ChunksExactMut<'a, u8>,
        width: u32,
        decoded: u32,
    }
    impl hayro_ccitt::Decoder for Rows<'_> {
        fn push_row(&mut self, changes: &[u32]) {
            let Some(row) = self.out.next() else {
                return;
            };
            self.decoded += 1;
            // Where the row turns black and where it is white again.
            for run in changes.chunks(2) {
                let end = run.get(1).copied().unwrap_or(self.width);
                for x in run[0]..end.min(self.width) {
                    row[(x / 8) as usize] |= 0x80 >> (x % 8);
                }
            }
        }
    }
    let width = layout.chunk.0 as u32;
    let mut decoded = Rows {
        out: out.chunks_exact_mut(layout.row_bytes() as usize),
        width,
        decoded: 0,
    };
    let huffman = unpack.compression == CCITT_HUFFMAN;
    let settings = hayro_ccitt::DecodeSettings {
        columns: width,
        rows,
        end_of_block: !huffman,
        end_of_line: false,
        // The rows of the Huffman code of baseline TIFF, which has no marks between them.
        rows_are_byte_aligned: huffman,
        encoding: match unpack.two_dimensional {
            true => hayro_ccitt::EncodingMode::Group3_2D,
            false => hayro_ccitt::EncodingMode::Group3_1D,
        },
        strict: false,
        cancel: None,
    };
    let result = hayro_ccitt::decode(data, &mut decoded, &settings);
    // A fax line with noise has rows that cannot be read, and programs write a height that the
    // fax did not reach: what there is of the page is its image.
    if decoded.decoded == 0 && rows > 0 {
        match result {
            Err(e) => bail!("cannot decode the fax data: {e}"),
            Ok(_) => bail!("cannot decode the fax data: it has no rows"),
        }
    }
    if decoded.decoded < rows {
        log::warn!(
            "the fax data of the image has {} of its {rows} rows",
            decoded.decoded
        );
    }
    Ok(())
}

// ---- the file that the decoders read ---------------------------------------------------------

/// A tag of the new directory, its value in the byte order of the file.
struct Tag {
    tag: u16,
    kind: u16,
    count: u64,
    data: Vec<u8>,
}

/// The start of a BigTIFF file of one image, whose strips or tiles come right after it.
struct Head {
    big_endian: bool,
    tiled: bool,
    tags: Vec<Tag>,
}

impl Head {
    fn bytes_of(&self, v: u64, len: usize) -> Vec<u8> {
        match self.big_endian {
            true => v.to_be_bytes()[8 - len..].to_vec(),
            false => v.to_le_bytes()[..len].to_vec(),
        }
    }

    fn set(&mut self, tag: Tag) {
        self.tags.retain(|t| t.tag != tag.tag);
        self.tags.push(tag);
    }

    fn set_short(&mut self, tag: u16, v: u16) {
        let data = self.bytes_of(v.into(), 2);
        self.set(Tag {
            tag,
            kind: 3,
            count: 1,
            data,
        });
    }

    /// Numbers of 32 bits, or of 64 when `long`: the decoders have a limit to the bytes of a tag.
    fn set_numbers(&mut self, tag: u16, v: &[u64], long: bool) {
        let (kind, len) = if long { (16, 8) } else { (4, 4) };
        let data = v.iter().flat_map(|&v| self.bytes_of(v, len)).collect();
        self.set(Tag {
            tag,
            kind,
            count: v.len() as u64,
            data,
        });
    }

    /// The length of the header: that of a BigTIFF, the directory, and the values that do not
    /// fit in it.
    fn len(&self) -> u64 {
        let values: usize = self
            .tags
            .iter()
            .map(|t| t.data.len())
            .filter(|&n| n > 8)
            .map(|n| n.next_multiple_of(8))
            .sum();
        (16 + 8 + 20 * self.tags.len() + 8 + values) as u64
    }

    /// Sets where the strips or tiles are: `offsets` from the end of this header.
    fn place(&mut self, offsets: &[u64], counts: &[u64]) -> Result<()> {
        let (at, size) = match self.tiled {
            true => (TILE_OFFSETS, TILE_BYTE_COUNTS),
            false => (STRIP_OFFSETS, STRIP_BYTE_COUNTS),
        };
        // This header is far smaller than that.
        let is_long = |v: &[u64]| v.iter().any(|&v| v > u32::MAX as u64 / 2);
        self.set_numbers(size, counts, is_long(counts));
        // Its length does not change with the values.
        let long = is_long(offsets);
        self.set_numbers(at, offsets, long);
        let start = self.len();
        let offsets: Option<Vec<u64>> = offsets.iter().map(|o| o.checked_add(start)).collect();
        self.set_numbers(at, &offsets.context("the TIFF file is damaged")?, long);
        Ok(())
    }

    fn bytes(mut self) -> Vec<u8> {
        self.tags.sort_by_key(|t| t.tag);
        let mut head = if self.big_endian { b"MM" } else { b"II" }.to_vec();
        head.extend(self.bytes_of(43, 2));
        head.extend(self.bytes_of(8, 2));
        head.extend(self.bytes_of(0, 2));
        head.extend(self.bytes_of(16, 8));
        head.extend(self.bytes_of(self.tags.len() as u64, 8));
        let mut values = Vec::new();
        let start = 16 + 8 + 20 * self.tags.len() + 8;
        for t in &self.tags {
            head.extend(self.bytes_of(t.tag.into(), 2));
            head.extend(self.bytes_of(t.kind.into(), 2));
            head.extend(self.bytes_of(t.count, 8));
            if t.data.len() <= 8 {
                head.extend(&t.data);
                head.resize(head.len() + 8 - t.data.len(), 0);
            } else {
                head.extend(self.bytes_of((start + values.len()) as u64, 8));
                values.extend(&t.data);
                values.resize(values.len().next_multiple_of(8), 0);
            }
        }
        // There is no other directory.
        head.extend(self.bytes_of(0, 8));
        head.extend(values);
        head
    }
}

/// A file made of a header followed by the bytes of another file.
struct Framed<R> {
    head: Vec<u8>,
    inner: R,
    /// The bits of the bytes of `inner` come from the lowest to the highest (`FillOrder` 2). All
    /// that is read of it are strips and tiles.
    reversed: bool,
    pos: u64,
    /// `inner` is where `pos` is.
    placed: bool,
}

impl<R> Framed<R> {
    fn new(head: Vec<u8>, inner: R, reversed: bool) -> Self {
        Self {
            head,
            inner,
            reversed,
            pos: 0,
            placed: false,
        }
    }
}

impl<R: Read + Seek> Read for Framed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = match usize::try_from(self.pos)
            .ok()
            .and_then(|p| self.head.get(p..))
            .filter(|rest| !rest.is_empty())
        {
            Some(mut rest) => rest.read(buf)?,
            None => {
                if !self.placed {
                    let at = self.pos - self.head.len() as u64;
                    self.inner.seek(SeekFrom::Start(at))?;
                    self.placed = true;
                }
                let n = self.inner.read(buf)?;
                if self.reversed {
                    for b in &mut buf[..n] {
                        *b = b.reverse_bits();
                    }
                }
                n
            }
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for Framed<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => {
                self.placed = false;
                (self.inner.seek(SeekFrom::End(0))? + self.head.len() as u64).checked_add_signed(d)
            }
        };
        let pos = pos.ok_or(io::ErrorKind::InvalidInput)?;
        self.placed &= pos == self.pos;
        self.pos = pos;
        Ok(pos)
    }
}

// ---- from samples to gray levels and colors --------------------------------------------------

/// What the samples of an image are.
struct How<'a> {
    layout: &'a Layout,
    photometric: u64,
    /// The decoders of `image` do not take this kind of image: its samples are read as they are
    /// stored.
    as_stored: bool,
    palette: Option<Vec<[u8; 3]>>,
    /// The first sample after the colors is an opacity.
    opacity: bool,
    premultiplied: bool,
}

impl How<'_> {
    fn read<S: Read + Seek>(&self, file: Framed<S>) -> Result<Pixels> {
        let file = BufReader::new(file);
        if !self.as_stored {
            let mut decoder =
                image::codecs::tiff::TiffDecoder::new(file).context("cannot decode the image")?;
            // Its size was checked.
            image::ImageDecoder::set_limits(&mut decoder, image::Limits::no_limits())?;
            return decode::decode_with(decoder, self.premultiplied);
        }
        let l = self.layout;
        let (width, height) = (l.width as usize, l.height as usize);
        let channels = if self.is_gray() { 1 } else { 3 } + usize::from(self.has_opacity());
        // The samples, and what is made of them.
        let stored = l.chunk_samples() * l.bits.div_ceil(8);
        let (w, h) = (l.width.into(), l.height.into());
        memory::check_image(w, h, stored, stored + channels as u64)?;
        let mut decoder = tiff::decoder::Decoder::new(file)
            .context("cannot decode the image")?
            .with_limits(tiff::decoder::Limits::unlimited());
        let samples = decoder.read_image().context("cannot decode the image")?;
        let samples = match samples {
            DecodingResult::U8(v) => v,
            DecodingResult::U16(v) if l.bits == 16 => {
                v.iter().map(|&v| ((v as u32 + 128) / 257) as u8).collect()
            }
            _ => bail!("samples of {} bits of this kind are not supported", l.bits),
        };
        // 16-bit samples are of 8 bits by now.
        let bits = l.bits.min(8) as usize;
        let per_pixel = l.chunk_samples() as usize;
        let row_bytes = (width * per_pixel * bits).div_ceil(8);
        if row_bytes == 0 || samples.len() < row_bytes * height {
            bail!("the image is cut off");
        }
        let mut data = Vec::with_capacity(width * height * channels);
        for row in samples.chunks_exact(row_bytes).take(height) {
            for x in 0..width {
                self.pixel(row, x * per_pixel, bits, &mut data);
            }
        }
        drop(samples);
        let (w, h) = (l.width, l.height);
        Ok(match (self.is_gray(), self.has_opacity()) {
            (true, false) => decode::gray(w, h, data),
            (true, true) => decode::gray(w, h, decode::on_paper::<2>(data, self.premultiplied)),
            (false, false) => decode::rgb(w, h, data),
            (false, true) => decode::rgb(w, h, decode::on_paper::<4>(data, self.premultiplied)),
        })
    }

    fn is_gray(&self) -> bool {
        matches!(self.photometric, WHITE_IS_ZERO | BLACK_IS_ZERO)
    }

    /// The opacity is with the colors: planes are read without it.
    fn has_opacity(&self) -> bool {
        let colors = match self.photometric {
            RGB | YCBCR => 3,
            _ => 1,
        };
        self.opacity && self.layout.chunk_samples() > colors
    }

    /// Appends the pixel whose first sample is number `i` of a row.
    #[inline]
    fn pixel(&self, row: &[u8], i: usize, bits: usize, out: &mut Vec<u8>) {
        let max = (1u32 << bits) - 1;
        let sample = |i: usize| {
            let at = i * bits;
            (row[at / 8] as u32 >> (8 - bits - at % 8)) & max
        };
        let level = |v: u32| (v * 255 / max) as u8;
        let colors = match (self.photometric, &self.palette) {
            (_, Some(palette)) => {
                out.extend(palette[sample(i) as usize]);
                1
            }
            (RGB, _) => {
                out.extend([i, i + 1, i + 2].map(|i| level(sample(i))));
                3
            }
            (YCBCR, _) => {
                let [y, cb, cr] = [i, i + 1, i + 2].map(|i| level(sample(i)) as i32);
                out.extend(decode::from_ycbcr(y, cb - 128, cr - 128));
                3
            }
            (WHITE_IS_ZERO, _) => {
                out.push(255 - level(sample(i)));
                1
            }
            _ => {
                out.push(level(sample(i)));
                1
            }
        };
        if self.has_opacity() {
            out.push(level(sample(i + colors)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers of a tag.
    type Numbers = (u16, Vec<u32>);

    fn tag(tag: u16, values: &[u32]) -> Numbers {
        (tag, values.to_vec())
    }

    /// The tags of an image without its strips: `bits` for each sample of a pixel.
    fn tags(size: (u32, u32), bits: &[u32], compression: u64, photometric: u64) -> Vec<Numbers> {
        vec![
            tag(WIDTH, &[size.0]),
            tag(LENGTH, &[size.1]),
            tag(BITS_PER_SAMPLE, bits),
            tag(SAMPLES_PER_PIXEL, &[bits.len() as u32]),
            tag(COMPRESSION, &[compression as u32]),
            tag(PHOTOMETRIC, &[photometric as u32]),
        ]
    }

    fn with(mut tags: Vec<Numbers>, more: &[Numbers]) -> Vec<Numbers> {
        tags.extend(more.iter().cloned());
        tags
    }

    /// The bytes of a TIFF of `images`, each with its tags and the data of its strips or tiles.
    fn tiff(images: &[(Vec<Numbers>, Vec<Vec<u8>>)], big_endian: bool) -> Vec<u8> {
        let short = |v: u32| match big_endian {
            true => (v as u16).to_be_bytes(),
            false => (v as u16).to_le_bytes(),
        };
        let long = |v: u32| match big_endian {
            true => v.to_be_bytes(),
            false => v.to_le_bytes(),
        };
        let mut out = if big_endian { b"MM\0*" } else { b"II*\0" }.to_vec();
        let mut link = out.len();
        out.extend([0; 4]);
        for (tags, chunks) in images {
            let mut places = Vec::new();
            for c in chunks {
                places.push(out.len() as u32);
                out.extend(c);
            }
            let sizes = chunks.iter().map(|c| c.len() as u32).collect();
            let mut tags: Vec<_> = tags.iter().map(|(t, v)| (*t, 3, v.clone())).collect();
            if tags.iter().any(|t| t.0 == TILE_WIDTH) {
                tags.push((TILE_OFFSETS, 4, places));
                tags.push((TILE_BYTE_COUNTS, 4, sizes));
            } else {
                tags.push((STRIP_OFFSETS, 4, places));
                tags.push((STRIP_BYTE_COUNTS, 4, sizes));
            }
            tags.sort();
            let mut directory = short(tags.len() as u32).to_vec();
            for (tag, kind, values) in &tags {
                let mut data: Vec<u8> = match kind {
                    3 => values.iter().flat_map(|&v| short(v)).collect(),
                    _ => values.iter().flat_map(|&v| long(v)).collect(),
                };
                directory.extend(short(*tag as u32));
                directory.extend(short(*kind));
                directory.extend(long(values.len() as u32));
                if data.len() > 4 {
                    directory.extend(long(out.len() as u32));
                    out.extend(data);
                } else {
                    data.resize(4, 0);
                    directory.extend(data);
                }
            }
            let at = out.len() as u32;
            out[link..link + 4].copy_from_slice(&long(at));
            out.extend(directory);
            link = out.len();
            out.extend([0; 4]);
        }
        out
    }

    fn read(file: Vec<u8>) -> Result<Pixels> {
        TiffFile::new(Cursor::new(file))?.first_page()?.decode()
    }

    /// The gray levels of the first page of a file, or its colors one after the other.
    fn samples(file: Vec<u8>) -> Vec<u8> {
        match read(file).unwrap() {
            Pixels::Gray(g) => g.into_raw(),
            Pixels::Rgb(c) => c.into_raw(),
        }
    }

    fn one(tags: Vec<Numbers>, data: &[u8]) -> Vec<u8> {
        tiff(&[(tags, vec![data.to_vec()])], false)
    }

    fn reversed(data: &[u8]) -> Vec<u8> {
        data.iter().map(|b| b.reverse_bits()).collect()
    }

    fn hex(s: &str) -> Vec<u8> {
        let digit = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).unwrap();
        (0..s.len()).step_by(2).map(digit).collect()
    }

    #[test]
    fn indexes_of_a_palette_are_colors() {
        // Color `i` is (i, 2i, 100 + i), in the 16 bits of the color map or in 8 of them.
        let map = |n: u32, scale: u32| -> Numbers {
            let color = |f: fn(u32) -> u32| (0..n).map(move |i| (f(i) & 255) * scale);
            let all = color(|i| i)
                .chain(color(|i| 2 * i))
                .chain(color(|i| 100 + i));
            (COLOR_MAP, all.collect())
        };
        let expected = |indexes: &[u32]| -> Vec<u8> {
            let color = |&i: &u32| [i, 2 * i, 100 + i].map(|v| v as u8);
            indexes.iter().flat_map(color).collect()
        };
        for big_endian in [false, true] {
            for scale in [257, 1] {
                let file = |bits: u32, data: &[u8]| {
                    let t = tags((3, 2), &[bits], UNCOMPRESSED, PALETTE);
                    let t = with(t, &[map(1 << bits, scale)]);
                    tiff(&[(t, vec![data.to_vec()])], big_endian)
                };
                // The rows start at whole bytes.
                assert_eq!(
                    samples(file(1, &[0b1010_0000, 0b0110_0000])),
                    expected(&[1, 0, 1, 0, 1, 1])
                );
                assert_eq!(
                    samples(file(2, &[0b0001_1000, 0b1100_0100])),
                    expected(&[0, 1, 2, 3, 0, 1])
                );
                assert_eq!(
                    samples(file(4, &[0x12, 0xf0, 0x07, 0x90])),
                    expected(&[1, 2, 15, 0, 7, 9])
                );
                assert_eq!(
                    samples(file(8, &[0, 1, 127, 100, 9, 8])),
                    expected(&[0, 1, 127, 100, 9, 8])
                );
            }
        }
        let no_map = tags((3, 2), &[8], UNCOMPRESSED, PALETTE);
        assert!(read(one(no_map, &[0; 6])).is_err());
    }

    #[test]
    fn gray_levels_of_2_and_4_bits() {
        let file = |bits, photometric, data: &[u8]| {
            one(tags((3, 2), &[bits], UNCOMPRESSED, photometric), data)
        };
        let two = [0b0001_1000, 0b1100_0100];
        assert_eq!(
            samples(file(2, BLACK_IS_ZERO, &two)),
            [0, 85, 170, 255, 0, 85]
        );
        assert_eq!(
            samples(file(2, WHITE_IS_ZERO, &two)),
            [255, 170, 85, 0, 255, 170]
        );
        let four = [0x12, 0xf0, 0x07, 0x90];
        assert_eq!(
            samples(file(4, BLACK_IS_ZERO, &four)),
            [17, 34, 255, 0, 119, 153]
        );
        assert_eq!(
            samples(file(4, WHITE_IS_ZERO, &four)),
            [238, 221, 0, 255, 136, 102]
        );
    }

    /// A gray level or a color followed by an opacity is on white paper; followed by something
    /// that is not one, it is as it is.
    #[test]
    fn samples_after_the_colors() {
        const UNSPECIFIED: u32 = 0;
        const PREMULTIPLIED: u32 = 1;
        const OPACITY: u32 = 2;
        let gray = |extra, bits: u32, data: &[u8]| {
            let t = tags((3, 1), &[bits, bits], UNCOMPRESSED, BLACK_IS_ZERO);
            samples(one(with(t, &[tag(EXTRA_SAMPLES, &[extra])]), data))
        };
        let data = [100, 255, 100, 0, 100, 51];
        assert_eq!(gray(OPACITY, 8, &data), [100, 255, 224]);
        assert_eq!(gray(PREMULTIPLIED, 8, &data), [100, 255, 255]);
        assert_eq!(gray(UNSPECIFIED, 8, &data), [100, 100, 100]);
        let of_16: Vec<u8> = data.iter().flat_map(|&v| [v, v]).collect();
        assert_eq!(gray(OPACITY, 16, &of_16), [100, 255, 224]);

        // The differences between pixels (`Predictor` 2) are undone with all the samples.
        let color = |extra, data: &[u8]| {
            let t = tags((3, 1), &[8; 4], UNCOMPRESSED, RGB);
            let more = [tag(EXTRA_SAMPLES, &[extra]), tag(PREDICTOR, &[2])];
            samples(one(with(t, &more), data))
        };
        let differences = [200, 100, 0, 255, 0, 0, 0, 1, 10, 10, 10, 51];
        assert_eq!(
            color(UNSPECIFIED, &differences),
            [200, 100, 0, 200, 100, 0, 210, 110, 10]
        );
        assert_eq!(
            color(OPACITY, &differences),
            [200, 100, 0, 255, 255, 255, 246, 226, 206]
        );
    }

    /// Black where `x / 4 + y / 3` is even.
    const CHECKS: (u32, u32) = (40, 12);

    fn checks() -> Vec<u8> {
        let level = |x: u32, y: u32| {
            if (x / 4 + y / 3).is_multiple_of(2) {
                0
            } else {
                255
            }
        };
        (0..CHECKS.1)
            .flat_map(|y| (0..CHECKS.0).map(move |x| level(x, y)))
            .collect()
    }

    /// [`checks`] in the codes of ITU-T T.4, which libtiff reads back as they should be: Huffman
    /// (rows at whole bytes), and Group 3 in one dimension and in two (a row in one of every
    /// four, and the others the same as the one above or in its horizontal mode).
    fn fax_data() -> [Vec<u8>; 3] {
        let black_first = |y: u32| (y / 3).is_multiple_of(2);
        // White 0, then black 4 and white 4 five times; or white 4 and black 4 five times.
        let row = |y: u32| match black_first(y) {
            true => format!("00110101{}", "0111011".repeat(5)),
            false => "1011011".repeat(5),
        };
        let pack = |bits: String| -> Vec<u8> {
            let bits = bits.as_bytes().chunks(8);
            let byte = |c: &[u8]| (0..8).fold(0, |b, i| b << 1 | u8::from(c.get(i) == Some(&b'1')));
            bits.map(byte).collect()
        };
        const END_OF_LINE: &str = "000000000001";
        let below = |y: u32| match (black_first(y), black_first(y - 1)) {
            (true, true) => "1".repeat(11),
            (false, false) => "1".repeat(10),
            (false, true) => format!("001{}", "1011011").repeat(5),
            (true, false) => format!("00100110101011{}00110110000110111", "0011011011".repeat(4)),
        };
        let rows = 0..CHECKS.1;
        [
            rows.clone().flat_map(|y| pack(row(y))).collect(),
            pack(
                rows.clone()
                    .map(|y| format!("{END_OF_LINE}{}", row(y)))
                    .collect(),
            ),
            pack(
                rows.map(|y| match y % 4 {
                    0 => format!("{END_OF_LINE}1{}", row(y)),
                    _ => format!("{END_OF_LINE}0{}", below(y)),
                })
                .collect(),
            ),
        ]
    }

    #[test]
    fn faxes() {
        let [huffman, one_way, two_way] = fax_data();
        let two_dimensional = tag(T4_OPTIONS, &[1]);
        let cases = [
            (CCITT_HUFFMAN, &huffman, vec![]),
            (CCITT_GROUP_3, &one_way, vec![]),
            (CCITT_GROUP_3, &two_way, vec![two_dimensional]),
        ];
        for (compression, data, more) in &cases {
            let fax = |photometric| with(tags(CHECKS, &[1], *compression, photometric), more);
            assert_eq!(samples(one(fax(WHITE_IS_ZERO), data)), checks());
            let negative: Vec<u8> = checks().iter().map(|v| 255 - v).collect();
            assert_eq!(samples(one(fax(BLACK_IS_ZERO), data)), negative);
            // As a scanner that sends its bits from the lowest does.
            let t = with(fax(WHITE_IS_ZERO), &[tag(FILL_ORDER, &[2])]);
            assert_eq!(samples(one(t, &reversed(data))), checks());
            // Faxes without a tag that the standard asks for are black on white.
            let mut t = fax(WHITE_IS_ZERO);
            t.retain(|t| t.0 != PHOTOMETRIC);
            assert_eq!(samples(one(t, data)), checks());
        }
        // In strips of 9 rows, the last with what is left: the rows that start with black take 6
        // bytes, and the others 5.
        let t = tags(CHECKS, &[1], CCITT_HUFFMAN, WHITE_IS_ZERO);
        let t = with(t, &[tag(ROWS_PER_STRIP, &[9])]);
        let (nine, three) = huffman.split_at(6 * 6 + 3 * 5);
        let file = tiff(&[(t, vec![nine.to_vec(), three.to_vec()])], true);
        assert_eq!(samples(file), checks());
        // A fax cut by the line has the rows that arrived, on a white page.
        let cut = &one_way[..one_way.len() / 2];
        let file = one(tags(CHECKS, &[1], CCITT_GROUP_3, WHITE_IS_ZERO), cut);
        let (got, whole) = (samples(file), checks());
        assert_eq!(got[..200], whole[..200]);
        assert!(got[440..].iter().all(|&v| v == 255));
    }

    /// The bits of all kinds of data may come from the lowest, except those of JPEG.
    #[test]
    fn bits_from_the_lowest() {
        let t = tags((3, 2), &[8], UNCOMPRESSED, BLACK_IS_ZERO);
        let t = with(t, &[tag(FILL_ORDER, &[2])]);
        let data = [1, 2, 3, 40, 50, 200];
        assert_eq!(samples(one(t, &reversed(&data))), data);
        let g4 = crate::io::encode_g4(&scantailor_imageproc::BinaryImage::from_bytes(
            CHECKS.0,
            CHECKS.1,
            &checks()
                .iter()
                .map(|&v| u8::from(v == 0))
                .collect::<Vec<_>>(),
        ))
        .unwrap();
        let t = |order: u32| {
            let t = tags(CHECKS, &[1], CCITT_GROUP_4, WHITE_IS_ZERO);
            with(t, &[tag(FILL_ORDER, &[order])])
        };
        assert_eq!(samples(one(t(1), &g4)), checks());
        assert_eq!(samples(one(t(2), &reversed(&g4))), checks());
        let jpeg = jpeg(&[120; 16 * 16 * 3]);
        let t = tags((16, 16), &[8; 3], JPEG, YCBCR);
        let t = with(t, &[tag(FILL_ORDER, &[2])]);
        let got = samples(one(t, &jpeg));
        assert!(got.iter().all(|v| v.abs_diff(120) <= 2), "{:?}", &got[..3]);
    }

    /// A JPEG file of 16 x 16 pixels, whose data are luminance and chrominance.
    fn jpeg(colors: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut data, 95)
            .encode(colors, 16, 16, image::ExtendedColorType::Rgb8)
            .unwrap();
        data
    }

    #[test]
    fn luminance_and_chrominance() {
        // In a JPEG...
        let colors: Vec<u8> = [200, 60, 30].repeat(16 * 16);
        let got = samples(one(tags((16, 16), &[8; 3], JPEG, YCBCR), &jpeg(&colors)));
        assert_eq!(got.len(), colors.len());
        let largest = got.iter().zip(&colors).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(largest <= Some(3), "{:?}", &got[..3]);
        // ... and as numbers: gray, and the red of the standard.
        let t = tags((2, 1), &[8; 3], UNCOMPRESSED, YCBCR);
        let t = with(t, &[tag(YCBCR_SUBSAMPLING, &[1, 1])]);
        let got = samples(one(t, &[90, 128, 128, 76, 85, 255]));
        assert_eq!(got[..3], [90, 90, 90]);
        assert!(got[3] >= 253 && got[4] <= 2 && got[5] <= 2, "{got:?}");
        // Not enough samples, or planes: an error rather than a crash.
        for (bits, planar) in [(vec![8, 8], 1), (vec![8; 3], 2), (vec![16; 3], 1)] {
            let t = tags((2, 2), &bits, UNCOMPRESSED, YCBCR);
            let t = with(t, &[tag(PLANAR, &[planar])]);
            assert!(read(one(t, &[0; 64])).is_err());
        }
    }

    /// 10 x 12 pixels of LZMA as libtiff 4 writes them, with the differences of its `Delta`
    /// filter: the pixel at (x, y) is (6x, 20y, xy).
    const LZMA_OF_LIBTIFF: &str = "\
        fd377a585a000000ff12d94102010301002101187e0d7c0901016700000006fa000cf40012ee0018e8001e\
        e20024dc002ad60030d00036ca000014ec060eed0b08ee1002ef15fcf01af6f11ff0f224eaf329e4f42ede\
        f5f728d80622da0a1cdc0e16de1210e0160ae21a04e41efee622f8e826f2eaee3cc40636c70930ca0c2acd\
        0f24d0121ed31518d61812d91b0cdc1e06dfe550b0064ab40844b80a3ebc0c38c00e32c4102cc81226cc14\
        20d0161ad4dc649c065ea10758a60852ab094cb00a46b50b40ba0c3abf0d34c40e2ec9d3788806728e066c\
        9406669a0660a0065aa60654ac064eb20648b80642beca8c7406867b058082047a89037490026e9701689e\
        0062a5ff5cacfe56b3c1a060069a68049470028e78008880fe8288fc7c90fa7698f870a0f66aa8b8b44c06\
        ae5503a85e00a267fd9c70fa9679f79082f48a8bf18494ee7e9dafc83806c24202bc4cfeb656fab060f6aa\
        6af2a474ee9e7eea9888e69292a6dc2406d62f01d03afcca45f7c450f2be5bedb866e8b271e3ac7cdea687\
        000001f802e802000070a11b50a8000afc020000000000595a";

    #[test]
    fn compressions_that_the_decoders_do_not_have() {
        let size = (10, 12);
        let pixel = |i: u32| {
            let (x, y) = (i % size.0, i / size.0);
            [x * 6, y * 20, x * y].map(|v| v as u8)
        };
        let expected: Vec<u8> = (0..size.0 * size.1).flat_map(pixel).collect();
        let lzma = hex(LZMA_OF_LIBTIFF);
        let t = |compression| tags(size, &[8; 3], compression, RGB);
        assert_eq!(samples(one(t(LZMA), &lzma)), expected);
        assert!(read(one(t(LZMA), &lzma[..200])).is_err());

        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .encode(&expected, size.0, size.1, image::ExtendedColorType::Rgb8)
            .unwrap();
        assert_eq!(samples(one(t(50001), &webp)), expected);

        // Those that none has are named.
        for (compression, name) in [
            (50000, "Zstandard"),
            (6, "before it was corrected"),
            (4711, "4711"),
        ] {
            let e = read(one(t(compression), &[0; 360]))
                .unwrap_err()
                .to_string();
            assert!(e.contains(name), "{e}");
        }
    }

    /// Tiles in LZW, on which `tiff` stops, with those of the edges larger than what they hold.
    #[test]
    fn tiles() {
        let (width, height, side) = (40u32, 20u32, 16u32);
        let level = |x: u32, y: u32| (x * 5 + y * 3) as u8;
        let expected: Vec<u8> = (0..width * height)
            .map(|i| level(i % width, i / width))
            .collect();
        let tile = |i: u32| -> Vec<u8> {
            let (left, top) = (i % 3 * side, i / 3 * side);
            let pixels = (0..side * side).map(|i| level(left + i % side, top + i / side));
            pixels.collect()
        };
        let lzw = |data: Vec<u8>| {
            weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                .encode(&data)
                .unwrap()
        };
        let t = |compression| {
            let t = tags((width, height), &[8], compression, BLACK_IS_ZERO);
            with(t, &[tag(TILE_WIDTH, &[side]), tag(TILE_LENGTH, &[side])])
        };
        let packed = (0..6).map(|i| lzw(tile(i))).collect::<Vec<_>>();
        assert_eq!(samples(tiff(&[(t(LZW), packed.clone())], false)), expected);
        let plain = (0..6).map(tile).collect();
        assert_eq!(samples(tiff(&[(t(UNCOMPRESSED), plain)], true)), expected);
        // Cut off, or without one of its tiles.
        let mut cut = packed.clone();
        cut[4].truncate(20);
        assert!(read(tiff(&[(t(LZW), cut)], false)).is_err());
        let e = read(tiff(&[(t(LZW), packed[..5].to_vec())], false)).unwrap_err();
        assert!(e.to_string().contains("5 of the 6 tiles"), "{e}");
    }

    /// The page of a file is its first image that is not a copy of another, a thumbnail or a
    /// mask: with the tag of today or the one before.
    #[test]
    fn thumbnails_are_not_pages() {
        let image = |level: u8, more: &[Numbers]| {
            let t = tags((2, 1), &[8], UNCOMPRESSED, BLACK_IS_ZERO);
            (with(t, more), vec![vec![level; 2]])
        };
        for thumbnail in [
            tag(NEW_SUBFILE_TYPE, &[1]),
            tag(NEW_SUBFILE_TYPE, &[4]),
            tag(SUBFILE_TYPE, &[2]),
        ] {
            let small = image(9, std::slice::from_ref(&thumbnail));
            let page = |level| image(level, &[tag(NEW_SUBFILE_TYPE, &[2])]);
            let file = tiff(&[small.clone(), page(70), small.clone(), page(80)], false);
            let mut pages = TiffFile::new(Cursor::new(file.clone())).unwrap();
            assert_eq!(pages.pages().unwrap().len(), 2);
            assert_eq!(samples(file), [70, 70]);
            // There is nothing else in this one.
            assert_eq!(samples(tiff(&[small], true)), [9, 9]);
        }
    }

    /// Files whose tags ask for what they cannot have end in an error, and with no more memory
    /// than there is.
    #[test]
    fn damaged_files() {
        let error = |t: Vec<Numbers>, data: &[u8]| read(one(t, data)).err().unwrap().to_string();
        let t = |w, h| tags((w, h), &[8; 3], UNCOMPRESSED, RGB);
        assert!(error(t(60_000, 60_000), &[0; 9]).contains("too large"));
        assert!(error(t(0, 10), &[0; 9]).contains("no width"));
        assert!(!error(t(10, 10), &[0; 9]).is_empty());
        // As many strips as rows, and one of them.
        let strips = with(t(10, 60_000), &[tag(ROWS_PER_STRIP, &[1])]);
        assert!(error(strips, &[0; 9]).contains("1 of the 60000 strips"));
        let tiles = |w: u32, h: u32| {
            let t = tags((10, 10), &[1], CCITT_GROUP_3, WHITE_IS_ZERO);
            with(t, &[tag(TILE_WIDTH, &[w]), tag(TILE_LENGTH, &[h])])
        };
        assert!(error(tiles(0, 16), &[0; 9]).contains("tiles of 0x16 pixels"));
        // The numbers of these tests are of 16 bits: tiles of 536 MB.
        assert!(!error(tiles(65_535, 65_535), &[0; 9]).is_empty());
        for start in [&b"II*\0"[..], b"MM\0*\0\0\0\x08", b"II+\0\x08\0\0\0", b"BM"] {
            assert!(read(start.to_vec()).is_err());
        }
        // A directory that leads to itself.
        let mut file = one(t(1, 1), &[1, 2, 3]);
        let first: [u8; 4] = file[4..8].try_into().unwrap();
        let link = file.len() - 4;
        file[link..].copy_from_slice(&first);
        assert_eq!(samples(file), [1, 2, 3]);
    }
}

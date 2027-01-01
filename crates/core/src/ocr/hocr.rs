//! The words and lines of an hOCR file (<http://kba.github.io/hocr-spec/1.2/>), the HTML that
//! Tesseract writes: each line (`ocr_line`, `ocr_header`, `ocr_caption`, `ocr_textfloat`) with
//! its box and baseline, each word (`ocrx_word`) with its box and text. A page put together from
//! several readings, some of them turned, is written as such a file too ([`write()`]).

use std::fmt::Write as _;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::params::Orientation;

/// A box in pixels of the image, `[left, top, right, bottom]`, y downwards.
pub type BBox = [f64; 4];

/// The text recognized on a page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OcrPage {
    /// Width and height of the image that was read, pixels (the box of `ocr_page`).
    pub width: f64,
    pub height: f64,
    pub lines: Vec<OcrLine>,
}

/// A line of text.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OcrLine {
    /// The box on the page as it is, like those of the words, whatever the `rotation`.
    pub bbox: BBox,
    /// The turn clockwise that makes it upright (`textangle`).
    #[serde(default, skip_serializing_if = "Orientation::is_none")]
    pub rotation: Orientation,
    /// The baseline, with the page turned so that the line is upright
    /// ([`OcrLine::upright`]): `y = bbox[3] + offset + slope * (x - bbox[0])`, pixels.
    pub slope: f64,
    pub offset: f64,
    /// Height of the letters, from the ascenders to the descenders, pixels (`x_size`; the
    /// height of the box when the file has none).
    pub size: f64,
    pub words: Vec<OcrWord>,
}

/// A word, as Tesseract read it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OcrWord {
    pub bbox: BBox,
    pub text: String,
    /// How sure Tesseract is of it, 0 to 100 (`x_wconf`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
}

impl OcrPage {
    /// The number of words.
    pub fn word_count(&self) -> usize {
        self.lines.iter().map(|l| l.words.len()).sum()
    }

    /// The text, a line of text per line.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for line in &self.lines {
            let words: Vec<&str> = line.words.iter().map(|w| w.text.as_str()).collect();
            s.push_str(&words.join(" "));
            s.push('\n');
        }
        s
    }

    /// The text of a part of a page, cut out at `at` and turned by `rotation` clockwise to be
    /// read, as text of that page, whose size is `size`.
    pub fn placed(mut self, rotation: Orientation, at: (f64, f64), size: (f64, f64)) -> Self {
        let turned = (self.width, self.height);
        let place = |b: BBox| {
            let [x0, y0, x1, y1] = turn_box(b, turned, rotation.inverse());
            [x0 + at.0, y0 + at.1, x1 + at.0, y1 + at.1]
        };
        for line in &mut self.lines {
            line.bbox = place(line.bbox);
            line.rotation = rotation.then(line.rotation);
            for word in &mut line.words {
                word.bbox = place(word.bbox);
            }
        }
        (self.width, self.height) = size;
        self
    }

    /// Adds `other`, another reading of the same page. Of words of both that are over each other,
    /// which are one read in two ways, the one that Tesseract is surer of and has more letters
    /// stays.
    pub fn join(&mut self, mut other: OcrPage) {
        let worth = |w: &OcrWord| {
            let letters = w.text.chars().filter(|c| c.is_alphanumeric()).count();
            w.confidence.unwrap_or(100.0) * letters as f32
        };
        let area = |b: &BBox| (b[2] - b[0]) * (b[3] - b[1]);
        let over = |a: &BBox, b: &BBox| {
            let w = a[2].min(b[2]) - a[0].max(b[0]);
            let h = a[3].min(b[3]) - a[1].max(b[1]);
            w > 0.0 && h > 0.0 && w * h >= 0.5 * area(a).min(area(b))
        };
        for mine in &mut self.lines {
            for theirs in &mut other.lines {
                if mine.bbox[0] >= theirs.bbox[2]
                    || theirs.bbox[0] >= mine.bbox[2]
                    || mine.bbox[1] >= theirs.bbox[3]
                    || theirs.bbox[1] >= mine.bbox[3]
                {
                    continue;
                }
                mine.words.retain(|a| {
                    let better = |b: &OcrWord| over(&a.bbox, &b.bbox) && worth(b) > worth(a);
                    !theirs.words.iter().any(better)
                });
                theirs
                    .words
                    .retain(|b| !mine.words.iter().any(|a| over(&a.bbox, &b.bbox)));
            }
        }
        self.lines.append(&mut other.lines);
        self.lines.retain(|l| !l.words.is_empty());
    }

    /// Leaves out the lines that Tesseract is less than `least` sure of, 0 to 100, and tells how
    /// many words they have. A word is judged with its line: the noise of a picture makes whole
    /// lines of unsure words, while an unsure word in a line read well is mostly right.
    pub fn drop_unsure(&mut self, least: f32) -> usize {
        let before = self.word_count();
        self.lines.retain(|l| l.confidence() >= least);
        before - self.word_count()
    }

    /// The words that [`OcrPage::drop_unsure`] would leave out.
    pub fn unsure(&self, least: f32) -> usize {
        let unsure = self.lines.iter().filter(|l| l.confidence() < least);
        unsure.map(|l| l.words.len()).sum()
    }

    /// Takes the lines that stand upright for what they are: on a page whose text lies on its
    /// side, Tesseract may read it so, and then gives the lines a baseline that is nearly
    /// vertical, without the `textangle` of the format.
    fn turn_steep_lines(&mut self) {
        // Whether a line goes down the page, by its words.
        let goes_down = |l: &OcrLine| {
            let middle = |w: &OcrWord| w.bbox[1] + w.bbox[3];
            let down = middle(l.words.last()?) - middle(l.words.first()?);
            (down != 0.0).then_some(down > 0.0)
        };
        let steep = |l: &OcrLine| l.rotation.is_none() && l.slope.abs() > 1.0;
        // A line of one word goes as the others do.
        let ways = self.lines.iter().filter(|l| steep(l)).filter_map(goes_down);
        let most_go_down = ways.map(|down| if down { 1 } else { -1 }).sum::<i32>() > 0;
        for line in self.lines.iter_mut().filter(|l| steep(l)) {
            let [x0, y0, x1, y1] = line.bbox;
            let slope = line.slope;
            // Where the baseline is at the start of the line, its top or its bottom.
            (line.rotation, line.offset) = if goes_down(line).unwrap_or(most_go_down) {
                (Orientation::Left, (y1 - y0 + line.offset) / slope)
            } else {
                (Orientation::Right, x0 - line.offset / slope - x1)
            };
            line.slope = -1.0 / slope;
        }
    }
}

impl OcrLine {
    /// How sure Tesseract is of the line, 0 to 100: the average of its words, by their letters.
    pub fn confidence(&self) -> f32 {
        let (mut sum, mut letters) = (0.0, 0.0);
        for w in &self.words {
            let n = w.text.chars().count() as f32;
            sum += n * w.confidence.unwrap_or(100.0);
            letters += n;
        }
        if letters > 0.0 { sum / letters } else { 0.0 }
    }

    /// The line on its page, of the size `size`, turned so that the line is upright.
    pub fn upright(&self, size: (f64, f64)) -> OcrLine {
        let turn = |b: BBox| turn_box(b, size, self.rotation);
        OcrLine {
            bbox: turn(self.bbox),
            rotation: Orientation::None,
            words: self
                .words
                .iter()
                .map(|w| OcrWord {
                    bbox: turn(w.bbox),
                    ..w.clone()
                })
                .collect(),
            ..*self
        }
    }
}

/// The box `b` of a page of the size `size`, on that page turned by `rotation` clockwise.
fn turn_box(b: BBox, (w, h): (f64, f64), rotation: Orientation) -> BBox {
    let [x0, y0, x1, y1] = b;
    match rotation {
        Orientation::None => b,
        // (x, y) -> (h - y, x)
        Orientation::Right => [h - y1, x0, h - y0, x1],
        Orientation::UpsideDown => [w - x1, h - y1, w - x0, h - y0],
        // (x, y) -> (y, w - x)
        Orientation::Left => [y0, w - x1, y1, w - x0],
    }
}

/// `page` as an hOCR file, with its turned lines (`textangle`).
pub fn write(page: &OcrPage) -> String {
    let bbox = |b: &BBox| format!("bbox {:.0} {:.0} {:.0} {:.0}", b[0], b[1], b[2], b[3]);
    let mut s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML \
         1.0 Transitional//EN\"\n    \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n\
         <html xmlns=\"http://www.w3.org/1999/xhtml\">\n <head>\n  <title></title>\n  \
         <meta http-equiv=\"Content-Type\" content=\"text/html;charset=utf-8\"/>\n  \
         <meta name='ocr-capabilities' content='ocr_page ocr_line ocrx_word ocrp_wconf'/>\n \
         </head>\n <body>\n  <div class='ocr_page' id='page_1' title='{}'>\n",
        bbox(&[0.0, 0.0, page.width, page.height])
    );
    let mut words = 0;
    for (i, line) in page.lines.iter().enumerate() {
        let _ = write!(s, "   <span class='ocr_line' id='line_1_{}' title='", i + 1);
        s.push_str(&bbox(&line.bbox));
        if !line.rotation.is_none() {
            let _ = write!(s, "; textangle {}", line.rotation.degrees());
        }
        let _ = writeln!(
            s,
            "; baseline {:.4} {:.1}; x_size {:.1}'>",
            line.slope, line.offset, line.size
        );
        for w in &line.words {
            words += 1;
            let _ = write!(s, "    <span class='ocrx_word' id='word_1_{words}' title='");
            s.push_str(&bbox(&w.bbox));
            if let Some(c) = w.confidence {
                let _ = write!(s, "; x_wconf {c:.0}");
            }
            let _ = writeln!(s, "'>{}</span>", encode_entities(&w.text));
        }
        s.push_str("   </span>\n");
    }
    s.push_str("  </div>\n </body>\n</html>\n");
    s
}

fn encode_entities(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
        .replace('"', "&quot;")
}

/// The classes of the elements that are lines of text.
const LINE_CLASSES: [&str; 4] = ["ocr_line", "ocr_header", "ocr_caption", "ocr_textfloat"];

/// Elements without an end tag in HTML (hOCR files are XHTML, where they close themselves).
const VOID_ELEMENTS: [&str; 6] = ["meta", "link", "br", "img", "hr", "input"];

#[derive(Clone, Copy, PartialEq)]
enum Open {
    Line,
    Word,
    Other,
}

/// Reads an hOCR file: the first page, its lines with their words. Words without text and
/// lines without words are left out.
pub fn parse(hocr: &str) -> Result<OcrPage> {
    let mut page: Option<OcrPage> = None;
    let mut open: Vec<Open> = Vec::new();
    let mut line: Option<OcrLine> = None;
    let mut word: Option<OcrWord> = None;
    let mut rest = hocr;
    while let Some(lt) = rest.find('<') {
        if let Some(w) = word.as_mut() {
            w.text.push_str(&decode_entities(&rest[..lt]));
        }
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |end| &after[end + 3..]);
            continue;
        }
        let Some(gt) = tag_end(rest) else {
            break;
        };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        if tag.starts_with('/') {
            match open.pop() {
                Some(Open::Word) => {
                    if let (Some(mut w), Some(l)) = (word.take(), line.as_mut()) {
                        w.text = w.text.trim().to_string();
                        if !w.text.is_empty() {
                            l.words.push(w);
                        }
                    }
                }
                Some(Open::Line) => {
                    if let (Some(l), Some(p)) = (line.take(), page.as_mut())
                        && !l.words.is_empty()
                    {
                        p.lines.push(l);
                    }
                }
                _ => {}
            }
            continue;
        }
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let closed = tag.ends_with('/') || VOID_ELEMENTS.contains(&name.as_str());
        let class = attribute(tag, "class").unwrap_or_default();
        let title = attribute(tag, "title").unwrap_or_default();
        let classes: Vec<&str> = class.split_whitespace().collect();
        let kind = if classes.contains(&"ocr_page") {
            if page.is_some() {
                // Only the first page.
                break;
            }
            let [x0, y0, x1, y1] = property(&title, "bbox")
                .and_then(|v| bbox(&v))
                .unwrap_or_default();
            page = Some(OcrPage {
                width: x1 - x0,
                height: y1 - y0,
                lines: Vec::new(),
            });
            Open::Other
        } else if classes.iter().any(|c| LINE_CLASSES.contains(c)) && page.is_some() {
            let Some(b) = property(&title, "bbox").and_then(|v| bbox(&v)) else {
                if !closed {
                    open.push(Open::Other);
                }
                continue;
            };
            let numbers = |key: &str| -> Vec<f64> {
                property(&title, key)
                    .map(|v| {
                        v.split_whitespace()
                            .filter_map(|n| n.parse().ok())
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let (slope, offset) = match numbers("baseline").as_slice() {
                [s, o] if s.is_finite() && o.is_finite() => (*s, *o),
                _ => (0.0, 0.0),
            };
            // Counter-clockwise, how the text is turned: as much as it has to be turned back.
            let rotation = match numbers("textangle").as_slice() {
                [a] if a.is_finite() => {
                    Orientation::from_quarter_turns((a / 90.0).round().rem_euclid(4.0) as u32)
                }
                _ => Orientation::None,
            };
            let size = match numbers("x_size").as_slice() {
                [s] if *s > 0.0 => *s,
                _ if rotation.quarter_turns() % 2 == 1 => b[2] - b[0],
                _ => b[3] - b[1],
            };
            line = Some(OcrLine {
                bbox: b,
                rotation,
                slope,
                offset,
                size,
                words: Vec::new(),
            });
            Open::Line
        } else if classes.contains(&"ocrx_word") && line.is_some() {
            let Some(b) = property(&title, "bbox").and_then(|v| bbox(&v)) else {
                if !closed {
                    open.push(Open::Other);
                }
                continue;
            };
            word = Some(OcrWord {
                bbox: b,
                text: String::new(),
                confidence: property(&title, "x_wconf").and_then(|v| v.trim().parse().ok()),
            });
            Open::Word
        } else {
            Open::Other
        };
        if closed {
            // An element that closes itself has no text.
            match kind {
                Open::Word => word = None,
                Open::Line => line = None,
                Open::Other => {}
            }
        } else {
            open.push(kind);
        }
    }
    match page {
        Some(mut p) => {
            p.turn_steep_lines();
            Ok(p)
        }
        None => bail!("no ocr_page in the hOCR file"),
    }
}

/// The index of the `>` that ends the tag at the start of `s`, outside quotes.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote = None;
    for (i, c) in s.char_indices().skip(1) {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The value of the attribute `name` of a tag, entities decoded.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        let at = rest.find(name)?;
        let before = rest[..at].chars().next_back();
        let after = rest[at + name.len()..].trim_start();
        rest = &rest[at + name.len()..];
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let q = value.chars().next()?;
        if q == '"' || q == '\'' {
            let end = value[1..].find(q)?;
            return Some(decode_entities(&value[1..1 + end]));
        }
        let end = value
            .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .unwrap_or(value.len());
        return Some(decode_entities(&value[..end]));
    }
}

/// The value of the property `key` in a `title` (`bbox 0 0 10 10; x_wconf 95`).
fn property(title: &str, key: &str) -> Option<String> {
    title.split(';').find_map(|p| {
        let p = p.trim();
        let rest = p.strip_prefix(key)?;
        (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim().to_string())
    })
}

fn bbox(v: &str) -> Option<BBox> {
    let n: Vec<f64> = v
        .split_whitespace()
        .map(|s| s.parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    match n.as_slice() {
        [x0, y0, x1, y1] if n.iter().all(|v| v.is_finite()) && x1 >= x0 && y1 >= y0 => {
            Some([*x0, *y0, *x1, *y1])
        }
        _ => None,
    }
}

/// `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;` and the numeric references; other text as it is.
fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|&end| end <= 10).and_then(|end| {
            let name = &rest[1..end];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => {
                    let code =
                        if let Some(hex) = name.strip_prefix("#x").or(name.strip_prefix("#X")) {
                            u32::from_str_radix(hex, 16).ok()
                        } else {
                            name.strip_prefix('#').and_then(|d| d.parse().ok())
                        };
                    code.and_then(char::from_u32)
                }
            };
            c.map(|c| (c, end))
        });
        match decoded {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The start of what Tesseract 5.4 wrote for a page of "Guide to the Dragon 32".
    pub(crate) const SAMPLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE html PUBLIC "-//W3C//DTD XHTML 1.0 Transitional//EN"
    "http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd">
<html xmlns="http://www.w3.org/1999/xhtml" xml:lang="en" lang="en">
 <head>
  <title></title>
  <meta http-equiv="Content-Type" content="text/html;charset=utf-8"/>
  <meta name='ocr-system' content='tesseract v5.4.0.20240606' />
  <meta name='ocr-capabilities' content='ocr_page ocr_carea ocr_par ocr_line ocrx_word ocrp_wconf'/>
 </head>
 <body>
  <div class='ocr_page' id='page_1' title='image "stdin"; bbox 0 0 2404 3768; ppageno 0; scan_res 600 600'>
   <div class='ocr_carea' id='block_1_1' title="bbox 305 3 2071 282">
    <p class='ocr_par' id='par_1_1' lang='eng' title="bbox 305 3 2071 282">
     <span class='ocr_line' id='line_1_1' title="bbox 937 3 1453 107; baseline -0.006 -19; x_size 101; x_descenders 19; x_ascenders 22">
      <span class='ocrx_word' id='word_1_1' title='bbox 937 6 1349 107; x_wconf 96'>Chapter</span>
      <span class='ocrx_word' id='word_1_2' title='bbox 1396 3 1453 86; x_wconf 96'>2</span>
     </span>
     <span class='ocr_header' id='line_1_2' title="bbox 305 132 2071 282; baseline -0.007 -33">
      <span class='ocrx_word' id='word_1_3' title='bbox 305 135 915 282; x_wconf 96'><strong>Getting</strong></span>
      <span class='ocrx_word' id='word_1_4' title='bbox 980 134 1276 242; x_wconf 61'>R&amp;D&#39;s</span>
      <span class='ocrx_word' id='word_1_5' title='bbox 1347 132 2071 276; x_wconf 96'> </span>
     </span>
     <span class='ocr_line' id='line_1_3' title="bbox 1 1 2 2; baseline 0 0; x_size 1">
      <span class='ocrx_word' id='word_1_6' title='bbox 1 1 2 2; x_wconf 0'></span>
     </span>
    </p>
   </div>
  </div>
 </body>
</html>
"#;

    #[test]
    fn reads_tesseract_hocr() {
        let page = parse(SAMPLE).unwrap();
        assert_eq!((page.width, page.height), (2404.0, 3768.0));
        assert_eq!(page.lines.len(), 2, "the line without words is left out");
        let l = &page.lines[0];
        assert_eq!(l.bbox, [937.0, 3.0, 1453.0, 107.0]);
        assert_eq!((l.slope, l.offset, l.size), (-0.006, -19.0, 101.0));
        assert_eq!(l.words.len(), 2);
        assert_eq!(l.words[0].text, "Chapter");
        assert_eq!(l.words[0].bbox, [937.0, 6.0, 1349.0, 107.0]);
        assert_eq!(l.words[0].confidence, Some(96.0));
        // A header line without x_size takes the height of its box; markup inside a word and
        // entities give its text; a word of spaces is left out.
        let h = &page.lines[1];
        assert_eq!(h.size, 150.0);
        let words: Vec<&str> = h.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["Getting", "R&D's"]);
        assert_eq!(h.words[1].confidence, Some(61.0));
        assert_eq!(page.word_count(), 4);
        assert_eq!(page.text(), "Chapter 2\nGetting R&D's\n");
    }

    #[test]
    fn odd_input() {
        assert!(parse("").is_err());
        assert!(parse("<html><body>no page</body></html>").is_err());
        // Only the first page; double quotes; a comment with a tag in it.
        let two = "<div class=\"ocr_page\" title=\"bbox 0 0 10 20\"><!-- <span class='ocrx_word'> -->\
            <span class=\"ocr_line\" title=\"bbox 0 0 10 5\"><span class=\"ocrx_word\" \
            title=\"bbox 0 0 4 5\">a&lt;b &#x263A; &bogus; &</span></span></div>\
            <div class='ocr_page' title='bbox 0 0 5 5'><span class='ocr_line' title='bbox 0 0 1 1'>\
            <span class='ocrx_word' title='bbox 0 0 1 1'>x</span></span></div>";
        let p = parse(two).unwrap();
        assert_eq!((p.width, p.height), (10.0, 20.0));
        assert_eq!(p.lines.len(), 1);
        assert_eq!(p.lines[0].words[0].text, "a<b \u{263a} &bogus; &");
        assert_eq!(p.lines[0].size, 5.0);
    }

    fn word(bbox: BBox, text: &str, confidence: f32) -> OcrWord {
        OcrWord {
            bbox,
            text: text.into(),
            confidence: Some(confidence),
        }
    }

    fn page(lines: Vec<OcrLine>) -> OcrPage {
        OcrPage {
            width: 400.0,
            height: 300.0,
            lines,
        }
    }

    fn line(bbox: BBox, words: Vec<OcrWord>) -> OcrLine {
        OcrLine {
            bbox,
            offset: -5.0,
            size: 20.0,
            words,
            ..Default::default()
        }
    }

    /// A page is written as it is read again, turned lines and odd letters included.
    #[test]
    fn written_pages_read_back() {
        let mut turned = line(
            [10.0, 20.0, 40.0, 220.0],
            vec![word([10.0, 20.0, 40.0, 220.0], "R&D's <\"b\">", 61.0)],
        );
        turned.rotation = Orientation::Left;
        turned.slope = 0.0125;
        let mut first = line(
            [100.0, 20.0, 300.0, 50.0],
            vec![
                word([100.0, 20.0, 180.0, 50.0], "Técnico", 96.0),
                word([200.0, 20.0, 300.0, 50.0], "MT-140", 90.0),
            ],
        );
        first.words[1].confidence = None;
        let page = page(vec![first, turned]);
        let text = write(&page);
        assert_eq!(parse(&text).unwrap(), page, "{text}");
        assert!(text.contains("bbox 10 20 40 220; textangle 270; baseline 0.0125 -5.0; x_size 20"));
        assert_eq!(text.matches("textangle").count(), 1);
    }

    /// A part of a page read turned goes where it is on the page.
    #[test]
    fn readings_are_placed_on_the_page() {
        // The part is 100 x 60 pixels, at (200, 100) of the page; the word is 30 x 10 pixels,
        // 5 from the left and 20 from the top as it is read.
        let word_at = |rotation: Orientation| {
            let read = match rotation.quarter_turns() % 2 {
                0 => (100.0, 60.0),
                _ => (60.0, 100.0),
            };
            let word_box = [5.0, 20.0, 35.0, 30.0];
            let part = OcrPage {
                width: read.0,
                height: read.1,
                lines: vec![line(word_box, vec![word(word_box, "a", 90.0)])],
            };
            let placed = part.placed(rotation, (200.0, 100.0), (400.0, 300.0));
            assert_eq!((placed.width, placed.height), (400.0, 300.0));
            let l = &placed.lines[0];
            assert_eq!((l.rotation, l.bbox), (rotation, l.words[0].bbox));
            // And back.
            let upright = l.upright((400.0, 300.0));
            assert_eq!(upright.bbox[2] - upright.bbox[0], 30.0);
            assert_eq!((upright.slope, upright.offset), (l.slope, l.offset));
            l.bbox
        };
        assert_eq!(word_at(Orientation::None), [205.0, 120.0, 235.0, 130.0]);
        // Read from the bottom up: the start is down, 5 pixels from the edge.
        assert_eq!(word_at(Orientation::Right), [220.0, 125.0, 230.0, 155.0]);
        assert_eq!(
            word_at(Orientation::UpsideDown),
            [265.0, 130.0, 295.0, 140.0]
        );
        assert_eq!(word_at(Orientation::Left), [270.0, 105.0, 280.0, 135.0]);
    }

    /// Tesseract finds the lines of a page on its side, and gives them a baseline that stands
    /// upright: what it wrote for a page of a manual, whose text goes down.
    #[test]
    fn steep_lines_are_turned() {
        let html = |words: &str| {
            format!(
                "<div class='ocr_page' title='bbox 0 0 1623 2229'><span class='ocr_line' \
                 title=\"bbox 1379 162 1436 2123; baseline -93.095 651.667; x_size 42.4\">{words}\
                 </span><span class='ocr_line' title=\"bbox 1120 444 1172 1963; baseline 1519 \
                 -25823; x_size 44\"><span class='ocrx_word' title='bbox 1120 444 1172 \
                 1963'>one</span></span></div>"
            )
        };
        let top = "<span class='ocrx_word' title='bbox 1385 162 1436 400'>first</span>";
        let bottom = "<span class='ocrx_word' title='bbox 1379 1900 1430 2123'>last</span>";
        let down = parse(&html(&format!("{top}{bottom}"))).unwrap();
        // The line of one word goes as the other does.
        for l in &down.lines {
            assert_eq!(l.rotation, Orientation::Left);
            assert!(l.slope.abs() < 0.02, "{}", l.slope);
            assert!((-30.0..-10.0).contains(&l.offset), "{}", l.offset);
        }
        let up = parse(&html(&format!("{bottom}{top}"))).unwrap();
        assert!(up.lines.iter().all(|l| l.rotation == Orientation::Right));
        assert!((-51.0..-49.0).contains(&up.lines[0].offset), "{up:?}");
        // The turn of the format itself, and a line that is only slanted.
        let html = "<div class='ocr_page' title='bbox 0 0 10 10'><span class='ocr_line' title='bbox \
                    0 0 2 9; textangle 90'><span class='ocrx_word' title='bbox 0 0 2 9'>a</span>\
                    </span><span class='ocr_line' title='bbox 0 0 9 2; baseline 0.3 \
                    0'><span class='ocrx_word' title='bbox 0 0 9 2'>b</span></span></div>";
        let page = parse(html).unwrap();
        assert_eq!(page.lines[0].rotation, Orientation::Right);
        assert_eq!(page.lines[0].size, 2.0, "across the line");
        assert_eq!(page.lines[1].rotation, Orientation::None);
    }

    #[test]
    fn of_two_readings_the_surer_stays() {
        let label = [10.0, 10.0, 90.0, 30.0];
        let mut upright = page(vec![line(
            [0.0, 0.0, 200.0, 40.0],
            vec![
                word(label, "2732", 88.0),
                word([100.0, 10.0, 110.0, 30.0], "N", 95.0),
                word([150.0, 10.0, 190.0, 30.0], "aside", 90.0),
            ],
        )]);
        let turned = page(vec![
            // Bits of the first word, and the word that the letter is a bit of.
            line(
                [10.0, 10.0, 120.0, 30.0],
                vec![
                    word([12.0, 10.0, 30.0, 30.0], "M", 96.0),
                    word([95.0, 10.0, 120.0, 30.0], "R17", 80.0),
                ],
            ),
            line(
                [300.0, 200.0, 320.0, 280.0],
                vec![word([300.0, 200.0, 320.0, 280.0], "GND", 50.0)],
            ),
        ]);
        upright.join(turned);
        assert_eq!(upright.text(), "2732 aside\nR17\nGND\n");
    }

    #[test]
    fn unsure_lines_are_dropped_whole() {
        let at = [0.0, 0.0, 10.0, 10.0];
        let mut p = page(vec![
            line(at, vec![word(at, "Capacitor", 95.0), word(at, "of", 10.0)]),
            line(at, vec![word(at, "ee", 20.0), word(at, "|", 90.0)]),
            line(at, vec![word(at, "NUA", 50.0)]),
        ]);
        assert!((p.lines[0].confidence() - 875.0 / 11.0).abs() < 1e-3);
        assert_eq!(p.unsure(50.0), 2);
        assert_eq!(p.drop_unsure(0.0), 0);
        assert_eq!(p.drop_unsure(50.0), 2);
        assert_eq!(p.text(), "Capacitor of\nNUA\n");
        // Nothing tells how sure it is of words without a confidence.
        p.lines[1].words[0].confidence = None;
        assert_eq!(p.drop_unsure(100.0), 2);
        assert_eq!(p.text(), "NUA\n");
    }

    #[test]
    fn titles() {
        let t = "image \"a;b.png\"; bbox 1 2 3 4; x_size 40";
        assert_eq!(property(t, "x_size").as_deref(), Some("40"));
        assert_eq!(
            property(t, "bbox").and_then(|v| bbox(&v)),
            Some([1.0, 2.0, 3.0, 4.0])
        );
        assert_eq!(property(t, "x_siz"), None);
        assert_eq!(bbox("3 2 1 4"), None);
        assert_eq!(bbox("1 2 3"), None);
        assert_eq!(
            attribute("span xclass='a' class='b'", "class").as_deref(),
            Some("b")
        );
        assert_eq!(
            attribute("span class=b title='x'", "class").as_deref(),
            Some("b")
        );
        assert_eq!(attribute("span title='x'", "class"), None);
    }
}

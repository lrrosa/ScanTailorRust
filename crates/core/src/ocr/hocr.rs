//! The words and lines of an hOCR file (<http://kba.github.io/hocr-spec/1.2/>), the HTML that
//! Tesseract writes: each line (`ocr_line`, `ocr_header`, `ocr_caption`, `ocr_textfloat`) with
//! its box and baseline, each word (`ocrx_word`) with its box and text.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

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
    pub bbox: BBox,
    /// The baseline: `y = bbox[3] + offset + slope * (x - bbox[0])`, pixels.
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
            let size = match numbers("x_size").as_slice() {
                [s] if *s > 0.0 => *s,
                _ => b[3] - b[1],
            };
            line = Some(OcrLine {
                bbox: b,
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
        Some(p) => Ok(p),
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

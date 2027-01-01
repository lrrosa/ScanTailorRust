//! Prompts (`prompts/list`, `prompts/get`): ready-made requests that walk an agent through a
//! whole job with the tools, with what to look for at each step. Clients offer them as slash
//! commands (Claude Code) or in a menu (Claude Desktop).
//!
//! Every argument is optional: some clients split the arguments of a slash command at spaces,
//! which paths often have, so the text tells the agent to ask for what is missing.

use serde_json::{Map, Value, json};

pub struct Prompt {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub arguments: &'static [Argument],
    text: fn(&Arguments) -> String,
}

pub struct Argument {
    pub name: &'static str,
    pub description: &'static str,
}

/// The arguments of a `prompts/get` request; blank values count as not given.
pub struct Arguments(Map<String, Value>);

impl Arguments {
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .get(name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }
}

pub fn list() -> Vec<Value> {
    PROMPTS
        .iter()
        .map(|p| {
            json!({
                "name": p.name,
                "title": p.title,
                "description": p.description,
                "arguments": p.arguments.iter().map(|a| json!({
                    "name": a.name,
                    "description": a.description,
                    "required": false,
                })).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// The result of `prompts/get`, or why the request is invalid.
pub fn get(params: &Value) -> Result<Value, String> {
    let name = params.get("name").and_then(Value::as_str).unwrap_or("");
    let prompt = PROMPTS
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| format!("unknown prompt {name:?}"))?;
    let args = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err("arguments must be an object".into()),
    };
    for (key, value) in &args {
        if !prompt.arguments.iter().any(|a| a.name == key) {
            let known: Vec<&str> = prompt.arguments.iter().map(|a| a.name).collect();
            return Err(format!(
                "unknown argument {key:?} of prompt {name:?} (it takes {})",
                known.join(", ")
            ));
        }
        if !value.is_string() && !value.is_null() {
            return Err(format!("argument {key:?} must be a string"));
        }
    }
    let text = (prompt.text)(&Arguments(args));
    Ok(json!({
        "description": prompt.description,
        "messages": [{"role": "user", "content": {"type": "text", "text": text}}],
    }))
}

static PROMPTS: &[Prompt] = &[
    Prompt {
        name: "process_book",
        title: "Process a scanned book",
        description: "Turn the scans of a book into clean pages and a PDF: create the project, \
            analyze it, review every page and correct what the detection got wrong, choose the \
            output, then write the pages, the PDF and the project.",
        arguments: &[
            Argument {
                name: "input",
                description: "The scans: a folder of images, image or PDF files, comic book \
                    archives (cbz, cbr, cb7), or an ABBYY FineReader project (asked for when not \
                    given).",
            },
            Argument {
                name: "output_dir",
                description: "Folder for the pages, the PDF and the project (asked for when not \
                    given).",
            },
            Argument {
                name: "goal",
                description: "What the result is for, e.g. \"black-and-white PDF for the web, \
                    photos in color\".",
            },
        ],
        text: process_book,
    },
    Prompt {
        name: "review_pages",
        title: "Review and correct pages",
        description: "Look at every page of a project, or at some, and correct the content \
            boxes, splits, deskew and blank pages that the detection got wrong; then write \
            again only the pages that changed.",
        arguments: &[
            Argument {
                name: "project",
                description: "Project file to open (default: the open project).",
            },
            Argument {
                name: "pages",
                description: "The pages to review, e.g. \"12-40\" or \"3L, 3R, 17\" (default: \
                    all).",
            },
        ],
        text: review_pages,
    },
    Prompt {
        name: "tune_output",
        title: "Tune the output",
        description: "Check the black-and-white pages at full resolution and tune the \
            threshold, despeckling and threshold method; choose which pages stay in color.",
        arguments: &[Argument {
            name: "pages",
            description: "Sample pages to check, e.g. \"5, 12L, 40\" (default: a few typical \
                pages chosen by the agent).",
        }],
        text: tune_output,
    },
];

/// Finding and correcting what the analysis got wrong, for `process_book` and `review_pages`.
const REVIEW: &str = "\
Review the pages with preview_sheet (30 pages a sheet by default; follow next_offset to the \
end). In the default boxes view, look for:
- a content box (red) that cuts off text, a heading, a page number, a caption or a picture. A \
side drawn in orange has ink just outside it, and the label of that page is orange: the \
warnings of the page in the result say which side and over how many millimeters. Look before \
correcting: the ink may be a cut-off line, page number or note, or only punched holes, dirt or \
the edge of the paper, which are best left outside the box. Where a frame is printed around the \
page, the box is the frame and the text outside it (frame_box in get_page); there, and around a \
box set by hand, only what a side of the box cuts is told;
- a box that takes in what is not content: the shadow of the spine, the edge of the paper, the \
scanner lid, a finger, a punched hole (a row of holes along an edge, as of a spiral binding, is \
left out by the detection; a lone hole may not be). With match_layout (the default) every page \
gets the size of the largest, so one box that is too large makes every page larger: in \
list_pages, compare the sizes of the content boxes and look at the pages whose box is much \
larger than the others. A sheet of another size, such as a warranty card or a foldout, gets \
match_layout false with set_pages: it keeps its own size and leaves the others theirs;
- a page with content but no box, or a blank page with a box around specks;
- a page still skewed, or a straight page turned by a wrong skew (rotation in list_pages; \
skew.reliable and skew.applied in get_page);
- on two-page spreads, a split line (blue) in the wrong place;
- a page in the wrong orientation (list_pages warns about the images whose proportions differ \
from those of most). A table or a picture printed sideways on its page is not one: leave it as \
the book has it.
Look closer at a doubtful page with preview_analysis (the whole scan, with the split and the \
boxes) or preview_page (the page as it will be written).

Correct the pages with set_pages, all those of a sheet in one call:
- content_box: [x, y, width, height] in pixels of the deskewed page. get_page gives \
analysis.page_size and the current analysis.content_box: move the sides of the current box by \
what the picture shows (say, the bottom side down by 4% of the page height to take in the page \
number) rather than guessing a new box;
- full_page: true for a page whose whole is content (a cover, a picture to the edges);
- blank: true for a page without content (it is written blank, the size of the others);
- rotation: the deskew angle in degrees clockwise, 0 for none;
- fill_zones: white (or another color) over stains, punch holes and stamps. Over what you saw \
in preview_page, give a zone with coordinates preview, in fractions of the page shown: \
{\"rect\": [0.1, 0.2, 0.05, 0.04], \"coordinates\": \"preview\"}. Over what you saw in a sheet (boxes \
view), coordinates sheet, in fractions of the picture of the page: its place in the sheet is the \
picture of the page in the result. A pixel there is a millimeter or more, so place what is small \
or near text from preview_page. On a dewarped page only these are where the previews show them: \
the pixels that zones take otherwise are those of the page before the dewarping. The same goes \
for picture_zones, bw_zones, ocr_ignore_zones and ocr_zones;
- picture_zones: on a mixed page, a picture the detection missed or cut (kind picture), or \
text it took for a picture (kind text); zones_from_pictures: true makes zones of the pictures \
found, to correct them one by one;
- set_image for an image's orientation, layout or split line.
When many pages share the same mistake, change a project option with set_options instead \
(content.detection cautious, normal or aggressive; layout; deskew.max_angle), before the \
corrections by hand. It discards the analysis: analyze again and review again.
After the corrections, preview_sheet with pages set to the corrected pages, to check them.";

/// Checking and tuning the written pages, for `process_book` and `tune_output`.
const OUTPUT: &str = "\
Pages are written in black and white by default, which suits text. Photographs, halftone \
pictures, color covers and maps look better as color_grayscale: set color_mode on those pages \
with set_pages (image.color in get_page tells whether a scan has color at all); text with \
pictures as mixed, which writes the text in black and white and keeps the pictures it finds \
(check them with preview_page: picture_zones with set_pages add a picture it missed or take \
away text it took for one; output.picture_shape rectangular makes them boxes); or let \
color_mode auto choose for each page from its colors (process tells what it chose in colors; \
correct a page it got wrong with set_pages). For color pages \
on paper that should look white, set_options output white_margins and normalize_illumination; \
a page that should keep its colors as scanned (a cover, a photograph) gets normalize_illumination \
false with set_pages (pages with a dark background are left as they are anyway).
Check the binarization of a few typical pages at full resolution: preview_page with a region on \
a paragraph (e.g. [0.1, 0.2, 0.4, 0.15]) and max_dpi 600. Then:
- broken, faint or eaten letters, lost thin lines: when analyze told light_prints, turn on \
output.threshold.auto with set_options first: each page gets the adjustment that keeps its \
letters whole. Otherwise raise the threshold adjustment (thicker strokes), in steps of 5 to 10;
- letters filling in, smudges, the other side of the paper showing through: lower it;
- a shaded or stained background turning into black patches, or text lost in the shade near \
the spine: the global methods (otsu, the default, and mean) cannot follow uneven paper; try a \
local one (sauvola, wolf, bradley, ...) with set_options output.threshold, with the window_size \
and coef suggested for it in the set_options schema;
- specks: output.despeckle (cautious, normal, aggressive, or off), or despeckle of a page with \
set_pages. For those left on the written pages, find_specks: it shows each mark that stands \
alone, enlarged. Look at the pictures, give the zones of those that are dirt to add_fill_zones \
with set_pages, and leave what may be a comma, an accent, a dot or a dash;
- pencil notes, faint stamps or the dots of a drawing that get lost where the text is right: \
bw_zones with set_pages, areas with settings of their own. despeckle off keeps small dots and \
the thin ends of strokes; a threshold_adjustment of 40 to 80 brings out what is almost as light \
as the paper (too much brings out the streaks of the scanner too: compare with preview_page);
- noisy or soft scans, halftone screens, uneven paper: output.filters, the filters of \
scantailor-experimental (knn or wiener against noise, blur with a negative coef to sharpen, \
screen against halftone dots, subtractbg for an uneven background), one at a time, with small \
coefficients first (0.2 to 0.5);
- lines of text curved near the spine of a book scanned or photographed open: output.dewarping \
auto (the pages whose lines are straight stay as they are), on the whole book with set_options \
or on the pages that need it with set_pages; trapezoid for pages photographed at an angle. \
Check the dewarped pages whole with preview_page; a page that comes out too narrow in the middle \
wants a larger output.depth_perception (1 to 3, default 2), one whose letters are narrower in \
some places than in others output.even_letter_widths, and one worse than before, dewarping off. \
Pages curling up near the spine on a dark background may do better with marginal; a page no \
mode gets right can have its curves set with set_page dewarp_curves and dewarping manual.
The threshold of the whole book goes in set_options output.threshold; a page that needs another \
adjustment gets its own threshold_adjustment with set_pages. Compare the same region before and \
after each change. output.tiff_compression g4 gives the smallest black-and-white files.";

fn process_book(a: &Arguments) -> String {
    let input = match a.get("input") {
        Some(i) => format!("Input: {i}."),
        None => "Input: not given. Ask the user which scans to process: a folder of images, \
                 image or PDF files, comic book archives (cbz, cbr, cb7), or an ABBYY \
                 FineReader project."
            .into(),
    };
    let output = match a.get("output_dir") {
        Some(o) => format!("Output folder: {o}."),
        None => "Output folder: not given. Ask the user for one, and do not write beside the \
                 scans unless they say so: the folder of the scans may be an archive."
            .into(),
    };
    let goal = match a.get("goal") {
        Some(g) => format!("Goal: {g}."),
        None => "Goal: not given. Unless the user says otherwise: black and white for text, \
                 color for pages with photographs or color pictures, and a PDF of the book."
            .into(),
    };
    format!(
        "Process a scanned book with the scantailor tools, from the scans to clean pages. Look \
at the pages before writing anything.

{input}
{output}
{goal}

1. Start. new_project with the input and the output folder, then analyze. In its result:
- turned: images whose text showed that they lay on their side or upside down, now turned \
upright; check a few with preview_analysis;
- warnings: images whose proportions differ from those of most and whose orientation was not \
found in their text: often a scan in the wrong orientation, a cover, a foldout or an insert. \
Check each with preview_analysis; set_image with an orientation fixes a wrong one;
- dpi and dpi_source of the images: default or estimated means that the file gives no \
resolution, and the sizes in millimeters (margins, page sizes) rest on a guess; a file can also \
give a wrong one. At its resolution, an image (size / dpi x 25.4 mm) should be about as large \
as the paper or the scanner glass. If the user knows the resolution of the scans, set it (set_options default_input_dpi or \
force_input_dpi; set_image dpi for one image);
- split: whether the scans were cut into pages L and R (two_pages), or trimmed of an offcut \
such as a binding edge (single_page_cut); it should match the book;
- light_prints: pages so light that their letters would break in black and white, and the \
adjustment they need: see step 3.

2. Review and correct.
{REVIEW}

3. Choose the output.
{OUTPUT}

4. Write. process, then read its warnings (ink just outside a content box), look at those \
pages and correct the ones that need it; find_specks for the dirt left on the pages; process \
with only_changed true writes only the pages that changed. A last look with preview_sheet view \
output.

5. Finish. export_pdf to a file in the output folder (unless the user does not want a PDF), with \
the title, the author and the language of the book as its cover and first pages give them (ask \
the user when they do not), then save_project in the output folder, so that the work can be \
opened and changed later.
For a searchable PDF, export_pdf with ocr true and ocr_languages the languages of the book, when \
server_info shows Tesseract with them (ocr); otherwise tell the user how to install it. Before \
it, with set_pages:
- a page in another language (a cover) gets its own ocr_languages;
- text on its side, which is not read otherwise: ocr_rotation for a page whose text all lies so \
(a wide table), ocr_zones for areas of a page (a diagram with its labels turned), right for \
text that reads from the bottom up, left from the top down;
- logos and handwriting go in its ocr_ignore_zones.
In a book with diagrams or halftone pictures, whose lines and dots would be read as words, \
ocr_skip_drawings true and ocr_min_confidence 50; the result tells how many words went \
(ocr.dropped_words), or how many are unsure (ocr.unsure_words).

6. Report: the number of pages, the pages corrected by hand and why, the pages still doubtful, \
and the files written."
    )
}

fn review_pages(a: &Arguments) -> String {
    let project = match a.get("project") {
        Some(p) => format!("Open the project {p} with open_project."),
        None => "Use the open project (get_project; if none is open, ask the user for the \
                 project file and open it with open_project)."
            .into(),
    };
    let pages = match a.get("pages") {
        Some(p) => format!(
            "Review these pages: {p} (preview_sheet takes a list of pages; a range like 12-40 \
             means images 12 to 40, with their L and R pages)."
        ),
        None => "Review all the pages.".into(),
    };
    format!(
        "Review the pages of a scantailor project and correct what the analysis got wrong.

{project} Then analyze, which analyzes only the images not analyzed yet. {pages}

{REVIEW}

Then write again only what changed: process with only_changed true (warnings lists the pages \
with ink just outside their content box: look at them too), and save_project. Report the pages \
corrected and why, and those still doubtful."
    )
}

fn tune_output(a: &Arguments) -> String {
    let pages = match a.get("pages") {
        Some(p) => format!("Check these pages: {p}."),
        None => "Choose 3 or 4 typical pages (preview_sheet helps to find them): running text, \
                 small print such as footnotes or tables, a page with pictures, and the worst \
                 paper (stains, yellowing, shade near the spine)."
            .into(),
    };
    format!(
        "Tune the output of the open scantailor project: the black-and-white binarization and \
which pages stay in color. If no project is open (get_project), ask the user for the project \
file and open it with open_project.

{pages}

{OUTPUT}

Then process with only_changed true, look at the result with preview_sheet view output, \
save_project, and report the settings chosen and why."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools;

    /// Every tool a prompt names exists: a word like get_..., set_... or preview_... is a tool.
    #[test]
    fn prompts_name_existing_tools() {
        const VERBS: &[&str] = &[
            "new_", "open_", "save_", "get_", "set_", "list_", "preview_", "export_", "find_",
        ];
        // The guide that comes with the programs names them too.
        let guide = include_str!("../../../packaging/AI-GUIDE.md");
        let texts = PROMPTS
            .iter()
            .map(|p| (p.name, (p.text)(&Arguments(Map::new()))))
            .chain([("AI-GUIDE.md", guide.to_string())]);
        for (name, text) in texts {
            let words = text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
            for w in words.filter(|w| VERBS.iter().any(|v| w.starts_with(v))) {
                assert!(tools::find(w).is_some(), "{name}: no tool {w}");
            }
        }
        for p in PROMPTS {
            assert!(guide.contains(p.name), "AI-GUIDE.md: no {}", p.name);
        }
        assert!(tools::INSTRUCTIONS.contains("process_book"));
    }

    #[test]
    fn arguments_fill_the_text() {
        let get = |name: &str, args: Value| get(&json!({"name": name, "arguments": args}));
        let r = get(
            "process_book",
            json!({"input": "D:/scans/book", "output_dir": " "}),
        )
        .unwrap();
        let text = r["messages"][0]["content"]["text"].as_str().unwrap();
        assert!(text.contains("Input: D:/scans/book."), "{text}");
        // Blank is not given.
        assert!(text.contains("Output folder: not given"), "{text}");
        assert!(text.contains("set_pages") && text.contains("only_changed"));
        assert!(
            get("process_book", json!({"inptu": "x"}))
                .unwrap_err()
                .contains("inptu")
        );
        assert!(get("process_book", json!({"input": 3})).is_err());
        assert!(get("nope", json!({})).is_err());
        assert!(get("tune_output", Value::Null).is_ok());
    }
}

//! Tool definitions: names, descriptions, input schemas and annotations (`tools/list`).

use scantailor_core::specks::{DEFAULT_SIZE_MM, SIZES_MM};
use scantailor_core::{Dpi, Filter, Margins, ThresholdMethod};
use serde_json::{Value, json};

pub struct Tool {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Does not change files (it may still analyze images and keep the results in memory).
    pub read_only: bool,
    /// May overwrite files.
    pub destructive: bool,
    schema: fn() -> Value,
}

impl Tool {
    pub fn schema(&self) -> Value {
        let mut s = (self.schema)();
        s["additionalProperties"] = json!(false);
        s
    }

    /// Names of the arguments the tool accepts.
    pub fn arguments(&self) -> Vec<String> {
        self.schema()["properties"]
            .as_object()
            .map(|p| p.keys().cloned().collect())
            .unwrap_or_default()
    }
}

pub fn find(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

pub fn list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "title": t.title,
                "description": t.description,
                "inputSchema": t.schema(),
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.read_only,
                    "destructiveHint": t.destructive,
                    "idempotentHint": true,
                    "openWorldHint": false,
                },
            })
        })
        .collect()
}

pub const INSTRUCTIONS: &str = "\
Cleans up scanned book pages with the ScanTailor Universal pipeline (Rust port): fix the \
orientation, split two-page spreads, deskew, find the content, add margins, then write \
black-and-white or color TIFF/PNG files, and put them in one PDF.
Typical session: new_project (or open_project) -> analyze -> preview_sheet (many pages at \
once), list_pages, preview_analysis and preview_page to check the results -> correct them with \
set_page (set_pages for many pages at once), set_image or set_options -> process -> find_specks \
for the dirt left on the pages -> export_pdf for a PDF of the book -> save_project to keep the \
settings.
analyze, process and export_pdf answer after 45 seconds at most: when the result says running, \
the work goes on in the background, and job_status waits for the rest.
Pages are named by the 0-based image index plus L or R for split spreads: \"0\", \"3L\", \"3R\". \
Rotations are degrees clockwise, margins millimeters, content boxes [x, y, width, height] in \
pixels of the deskewed page at the image's work_dpi.
Look at every page before process: in preview_sheet, content boxes (red) that cut off text or \
take in the spine's shadow or the paper's edge, sides in orange (ink just outside the box), \
wrong splits, leftover skew. With match_layout one box that is too large makes every page \
larger. To correct a box, move the sides of the current one (get_page: analysis.page_size, \
analysis.content_box) rather than guessing a new one.
The prompts process_book, review_pages and tune_output walk through a whole job.";

static TOOLS: &[Tool] = &[
    Tool {
        name: "server_info",
        title: "Server information",
        description: "Version, the accelerator (the GPU used for image processing, or why none \
            is used), operation counters, the work running in the background and the state of \
            the open project.",
        read_only: true,
        destructive: false,
        schema: || json!({"type": "object", "properties": {}}),
    },
    Tool {
        name: "new_project",
        title: "New project",
        description: "Starts a project (replacing the open one) from image files and \
            directories; directories are scanned for images, non-recursively, in natural order. \
            Every page of a multi-page TIFF, of a PDF or of a comic book archive (cbz, cbr, cb7: \
            its images in natural order of their paths) is an image. An ABBYY FineReader project \
            (versions 12 and 14: its folder or its _FRBatch.pac) gives its pages, in the order of \
            the document, read in place and labeled with their numbers there. Nothing is \
            processed yet. The output files will go to output_dir.",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "inputs": {
                        "type": "array", "items": {"type": "string"}, "minItems": 1,
                        "description": "Image files (TIFF, PNG, JPEG, BMP, ...), PDF files, comic book archives (cbz, cbr, cb7), directories and FineReader projects."
                    },
                    "output_dir": {"type": "string", "description": "Directory of the output files."},
                    "options": {
                        "type": "object",
                        "description": "Initial options: any subset of the options of set_options (default: all defaults)."
                    },
                },
                "required": ["inputs", "output_dir"]
            })
        },
    },
    Tool {
        name: "open_project",
        title: "Open project",
        description: "Opens a project file written by save_project or by `scantailor-cli \
            --output-project` (relative paths in it are relative to its directory).",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "Project file (JSON)."}},
                "required": ["path"]
            })
        },
    },
    Tool {
        name: "save_project",
        title: "Save project",
        description: "Saves the open project (options, image and page settings, analysis \
            results) as JSON. Without a path, saves to the file it was opened from or last saved \
            to. The file that process saved the project to by itself (autosaved) is removed \
            then.",
        read_only: false,
        destructive: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "Project file to write."}}
            })
        },
    },
    Tool {
        name: "get_project",
        title: "Show project",
        description: "Options, output directory and images of the open project, with the pages \
            and settings of each image.",
        read_only: true,
        destructive: false,
        schema: || json!({"type": "object", "properties": paging_properties("images")}),
    },
    Tool {
        name: "set_options",
        title: "Set project options",
        description: "Changes the options of the whole project with a partial object: omitted \
            fields keep their value, null resets a field to its default. Changing the \
            resolution, orientation (or its detection), layout, deskew or content options \
            discards the analysis (analyze or process redo it). Can also change the output \
            directory.",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "options": options_schema(),
                    "output_dir": {"type": "string", "description": "New output directory."}
                }
            })
        },
    },
    Tool {
        name: "analyze",
        title: "Analyze images",
        description: "Runs the analysis stages (orientation, split, deskew, content detection) \
            on the images that need it, or on the given images. Returns the rotation, skew \
            confidence and content box of each page (a detected skew is not applied to a page \
            without content: skew.applied tells), or, for more than 40 images, a summary of \
            them (details); light_prints: how many pages have print so light that its letters \
            would break at the usual threshold, and the adjustments they need \
            (output.threshold.auto applies them); turned: the images whose text showed that \
            they lie on their side or upside down, turned upright (orientation_source \
            \"detected\"); and warnings: images whose proportions differ from those of most \
            images and whose orientation is neither detected nor set, often a scan in the \
            wrong orientation (check them with preview_analysis, fix them with set_image). \
            Many images take longer than the call waits: the result then says running, and \
            job_status waits for the rest. Reports progress.",
        read_only: true,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "images": {
                        "type": "array", "items": {"type": "integer", "minimum": 0},
                        "description": "0-based image indices (default: all)."
                    },
                    "force": {"type": "boolean", "description": "Analyze again images already analyzed."},
                    "from_stage": {
                        "enum": ["fix_orientation", "split_pages", "deskew", "select_content"],
                        "description": "Analyze the images again from this stage (as \
                            --start-filter of the command line): the stages before it keep \
                            what the last analysis found, even when options of theirs changed \
                            since; images not analyzed yet are analyzed whole. For example \
                            select_content to find the content boxes again with other content \
                            options without detecting the split and the skew again."
                    },
                    "details": details_schema("The pages of every image in the result, or only a summary: how many of each orientation and split, the blank pages, those turned by 2 degrees or more"),
                    "wait_seconds": wait_schema()
                }
            })
        },
    },
    Tool {
        name: "list_pages",
        title: "List pages",
        description: "Pages of the analyzed images: rotation, content box, blank flag, output \
            size (pixels and millimeters), output file and its status, settings and warnings of \
            each. output_status: up_to_date (written from the current settings), outdated (the \
            settings, the analysis, the layout of the book or the input changed since it was \
            written), missing (the file is gone) or not_written; changed_pages counts the pages \
            that are not up to date (process with only_changed writes them). Shows 100 pages \
            from offset on (next_offset for the next ones); brief true gives one short line a \
            page, for 500 pages, to compare the rotations and the boxes of a whole book.",
        read_only: true,
        destructive: false,
        schema: || {
            let mut properties = paging_properties("pages");
            properties["brief"] = json!({
                "type": "boolean",
                "description": "One short list a page, [page, rotation, content box, status, own settings], up to 500 pages when no limit is given."
            });
            json!({"type": "object", "properties": properties})
        },
    },
    Tool {
        name: "get_page",
        title: "Show page",
        description: "Everything about one page: its image (resolution, orientation, split), \
            the analysis (outline, skew, content box), the layout (page rectangle with margins, \
            output size), its settings and output file. Analyzes the image if needed.",
        read_only: true,
        destructive: false,
        schema: || json!({"type": "object", "properties": {"page": page_schema()}, "required": ["page"]}),
    },
    Tool {
        name: "set_page",
        title: "Set page settings",
        description: "Overrides settings of one page. null removes an override (back to the \
            project option or the automatic result); reset=true removes all of them first. \
            rotation and content_box (or full_page=true) replace the automatic deskew and \
            content detection; blank=true marks a page without content. A new rotation, or removing a content \
            box, analyzes the image again at once; a new content box or blank is applied as \
            is, unless it changes the deskew (reanalyzed in the result tells). Returns the page \
            like get_page. To change many pages, set_pages takes a list.",
        read_only: false,
        destructive: false,
        schema: || json!({"type": "object", "properties": page_settings(), "required": ["page"]}),
    },
    Tool {
        name: "set_pages",
        title: "Set settings of many pages",
        description: "set_page for many pages in one call: pages is a list of objects with the \
            arguments of set_page. All of them are checked before any is applied, so an error \
            changes nothing; the same page may come more than once (applied in order). The \
            images whose analysis a change drops are analyzed again, several at a time, with \
            progress (when the result says running, job_status waits for the rest). Many \
            changes, made by a program, may come from a JSON file instead of the call: file. \
            Returns the changed pages like list_pages (their number only, for more than 40).",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "pages": {
                        "type": "array",
                        "minItems": 1,
                        "items": {
                            "type": "object",
                            "properties": page_settings(),
                            "required": ["page"],
                            "additionalProperties": false
                        },
                        "description": "The changes, e.g. [{\"page\": \"12\", \"content_box\": \
                            [310, 420, 2900, 4400]}, {\"page\": \"13L\", \"blank\": true}]. \
                            Either this or file."
                    },
                    "file": {
                        "type": "string",
                        "description": "A JSON file with the changes: the same list, or an object \
                            with it in pages. Either this or pages."
                    },
                    "details": details_schema("The changed pages in the result, or only how many they are"),
                    "wait_seconds": wait_schema()
                }
            })
        },
    },
    Tool {
        name: "set_image",
        title: "Set image settings",
        description: "Overrides settings of one image: its resolution (when the file has none \
            or a wrong one), orientation, page layout or a manual split. null removes an \
            override; reset=true removes all of them first. The image is analyzed again at \
            once.",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "image": {"type": "integer", "minimum": 0, "description": "0-based image index."},
                    "dpi": nullable(dpi_schema("Resolution of the scan.")),
                    "orientation": {
                        "enum": ["none", "right", "upside_down", "left", null],
                        "description": "Rotation by quarter turns (right = 90 degrees clockwise). null: the orientation found in the text of the image, or else that of the options."
                    },
                    "layout": {
                        "enum": ["auto", "single_page_uncut", "page_plus_offcut", "two_pages", null],
                        "description": "Page layout to detect."
                    },
                    "split": {
                        "type": ["object", "null"],
                        "description": "Manual split instead of the detection: \
                            {\"type\": \"two_pages\", \"split\": line}, \
                            {\"type\": \"single_page_cut\", \"left\": line, \"right\": line} or \
                            {\"type\": \"single_page_uncut\"}. A line is an x position as a \
                            fraction of the oriented image's width (0..1), or {\"top\": x1, \
                            \"bottom\": x2} for a slanted one.",
                        "properties": {
                            "type": {"enum": ["single_page_uncut", "single_page_cut", "two_pages"]},
                            "split": cut_line_schema(),
                            "left": cut_line_schema(),
                            "right": cut_line_schema()
                        },
                        "required": ["type"]
                    },
                    "reset": {"type": "boolean", "description": "Remove all overrides of the image first."}
                },
                "required": ["image"]
            })
        },
    },
    Tool {
        name: "preview_page",
        title: "Preview page",
        description: "Renders a page as it will be written, then reduces it to fit max_size \
            pixels and max_dpi (black and white becomes gray), and returns the image. region zooms into a part of \
            the page, e.g. with max_dpi 600 to check the binarization at full resolution. The page is \
            shown dewarped, when it is: a zone over something seen here is given to set_page with \
            coordinates preview.",
        read_only: true,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "page": page_schema(),
                    "max_size": {
                        "type": "integer", "minimum": 64, "maximum": 4096,
                        "description": "Longest side of the returned image, pixels (default 1000)."
                    },
                    "max_dpi": {
                        "type": "integer", "minimum": 10, "maximum": 1200,
                        "description": "Highest resolution of the image (default 300; never above the output resolution)."
                    },
                    "region": {
                        "type": "array", "items": {"type": "number", "minimum": 0, "maximum": 1},
                        "minItems": 4, "maxItems": 4,
                        "description": "Part of the page to show: [x, y, width, height] as \
                            fractions of the page size, e.g. [0, 0, 0.5, 0.5] for the top-left quarter."
                    },
                    "format": {
                        "enum": ["auto", "png", "jpeg"],
                        "description": "auto: PNG for black-and-white pages, JPEG otherwise."
                    }
                },
                "required": ["page"]
            })
        },
    },
    Tool {
        name: "preview_analysis",
        title: "Preview analysis",
        description: "Returns the oriented input image with the analysis drawn over it: the \
            page outlines from the split (blue), the paper where dark borders were found \
            around it (magenta), the content boxes (red) and the page rectangles with margins \
            (green). Analyzes the image if needed.",
        read_only: true,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "image": {"type": "integer", "minimum": 0, "description": "0-based image index."},
                    "max_size": {
                        "type": "integer", "minimum": 64, "maximum": 4096,
                        "description": "Longest side of the returned image, pixels (default 1000)."
                    }
                },
                "required": ["image"]
            })
        },
    },
    Tool {
        name: "preview_sheet",
        title: "Preview many pages",
        description: "A contact sheet: many pages at once, as small pictures in a grid, each \
            with its page name under it, to review a book fast. view boxes (default): the \
            deskewed page with its outline (blue), the paper where dark borders were found \
            around it (magenta), the content box with its padding (red), the page with its \
            margins (green), and in orange the sides of the content box with ink \
            just outside them (the box may cut or leave out text there); gray is outside the \
            scan. view output: the pages as they will be written. Pages with warnings have an \
            orange label. Returns the image and, per page, its row and column, its warnings, \
            where its picture is in the image (picture: [x, y, width, height]) with its dpi, \
            and in the boxes view what the picture shows of the page (page_area: [x, y, width, \
            height] in pixels of the deskewed page, as content_box). A zone over something seen \
            there is given to set_page with coordinates sheet: fractions of the picture of the \
            page. A pixel of a small picture is a millimeter or more: place fine zones from \
            preview_page. Shows the given pages, or offset/limit over all the analyzed pages \
            (next_offset for the next sheet). A sheet too large for one answer is reduced (image_size). \
            Reports progress.",
        read_only: true,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "pages": {
                        "type": "array", "items": page_schema(), "minItems": 1, "maxItems": 100,
                        "description": "Pages to show (default: offset and limit over all pages)."
                    },
                    "offset": {"type": "integer", "minimum": 0, "description": "First page to show (default 0)."},
                    "limit": {
                        "type": "integer", "minimum": 1, "maximum": 100,
                        "description": "How many pages to show (default 30; fewer when they would not fit 4096 x 4096 pixels)."
                    },
                    "columns": {"type": "integer", "minimum": 1, "maximum": 20, "description": "Pictures in a row (default 6)."},
                    "cell_size": {
                        "type": "integer", "minimum": 64, "maximum": 800,
                        "description": "Longest side of each picture, pixels (default 240)."
                    },
                    "view": {"enum": ["boxes", "output"], "description": "What to show of each page (default boxes)."},
                    "format": {"enum": ["auto", "png", "jpeg"], "description": "auto: JPEG."}
                }
            })
        },
    },
    Tool {
        name: "find_specks",
        title: "Find specks",
        description: "Lists the small marks that stand alone on the black-and-white pages, as \
            they are written: specks of dirt, to look at and then erase. Nothing is erased \
            here. Returns a picture of each mark and of what is around it (18 x 12 mm), \
            numbered, and the list by page: n, size_mm (the longer side), gap_mm (to the \
            nearest ink, when within 15 mm) and zone, which add_fill_zones of set_page or \
            set_pages takes as it is. Look at the pictures, erase those that are dirt, then \
            process with only_changed. Marks that may be ink, such as a comma far from its \
            word, a dash, a number alone in a drawing, a piece of a broken line or one of a row \
            of marks (the dashes of a list, the dots of a grid), are only counted \
            (doubtful_not_listed), unless doubtful is true; the letters of a text and what is \
            within 1 mm of other ink are no marks here. Some of those listed may still be ink, \
            such as the filled-in labels of a drawing: leave what you are not sure of. At most \
            100 marks an answer: next_offset or not_looked_at tell the pages left. Faster after \
            process, as it reads the files that are up to date. Reports progress.",
        read_only: true,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "pages": {
                        "type": "array", "items": page_schema(), "minItems": 1,
                        "description": "Pages to look at (default: all the analyzed pages, from offset on)."
                    },
                    "offset": {"type": "integer", "minimum": 0, "description": "First page to look at (default 0)."},
                    "limit": {
                        "type": "integer", "minimum": 1,
                        "description": "How many pages to look at (default: as many as fit in one answer)."
                    },
                    "min_size": {
                        "type": "number", "minimum": SIZES_MM.start(), "maximum": SIZES_MM.end(),
                        "description": format!(
                            "The smallest mark, millimeters (default {DEFAULT_SIZE_MM}, about a \
                             period; 1 for the largest specks only)."
                        )
                    },
                    "doubtful": {
                        "type": "boolean",
                        "description": "List the marks that may be ink too, with may_be: \
                            punctuation, character, dash or row (one of a row of marks); their \
                            numbers are on orange (default false)."
                    }
                }
            })
        },
    },
    Tool {
        name: "process",
        title: "Process pages",
        description: "Renders and writes the output files of all pages, or of the given pages \
            or images, analyzing images where needed (all of them: with match_layout the page \
            sizes depend on every page). Existing output files are overwritten. warnings lists \
            the pages with ink just outside their content box: the box may cut or leave out \
            text there. Around a box set by hand, or along a printed frame, only what the box \
            cuts through counts. A book takes longer than the call waits: the result then says \
            running, the pages are written in the background, and job_status waits for the rest. While \
            they are, the project is saved every few seconds to scantailor-autosave.json in \
            the output folder (autosaved), apart from the project file: if the server is \
            stopped, open_project opens that file, and process with only_changed true writes \
            the pages that are left. Reports progress.",
        read_only: false,
        destructive: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "pages": {"type": "array", "items": page_schema(), "description": "Pages to write (default: all)."},
                    "images": {
                        "type": "array", "items": {"type": "integer", "minimum": 0},
                        "description": "Images whose pages to write (default: all)."
                    },
                    "only_changed": {
                        "type": "boolean",
                        "description": "Write only the pages whose output files are not up to date \
                            (see output_status in list_pages); the others are listed in up_to_date."
                    },
                    "details": details_schema("Every page written in the result, or only how many of each kind and, in warnings, the millimeters of ink outside the sides of the content boxes"),
                    "wait_seconds": wait_schema()
                }
            })
        },
    },
    Tool {
        name: "export_pdf",
        title: "Export a PDF",
        description: "Puts the output files of the pages, in the order of the book, in one PDF \
            file, each page the size of its file at its resolution: black-and-white pages as \
            lossless JBIG2 (default) or CCITT Group 4, color and grayscale ones as JPEG \
            (default) or lossless Flate. Nothing \
            is rendered: call process first. Pages without an output file are left out and \
            listed in skipped; warnings lists the pages whose files are out of date (see \
            output_status in list_pages). With ocr, the text of the pages is read by Tesseract \
            (which must be installed: see ocr in server_info) and put in the PDF, invisible over \
            the images, so that it can be searched and copied; it takes a few seconds a page, \
            and what was read is kept for the next export while the output file and the OCR \
            settings of the page stay the same. Text on its side (diagrams, wide tables) is read \
            with the ocr_rotation or the ocr_zones of set_page. Give the title, the author and \
            the language of the book, as you saw them on its cover: PDF readers show them, and \
            a PDF without a title shows its file name. \
            An existing file at path is overwritten. When the result says running, job_status \
            waits for the rest. Reports progress.",
        read_only: false,
        destructive: true,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The PDF file to write."},
                    "pages": {"type": "array", "items": page_schema(), "description": "Pages to put in the PDF (default: all)."},
                    "bilevel_compression": {
                        "enum": ["jbig2", "ccitt_g4"],
                        "description": "How black-and-white pages are stored, both lossless: jbig2 (default: the pdf option, jbig2), about a third smaller, or ccitt_g4, for the oldest readers. Kept in the options."
                    },
                    "image_compression": {
                        "enum": ["jpeg", "flate"],
                        "description": "How color and grayscale pages are stored (default: the pdf option, jpeg). Kept in the options."
                    },
                    "jpeg_quality": {
                        "type": "integer", "minimum": 1, "maximum": 100,
                        "description": "JPEG quality (default: the pdf option, 85). Kept in the options."
                    },
                    "ocr": {
                        "type": "boolean",
                        "description": "Read the text of the pages (OCR) and make the PDF searchable (default: the pdf option, off). Kept in the options."
                    },
                    "ocr_languages": {
                        "type": "string",
                        "description": "The languages of the text, Tesseract's names joined with + (eng, por+eng, deu+fra): those in ocr.languages of server_info (default: the pdf option, eng). Kept in the options. A page in another language: ocr_languages of set_page; areas not to read: its ocr_ignore_zones."
                    },
                    "ocr_min_confidence": {
                        "type": "integer", "minimum": 0, "maximum": 100,
                        "description": "Leave out of the PDF the lines of text that Tesseract is less sure of than this, by the average of their words (default: the pdf option, 0: none). 50 leaves out most of what it reads in screens, drawings and stains, and hardly any text; ocr.unsure_words of the result tells how many words that would be. The pages are not read again. Kept in the options."
                    },
                    "ocr_skip_drawings": {
                        "type": "boolean",
                        "description": "Do not read the drawings found on the pages (diagrams, halftone pictures, hatching), nor the rules of tables and frames; the labels that are surely words stay (default: the pdf option, off). A page can have its own: ocr_skip_drawings of set_page. Kept in the options."
                    },
                    "title": {"type": ["string", "null"], "description": "The title of the book, for the PDF. null or an empty text: none. Kept in the options."},
                    "author": {"type": ["string", "null"], "description": "The author of the book, for the PDF; null or an empty text: none. Kept in the options."},
                    "language": {"type": ["string", "null"], "description": "The language of the book, for the screen readers and searches of PDF readers: pt-BR, en, ja. null: the first of ocr_languages, when there is OCR. Kept in the options."},
                    "details": details_schema("Every page of the PDF in the result, or only how many of each encoding"),
                    "wait_seconds": wait_schema()
                },
                "required": ["path"]
            })
        },
    },
    Tool {
        name: "job_status",
        title: "Work in the background",
        description: "Waits for the work that analyze, process, export_pdf or set_pages left \
            running in the background, and returns its result (finished, result), or how far it \
            is when it needs more time than wait_seconds (running, done, total): call it again \
            then. After a call that ended by itself it gives the result of that call again. \
            stop true stops the work after the images it is at; what was analyzed and written \
            until then is kept. While work runs, the project can be looked at and \
            saved, not changed. Reports progress.",
        read_only: false,
        destructive: false,
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "wait_seconds": wait_schema(),
                    "stop": {"type": "boolean", "description": "Stop the work."}
                }
            })
        },
    },
];

/// `wait_seconds`, of the tools that start long work.
fn wait_schema() -> Value {
    json!({
        "type": "integer", "minimum": 0,
        "description": format!(
            "How long to wait for the end of the work before answering how far it is, seconds \
             (default {}: many clients give up on a call after 60). The work goes on.",
            crate::server::DEFAULT_WAIT
        ),
    })
}

/// `details`, of the tools whose result may have every page: what they are, or the summary.
fn details_schema(what: &str) -> Value {
    json!({
        "type": "boolean",
        "description": format!("{what} (default: every one up to 40, the summary for more)."),
    })
}

/// The arguments of `set_page`, also those of each item of `set_pages`.
fn page_settings() -> Value {
    json!({
        "page": page_schema(),
        "rotation": {
            "type": ["number", "null"], "minimum": -45, "maximum": 45,
            "description": "Deskew rotation, degrees clockwise."
        },
        "content_box": {
            "type": ["array", "null"], "items": {"type": "number"},
            "minItems": 4, "maxItems": 4,
            "description": "[x, y, width, height] in pixels of the deskewed page \
                (at the image's work_dpi; see get_page for the page size). Removes blank and \
                full_page."
        },
        "full_page": {
            "type": ["boolean", "null"],
            "description": "true: the whole page is the content, whatever the detection finds \
                (a cover, a picture to the edges); it follows the page when its rotation \
                changes. Removes blank and content_box. false or null: back to the detection."
        },
        "blank": {
            "type": ["boolean", "null"],
            "description": "true: the page has no content, whatever the detection finds, \
                and it is not deskewed by a detected angle (it is written blank, with the size \
                of the others). Removes content_box and full_page. false or null: back to \
                the detection."
        },
        "margins": nullable(margins_schema("Margins around the content, millimeters.")),
        "match_layout": {
            "type": ["boolean", "null"],
            "description": "false: the page keeps its own size, and its size counts for no \
                other page, such as a sheet of another size in the book (a warranty card, a \
                foldout); true: it gets the size of the largest of the pages matched, even \
                when the option match_layout is off. null: the option."
        },
        "color_mode": {
            "enum": ["black_and_white", "color_grayscale", "mixed", "auto", null],
            "description": "Output mode of this page. mixed: the text in black and white, the \
                pictures in color or gray (picture_zones add or take away pictures). auto \
                chooses it from the colors of the page when it is written: black_and_white for \
                text, mixed for text with pictures, color_grayscale for the rest (in gray when \
                the page has no color)."
        },
        "threshold_adjustment": {
            "type": ["integer", "null"],
            "description": "Black-and-white threshold of this page: negative = \
                thinner strokes, positive = thicker. null: that of the option, or the one found \
                for the page with output.threshold.auto."
        },
        "despeckle": {
            "enum": ["off", "cautious", "normal", "aggressive", null],
            "description": "Speck removal of this page, as the option output.despeckle. null: \
                the option."
        },
        "bw_zones": {
            "type": ["array", "null"], "items": bw_zone_schema(),
            "description": "Areas of the black and white with a threshold_adjustment, a \
                despeckle or both of their own: despeckle off over pencil notes or the dots of \
                a drawing that the speck removal eats, a higher threshold over a stamp too \
                light; what a zone does not give is as on the page. They replace those of the \
                page; [] or null removes them. Coordinates as for fill_zones."
        },
        "add_bw_zones": {
            "type": "array", "items": bw_zone_schema(),
            "description": "Areas added to the black-and-white zones of the page (after \
                bw_zones); the last one counts where they overlap."
        },
        "dewarping": {
            "enum": ["off", "auto", "trapezoid", "marginal", "manual", null],
            "description": "Dewarping of this page, as the option output.dewarping: auto \
                straightens lines of text curved near the spine of a book, trapezoid a page \
                photographed at an angle, marginal a page curling up near the spine on a dark \
                background (from the edges of its paper), manual by dewarp_curves; off leaves \
                the page as it is. null: the option."
        },
        "picture_shape": {
            "enum": ["free", "rectangular", "off", null],
            "description": "The pictures this page finds by itself in the mixed mode, as the \
                option output.picture_shape; off once they are made zones. null: the option."
        },
        "zones_from_pictures": {
            "type": "boolean",
            "description": "true: the pictures the mixed mode finds on this page (with the \
                shape and the sensitivity of the options) are added to its picture_zones, as \
                polygons that can then be changed, and picture_shape is set off, so that only \
                the zones count. Look at them with get_page; preview_page shows the result. \
                set_page only (set_pages ignores it)."
        },
        "dewarp_curves": {
            "type": ["object", "null"],
            "properties": {
                "top": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "minItems": 2},
                "bottom": {"type": "array", "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2}, "minItems": 2}
            },
            "required": ["top", "bottom"],
            "description": "The curves of this page in the manual dewarping mode: points \
                [x, y] in ORIGINAL IMAGE pixels, from left to right, that the top and the \
                bottom curves of the text pass through (a smooth curve through them). The page \
                is dewarped so that both become straight and level. null: none, the manual \
                mode then takes the curves of auto."
        },
        "normalize_illumination": {
            "type": ["boolean", "null"],
            "description": "Color/grayscale page: even out the lighting and the tint of the \
                paper (true, which whitens the margins of the page too), or leave its colors \
                as scanned (false), whatever the option normalize_illumination says. null: \
                the option."
        },
        "fill_zones": {
            "type": ["array", "null"], "items": fill_zone_schema(),
            "description": "Areas filled with a color in the output (stains, punch holes, \
                stamps), replacing those of the page; [] or null removes them. Coordinates in \
                pixels of the deskewed page at the image's work_dpi, like content_box: those of \
                the page BEFORE its dewarping, which takes the zones along. For a place seen in \
                preview_page, which shows the page dewarped, give the zone coordinates preview: \
                fractions of the whole page (what is at fx, fy of the image of a region [x, y, w, h] \
                is at x + fx * w, y + fy * h), as it is before the changes of this call. They are \
                kept, and shown by get_page, as pixels."
        },
        "add_fill_zones": {
            "type": "array", "items": fill_zone_schema(),
            "description": "Areas added to the fill zones of the page (after fill_zones)."
        },
        "picture_zones": {
            "type": ["array", "null"], "items": picture_zone_schema(),
            "description": "Mixed pages (color_mode mixed, or auto when it makes the page \
                mixed): areas kept as pictures, in color or gray, or written in black and white \
                as text, whatever the detection finds there; replacing those of the page, [] or \
                null removes them. The pictures are added first, then the text areas taken \
                away. Coordinates as for fill_zones; nothing outside the content box is a \
                picture."
        },
        "add_picture_zones": {
            "type": "array", "items": picture_zone_schema(),
            "description": "Areas added to the picture zones of the page (after picture_zones)."
        },
        "ocr_languages": {
            "type": ["string", "null"],
            "description": "The languages of the text of this page for export_pdf with ocr, when \
                they are not those of the book (a cover in Portuguese on a book in English): \
                Tesseract's names joined with + (por, por+eng). null: those of the book."
        },
        "ocr_ignore_zones": {
            "type": ["array", "null"], "items": area_schema(),
            "description": "Areas whose text OCR does not read (logos, handwriting, stamps), \
                replacing those of the page; [] or null removes them. The output shows them as \
                they are: only the text of the PDF leaves them out. Coordinates as for \
                fill_zones."
        },
        "add_ocr_ignore_zones": {
            "type": "array", "items": area_schema(),
            "description": "Areas added to those OCR does not read (after ocr_ignore_zones)."
        },
        "ocr_rotation": {
            "enum": ["none", "right", "upside_down", "left", null],
            "description": "Text of this page that lies on its side, for OCR: the turn clockwise \
                that makes it upright. right (90 degrees) for lines that read from the bottom \
                up, left (270) for lines that read from the top down. Only OCR reads the page \
                turned: the output stays as it is (to turn the page itself: orientation of \
                set_image). null: none."
        },
        "ocr_zones": {
            "type": ["array", "null"], "items": ocr_zone_schema(),
            "description": "Areas whose text OCR reads apart from that of the page, each with \
                the rotation that makes it upright: a diagram or a table on its side on an \
                upright page, labels that go up beside a drawing. Give an area twice, with two \
                rotations, when its labels go two ways: of words read in the same place the \
                surer one stays. Such an area is read even where ocr_skip_drawings finds a \
                drawing. They replace those of the page; [] or null removes them. Coordinates \
                as for fill_zones."
        },
        "add_ocr_zones": {
            "type": "array", "items": ocr_zone_schema(),
            "description": "Areas added to those OCR reads apart (after ocr_zones)."
        },
        "ocr_skip_drawings": {
            "type": ["boolean", "null"],
            "description": "Whether OCR leaves out the drawings found on this page, whatever \
                ocr_skip_drawings of the pdf options says: false for a diagram whose labels \
                should all be read. null: the option."
        },
        "reset": {"type": "boolean", "description": "Remove all overrides of the page first."}
    })
}

fn area_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rect": {
                "type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                "description": "[x, y, width, height]."
            },
            "polygon": {
                "type": "array", "minItems": 3,
                "items": {"type": "array", "items": {"type": "number"}, "minItems": 2, "maxItems": 2},
                "description": "Corners [x, y]."
            },
            "coordinates": {
                "enum": ["page", "preview", "sheet"],
                "description": "page (default): pixels of the deskewed page, before any \
                    dewarping; preview: fractions (0..1) of the page as preview_page shows it; \
                    sheet: fractions of the picture of the page in the boxes view of \
                    preview_sheet."
            }
        }
    })
}

fn ocr_zone_schema() -> Value {
    let mut v = area_schema();
    v["properties"]["rotation"] = json!({
        "enum": ["none", "right", "upside_down", "left"],
        "description": "The turn clockwise that makes the text upright, as for ocr_rotation \
            (default none), whatever the rotation of the page is."
    });
    v
}

fn bw_zone_schema() -> Value {
    let mut v = area_schema();
    v["properties"]["threshold_adjustment"] = json!({
        "type": "integer",
        "description": "On the threshold of the whole page: negative = thinner strokes, \
            positive = thicker."
    });
    v["properties"]["despeckle"] = json!({
        "enum": ["off", "cautious", "normal", "aggressive"],
        "description": "Speck removal in the area."
    });
    v
}

fn fill_zone_schema() -> Value {
    let mut v = area_schema();
    v["properties"]["color"] = json!({
        "description": "white (default), black, \"#rrggbb\" or [r, g, b]. In black and \
            white output, a light color fills with white and a dark one with black."
    });
    v
}

fn picture_zone_schema() -> Value {
    let mut v = area_schema();
    v["properties"]["kind"] = json!({
        "enum": ["picture", "text"],
        "description": "picture (default): kept in color or gray; text: black and white."
    });
    v
}

/// The schema of `output.posterize`, apart: the options are too deep for one `json!`.
fn posterize_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "Posterizing of color_grayscale pages (and of pages \
            auto makes so) and of text in text_color original; null (the \
            default) is off.",
        "properties": {
            "levels": {"type": "integer", "minimum": 2, "maximum": 255,
                "description": "Steps a channel (default 4)."},
            "normalize": {"type": "boolean",
                "description": "Stretch the colors to the full range first \
                    (default false)."},
            "black_and_white": {"type": "boolean",
                "description": "Make grayish colors black or white (default \
                    true)."}
        }
    })
}

fn page_schema() -> Value {
    json!({
        "type": "string",
        "pattern": "^[0-9]+[LRlr]?$",
        "description": "Page: 0-based image index plus L or R for a split spread, e.g. \"0\", \"3L\", \"3R\"."
    })
}

fn paging_properties(what: &str) -> Value {
    json!({
        "offset": {"type": "integer", "minimum": 0, "description": format!("First of the {what} to list (default 0).")},
        "limit": {"type": "integer", "minimum": 1, "maximum": 1000, "description": format!("How many {what} to list (default {}; next_offset is where the next ones begin).", crate::server::PAGE_LIMIT)}
    })
}

fn nullable(mut schema: Value) -> Value {
    if let Some(any) = schema.get_mut("anyOf").and_then(Value::as_array_mut) {
        any.push(json!({"type": "null"}));
    }
    schema
}

fn dpi_schema(description: &str) -> Value {
    let axis = json!({
        "type": "integer",
        "minimum": Dpi::RANGE.start(),
        "maximum": Dpi::RANGE.end()
    });
    json!({
        "description": description,
        "anyOf": [
            axis,
            {
                "type": "object",
                "properties": {"x": axis, "y": axis},
                "required": ["x", "y"]
            }
        ]
    })
}

fn margins_schema(description: &str) -> Value {
    let side = json!({"type": "number", "minimum": 0, "maximum": Margins::MAX_MM});
    json!({
        "description": format!("{description} One number for all sides, or per side."),
        "anyOf": [
            side,
            {
                "type": "object",
                "properties": {"left": side, "top": side, "right": side, "bottom": side},
                "additionalProperties": false
            }
        ]
    })
}

fn cut_line_schema() -> Value {
    json!({
        "anyOf": [
            {"type": "number", "minimum": 0, "maximum": 1},
            {
                "type": "object",
                "properties": {"top": {"type": "number"}, "bottom": {"type": "number"}},
                "required": ["top", "bottom"]
            }
        ]
    })
}

/// The threshold options. The methods and their suggested windows come from
/// [`ThresholdMethod`], so the schema follows the methods the core knows.
fn threshold_schema() -> Value {
    let methods: Vec<&str> = ThresholdMethod::ALL.iter().map(|m| m.name()).collect();
    let suggested = ThresholdMethod::ALL
        .iter()
        .filter(|m| m.uses_window())
        .map(|m| {
            let (window, coef) = m.suggested_window_coef();
            format!("{} {window}/{coef}", m.name())
        })
        .collect::<Vec<_>>()
        .join(", ");
    json!({
        "type": "object",
        "description": "Binarization of black-and-white pages.",
        "properties": {
            "method": {
                "enum": methods,
                "description": format!(
                    "Default otsu. otsu and mean are global and ignore window_size and coef; the \
                     others are local. Suggested window_size/coef: {suggested}."
                )
            },
            "adjustment": {"type": "integer", "description": "Negative = thinner strokes, positive = thicker (default 0)."},
            "auto": {
                "type": "boolean",
                "description": "With otsu: each page gets the adjustment that its analysis found \
                    for it (light_print, 0 to 60) instead of adjustment: more on a light print, \
                    such as a faint copy, whose letters would break; none on a clear one \
                    (default false). A page's own threshold_adjustment comes first."
            },
            "window_size": {"type": "integer", "description": "Window of the local methods, pixels (default 200)."},
            "coef": {"type": "number", "description": "Coefficient of the local methods (default 0.3)."}
        }
    })
}

/// The filters of scantailor-experimental. The names and default sizes come from [`Filter`].
fn filters_schema() -> Value {
    let names: Vec<&str> = Filter::ALL.iter().map(|f| f.name()).collect();
    let sizes = Filter::ALL
        .iter()
        .filter(|f| f.has_size())
        .map(|f| format!("{} {}", f.name(), f.default_size()))
        .collect::<Vec<_>>()
        .join(", ");
    json!({
        "type": "array",
        "description": "The filters of scantailor-experimental, run on the gray of every page \
            before the rest of stage 6 (a color page takes the new brightness), in a fixed order \
            whatever the order here; none by default. The array replaces the current one. Against \
            noise: knn, wiener, em; to sharpen: blur with a negative coef, deblur5; against a \
            halftone screen: screen, smooth; an uneven background: subtractbg, bggauss, grain; \
            contrast: curve, sqr, autolevel, equalize; unpaper sets what is near the color of the \
            paper to that color.",
        "items": {
            "type": "object",
            "properties": {
                "filter": {"enum": names},
                "coef": {"type": "number", "minimum": -1, "maximum": 1, "description": "Mostly the weight of the filtered image (1: the filter alone); 0 turns it off; negative goes the other way (blur: sharpen)."},
                "size": {"type": "integer", "minimum": 1, "maximum": 99, "description": format!("Radius in pixels, iterations for unpaper and cdespeckle; curve and sqr have none. Default: {sizes}.")}
            },
            "required": ["filter", "coef"]
        }
    })
}

fn options_schema() -> Value {
    json!({
        "type": "object",
        "description": "Processing options, any subset of them (omitted fields keep their value, null resets one to its default).",
        "properties": {
            "default_input_dpi": dpi_schema("Resolution assumed for images whose files have none, or one below 150 (default 600). When an image would be smaller than 90 mm at it, the resolution is estimated from its pixel size instead (a page about 280 mm tall; dpi_source \"estimated\")."),
            "force_input_dpi": nullable(dpi_schema("Resolution that replaces the one of every input file (default null).")),
            "orientation": {
                "enum": ["none", "right", "upside_down", "left"],
                "description": "Stage 1: rotation by quarter turns (right = 90 degrees clockwise) of the images whose text does not show their orientation, or of all images when detect_orientation is false."
            },
            "detect_orientation": {
                "type": "boolean",
                "description": "Stage 1: turn the images whose lines of text run up or down (Latin script), or that are clearly upside down (default true). Images with too little text keep the orientation option."
            },
            "layout": {
                "enum": ["auto", "single_page_uncut", "page_plus_offcut", "two_pages"],
                "description": "Stage 2: page layout of the scans (auto detects one or two pages)."
            },
            "layout_direction": {"enum": ["lr", "rl"], "description": "Page order of spreads (rl for right-to-left books)."},
            "split_detection": {
                "enum": ["whitespace", "lines"],
                "description": "Stage 2: how the cut is found. whitespace (default): the widest whitespace between the pages, then the fold where the scan shows one. lines: ScanTailor's, vertical lines first (the fold, the edges of the paper), then the whitespace."
            },
            "deskew": {
                "type": "object",
                "description": "Stage 3.",
                "properties": {
                    "mode": {"enum": ["auto", "manual"]},
                    "angle": {"type": "number", "description": "Rotation in manual mode, degrees clockwise."},
                    "max_angle": {"type": "number", "minimum": 0, "maximum": 45, "description": "Largest skew searched in auto mode, degrees (default 7)."}
                }
            },
            "content": {
                "type": "object",
                "description": "Stage 4, content selection.",
                "properties": {
                    "enabled": {"type": "boolean", "description": "false: the whole page is the content, or only the paper when a dark border surrounds it."},
                    "detection": {"enum": ["cautious", "normal", "aggressive"]},
                    "manual_box": {
                        "type": ["array", "null"], "items": {"type": "number"}, "minItems": 4, "maxItems": 4,
                        "description": "[x, y, width, height] used for every page, pixels of the deskewed page."
                    }
                }
            },
            "page_layout": {
                "type": "object",
                "description": "Stage 5, margins.",
                "properties": {
                    "margins": margins_schema("Margins added around the content, millimeters (default 0)."),
                    "vertical": {"enum": ["top", "center", "bottom", "original", "auto"], "description": "Content position when a page is taller than its content needs (default top). original: where it is on the paper, the extra height above and below it in the proportion of the paper above and below it (the paper is paper_box where the scan shows dark borders around it, otherwise the page). auto: at the top or bottom if it is near it on the paper (the paper on the other side more than three times as high), else centered."},
                    "horizontal": {"enum": ["left", "center", "right", "original", "auto"], "description": "Content position when a page is wider than its content needs (default center). original and auto: as for vertical."},
                    "auto_margins": {"type": "boolean", "description": "The margins of each page are the paper around its content, so that the page is the paper (paper_box, or the whole page where the scan shows no edges); margins then apply only to pages that have their own (default false)."},
                    "match_layout": {"type": "boolean", "description": "Give every page the size of the largest one (default true). set_page match_layout=false leaves out one page, such as a sheet of another size."}
                }
            },
            "output": {
                "type": "object",
                "description": "Stage 6.",
                "properties": {
                    "color_mode": {
                        "enum": ["black_and_white", "color_grayscale", "mixed", "auto"],
                        "description": "mixed: the text in black and white, the pictures \
                            found on the page in color or gray (a page without pictures in \
                            black and white). auto \
                            chooses the mode of each page from its colors when it is written \
                            (process tells which in colors): black_and_white for text, mixed \
                            for text with pictures, color_grayscale for the rest, in gray when \
                            the page has no color."
                    },
                    "dpi": dpi_schema("Output resolution (default 600)."),
                    "threshold": threshold_schema(),
                    "despeckle": {"enum": ["cautious", "normal", "aggressive", "off", null], "description": "Speck removal of black-and-white pages: off turns it off; null, as for every option, resets it to the default, normal."},
                    "white_margins": {"type": "boolean", "description": "Color/grayscale pages: paint everything outside the content white."},
                    "normalize_illumination": {"type": "boolean", "description": "Color/grayscale and mixed pages: even out the lighting and the tint of the paper, so that it comes out white (needs white_margins). Pages whose background is dark, such as a dark cover, are left as they are. set_page turns it on or off for one page."},
                    "format": {"enum": ["tiff", "png"]},
                    "tiff_compression": {
                        "enum": ["lzw", "deflate", "packbits", "none", "g4"],
                        "description": "g4: CCITT Group 4, the smallest files for black-and-white pages; color and grayscale pages get lzw (default lzw)."
                    },
                    "filters": filters_schema(),
                    "dewarping": {
                        "enum": ["off", "auto", "trapezoid", "marginal", "manual"],
                        "description": "Straightening of curved lines of text (default off). \
                            auto: the curves of each page from its lines of text, as a book \
                            scanned or photographed open bends them near the spine; a flat \
                            page gets the trapezoid of its lines. trapezoid: the lines taken \
                            as straight, for a page photographed at an angle. marginal: the \
                            curves from the edges of the paper, for pages curling up near the \
                            spine on a dark background. manual: the curves of set_page \
                            dewarp_curves, else those of auto. A page with too few lines of text \
                            is left as it is. Pages dewarped marginal or manual are deskewed \
                            again afterwards. set_page sets it for one page."
                    },
                    "morphology": {
                        "type": ["number", "null"], "minimum": 0, "maximum": 1,
                        "description": "The morphology of scantailor-experimental on the text \
                            of black_and_white and mixed pages, its strength from 0 to 1 (1 is \
                            usual): the gray smoothed before the threshold, the edges of the \
                            letters after it, specks and notches finer than the strength taken \
                            away. null: off (the default)."
                    },
                    "even_letter_widths": {
                        "type": "boolean",
                        "description": "Dewarped pages: even out the widths of the letters \
                            where the depth of the page was guessed wrong (default false)."
                    },
                    "depth_perception": {
                        "type": "number", "minimum": 1, "maximum": 3,
                        "description": "How deep the curve of a dewarped page is taken to be \
                            (default 2): more when pages come out too narrow in the middle, \
                            less when too wide."
                    },
                    "picture_shape": {
                        "enum": ["free", "rectangular", "off"],
                        "description": "The pictures of mixed pages (default free, their \
                            outline as found). rectangular: the box around each, pictures close \
                            to each other in one box. off: none found, only the picture_zones \
                            of set_page are pictures."
                    },
                    "higher_picture_sensitivity": {
                        "type": "boolean",
                        "description": "Mixed pages: find pictures with fainter tones too \
                            (default false)."
                    },
                    "picture_box_sensitivity": {
                        "type": "integer", "minimum": 0, "maximum": 100,
                        "description": "With picture_shape rectangular: below 100 (the \
                            default), each box is cut down to its first and last rows and \
                            columns that are more than this percent picture, leaving out bits \
                            of text or specks joined to it. Higher cuts more; round pictures \
                            lose their corners."
                    },
                    "text_color": {
                        "enum": ["black", "original", "reduced"],
                        "description": "The text of black_and_white pages (not of pages the \
                            auto mode makes black and white) and of mixed pages (default \
                            black). original: the colors it has on the page, each letter in \
                            one, posterized if posterize is on. reduced: those colors reduced \
                            to text_colors, black one of them. Colored text is written as a \
                            color image, and in the PDF as a mask for each color."
                    },
                    "text_colors": {
                        "type": "integer", "minimum": 2, "maximum": 16,
                        "description": "How many colors text_color reduced leaves (default 6)."
                    },
                    "posterize": posterize_schema()
                }
            },
            "pdf": {
                "type": "object",
                "description": "The PDF of export_pdf.",
                "properties": {
                    "bilevel_compression": {"enum": ["jbig2", "ccitt_g4"], "description": "Black-and-white pages, both lossless: jbig2 (default), about a third smaller, or ccitt_g4, for the oldest readers."},
                    "image_compression": {"enum": ["jpeg", "flate"], "description": "Color and grayscale pages: jpeg (default) or lossless flate. A mixed page (text in black and white, pictures) goes in as its pictures in this, under its text in bilevel_compression, when that is smaller."},
                    "jpeg_quality": {"type": "integer", "minimum": 1, "maximum": 100, "description": "Default 85."},
                    "ocr": {"type": "boolean", "description": "Read the text of the pages with Tesseract and put it in the PDF, invisible: a searchable PDF (default false)."},
                    "ocr_languages": {"type": "string", "description": "Tesseract's names of the languages of the text, joined with + (default eng)."},
                    "ocr_min_confidence": {"type": "integer", "minimum": 0, "maximum": 100, "description": "Lines of text that Tesseract is less sure of than this are left out of the PDF (default 0: none; 50 leaves out most of what it reads in drawings and stains)."},
                    "ocr_skip_drawings": {"type": "boolean", "description": "Do not read the drawings found on the pages, nor the rules of tables and frames (default false)."},
                    "title": {"type": ["string", "null"], "description": "The title of the book (default none)."},
                    "author": {"type": ["string", "null"], "description": "The author of the book (default none)."},
                    "language": {"type": ["string", "null"], "description": "The language of the book, pt-BR, en, ja (default: the first of ocr_languages, with OCR)."}
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_schema_lists_every_method() {
        let schema = options_schema();
        let method =
            &schema["properties"]["output"]["properties"]["threshold"]["properties"]["method"];
        let names: Vec<&str> = method["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(names.len(), ThresholdMethod::ALL.len());
        for (name, m) in names.iter().zip(ThresholdMethod::ALL) {
            assert_eq!(ThresholdMethod::parse(name), Some(m));
        }
        let description = method["description"].as_str().unwrap();
        assert!(description.contains("niblack 201/0.2") && description.contains("lcam 11/0.75"));
    }

    #[test]
    fn filters_schema_lists_every_filter() {
        let schema = options_schema();
        let items = &schema["properties"]["output"]["properties"]["filters"]["items"];
        let names = items["properties"]["filter"]["enum"].as_array().unwrap();
        assert_eq!(names.len(), Filter::ALL.len());
        for (name, f) in names.iter().zip(Filter::ALL) {
            assert_eq!(Filter::parse(name.as_str().unwrap()), Some(f));
        }
    }
}

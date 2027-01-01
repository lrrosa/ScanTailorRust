//! Drives the server binary over stdio the way an MCP client does.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use scantailor_core::io::{OutputFormat, OutputImage, TiffCompression, load_image, save_image};
use scantailor_core::{Dpi, sample};
use serde_json::{Value, json};

struct Session {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<Value>,
    next_id: u64,
}

impl Session {
    fn start(args: &[&str]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"));
        Self::of(command.args(args).stderr(Stdio::null()))
    }

    /// With the server that `command` starts.
    fn of(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the server");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let line = line.unwrap();
                tx.send(serde_json::from_str(&line).expect("one JSON message per line"))
                    .ok();
            }
        });
        Session {
            child,
            stdin,
            rx,
            next_id: 0,
        }
    }

    fn send(&mut self, msg: &Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Sends a request and returns its response, with the notifications that came first.
    fn request(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let mut notes = Vec::new();
        loop {
            let msg = self
                .rx
                .recv_timeout(Duration::from_secs(300))
                .expect("a response");
            if msg["id"] == json!(id) {
                return (msg, notes);
            }
            notes.push(msg);
        }
    }

    /// Calls a tool; returns its content and whether it failed.
    fn call(&mut self, name: &str, args: Value) -> (Vec<Value>, bool) {
        let (resp, _) = self.request(
            "tools/call",
            json!({"name": name, "arguments": args, "_meta": {"progressToken": name}}),
        );
        let result = &resp["result"];
        (
            result["content"].as_array().cloned().unwrap_or_default(),
            result["isError"].as_bool().unwrap_or(false),
        )
    }

    /// Calls a tool that answers with JSON text.
    fn call_json(&mut self, name: &str, args: Value) -> Value {
        let (content, is_error) = self.call(name, args);
        let text = content[0]["text"].as_str().unwrap();
        assert!(!is_error, "{name} failed: {text}");
        serde_json::from_str(text).unwrap()
    }
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn session() {
    let tmp = TempDir(std::env::temp_dir().join(format!("st-mcp-{}", std::process::id())));
    let input_dir = tmp.0.join("in");
    std::fs::create_dir_all(&input_dir).unwrap();
    let scan = OutputImage::Gray(sample::spread(150, 1.0, false).to_gray());
    save_image(
        &scan,
        &input_dir.join("scan.png"),
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::Lzw,
    )
    .unwrap();
    let root = tmp.0.to_str().unwrap();
    let mut s = Session::start(&["--accel", "cpu", "--allow-dir", root]);

    let (init, _) = s.request(
        "initialize",
        json!({"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    assert!(init["result"]["capabilities"]["prompts"].is_object());
    let (init, _) = s.request("initialize", json!({"protocolVersion": "1999-01-01"}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let (list, _) = s.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 19);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
    }
    let (resp, _) = s.request("tools/call", json!({"name": "nope", "arguments": {}}));
    assert_eq!(resp["error"]["code"], -32602);
    let (resp, _) = s.request("no/such/method", json!({}));
    assert_eq!(resp["error"]["code"], -32601);
    let (resp, _) = s.request("ping", json!({}));
    assert_eq!(resp["result"], json!({}));

    // Prompts: a whole job, with the arguments given put in the text.
    let (list, _) = s.request("prompts/list", json!({}));
    let names: Vec<&str> = list["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["process_book", "review_pages", "tune_output"]);
    let (resp, _) = s.request(
        "prompts/get",
        json!({"name": "process_book", "arguments": {"input": "D:/scans/My Book"}}),
    );
    let message = &resp["result"]["messages"][0];
    assert_eq!(message["role"], "user", "{resp}");
    let text = message["content"]["text"].as_str().unwrap();
    assert!(text.contains("Input: D:/scans/My Book."), "{text}");
    assert!(text.contains("Output folder: not given"), "{text}");
    let (resp, _) = s.request("prompts/get", json!({"name": "nope"}));
    assert_eq!(resp["error"]["code"], -32602);
    let (resp, _) = s.request(
        "prompts/get",
        json!({"name": "tune_output", "arguments": {"page": "3"}}),
    );
    assert_eq!(resp["error"]["code"], -32602);

    // Tool errors are results with isError, so that the model can correct itself.
    let (content, is_error) = s.call("analyze", json!({}));
    assert!(is_error && content[0]["text"].as_str().unwrap().contains("no project"));
    let (_, is_error) = s.call(
        "new_project",
        json!({"inputs": ["/elsewhere"], "output_dir": root}),
    );
    assert!(is_error, "paths outside --allow-dir must be refused");

    let out_dir = tmp.0.join("out");
    let project = s.call_json(
        "new_project",
        json!({"inputs": [input_dir], "output_dir": out_dir, "options": {"output": {"dpi": 150}, "page_layout": {"margins": 4}}}),
    );
    assert_eq!(project["image_count"], 1);
    let analysis = s.call_json("analyze", json!({}));
    assert_eq!(analysis["analyzed"], 1);
    let pages = &analysis["images"][0]["pages"];
    assert_eq!(pages.as_array().unwrap().len(), 2);
    assert!((pages[0]["rotation"].as_f64().unwrap() + 1.0).abs() < 0.2);
    assert_eq!(pages[0]["skew"]["applied"], true);
    // Again from the content: the deskew stays, the image is analyzed again.
    let again = s.call_json("analyze", json!({"from_stage": "select_content"}));
    assert_eq!(again["analyzed"], 1);
    assert_eq!(
        again["images"][0]["pages"][0]["rotation"],
        pages[0]["rotation"]
    );
    let (_, is_error) = s.call("analyze", json!({"from_stage": "output"}));
    assert!(is_error, "the output is not a stage of the analysis");

    let (content, is_error) = s.call("preview_page", json!({"page": "0R", "max_size": 300}));
    assert!(!is_error);
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");
    let png = base64::engine::general_purpose::STANDARD
        .decode(content[1]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(&png[..4], b"\x89PNG");

    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "rotation": 0, "color_mode": "color_grayscale"}),
    );
    assert_eq!(page["reanalyzed"], true);
    assert_eq!(page["analysis"]["rotation"], 0.0);
    assert_eq!(page["effective"]["color_mode"], "color_grayscale");

    // Many pages at once. Every change is checked first: an error changes nothing.
    let (content, is_error) = s.call(
        "set_pages",
        json!({"pages": [
            {"page": "0R", "blank": true},
            {"page": "0L", "blank": true, "content_box": [10, 10, 100, 100]}
        ]}),
    );
    let text = content[0]["text"].as_str().unwrap();
    assert!(is_error && text.contains("pages[1]"), "{text}");
    let (content, is_error) = s.call("set_pages", json!({"pages": [{"page": "0R", "nope": 1}]}));
    assert!(is_error && content[0]["text"].as_str().unwrap().contains("nope"));
    // Settings that would leave the page blank or take all the memory.
    for (settings, why) in [
        (
            json!({"content_box": [5000, 10, 100, 100]}),
            "outside the page",
        ),
        (json!({"content_box": [10, 10, -5, 100]}), "positive width"),
        (json!({"margins": 1e7}), "wider than 1000 mm"),
        (json!({"margins": {"left": -1}}), "cannot be negative"),
    ] {
        let mut one = settings;
        one["page"] = json!("0R");
        for (tool, args) in [
            ("set_page", one.clone()),
            (
                "set_pages",
                json!({"pages": [{"page": "0L", "blank": true}, one.clone()]}),
            ),
        ] {
            let (content, is_error) = s.call(tool, args);
            let text = content[0]["text"].as_str().unwrap();
            assert!(is_error && text.contains(why), "{tool}: {text}");
        }
    }
    let (content, is_error) = s.call(
        "set_options",
        json!({"options": {"page_layout": {"margins": 1e7}}}),
    );
    let text = content[0]["text"].as_str().unwrap();
    assert!(is_error && text.contains("wider than 1000 mm"), "{text}");
    let listed = s.call_json("list_pages", json!({}));
    assert_eq!(listed["pages"][1]["blank"], false);

    let changed = s.call_json(
        "set_pages",
        json!({"pages": [
            {"page": "0R", "blank": true},
            {"page": "0L", "content_box": [10, 10, 100, 100]},
            {"page": "0L", "content_box": [20, 20, 200, 300]}
        ]}),
    );
    assert_eq!(changed["changed"], 2, "{changed}");
    // 0R loses its deskew, so the image is analyzed again; 0L has a manual rotation.
    assert_eq!(changed["reanalyzed_images"], json!([0]));
    let pages = changed["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0]["page"], "0L");
    assert_eq!(pages[0]["content_box"], json!([20.0, 20.0, 200.0, 300.0]));
    assert_eq!(pages[1]["blank"], true);
    assert_eq!(pages[1]["rotation"], 0.0);
    assert_eq!(pages[1]["overrides"], json!({"blank": true}));
    let right = s.call_json("get_page", json!({"page": "0R"}));
    assert_eq!(right["analysis"]["skew"]["applied"], false);
    assert_eq!(right["analysis"]["skew"]["reliable"], true);
    // A content box removes the blank mark, and the other way round.
    let right = s.call_json("set_page", json!({"page": "0R", "blank": null}));
    assert_eq!(right["overrides"], json!({}));
    assert_eq!(right["analysis"]["skew"]["applied"], true);

    let (resp, notes) = s.request(
        "tools/call",
        json!({"name": "process", "arguments": {}, "_meta": {"progressToken": 7}}),
    );
    let report: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["written"], 2, "{report}");
    // The box of 0L leaves most of its text out.
    assert_eq!(report["warnings"][0]["page"], "0L", "{report}");

    let (content, is_error) = s.call("preview_sheet", json!({"cell_size": 100}));
    assert!(!is_error, "{content:?}");
    let sheet: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(sheet["columns"], 2);
    assert_eq!(sheet["pages"][1]["page"], "0R");
    assert_eq!(sheet["pages"][1]["column"], 1);
    assert!(sheet["pages"][0]["warnings"].is_array(), "{sheet}");
    assert_eq!(content[1]["mimeType"], "image/jpeg");
    // Where the picture of a page is, and what it shows of the page: a zone over it is there.
    let (image_w, image_h) = {
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(content[1]["data"].as_str().unwrap())
            .unwrap();
        let file = tmp.0.join("sheet.jpg");
        std::fs::write(&file, jpeg).unwrap();
        let sheet = load_image(&file).unwrap();
        (sheet.gray.width() as f64, sheet.gray.height() as f64)
    };
    let right = &sheet["pages"][1];
    let four = |v: &Value| serde_json::from_value::<[f64; 4]>(v.clone()).unwrap();
    let (picture, area) = (four(&right["picture"]), four(&right["page_area"]));
    assert!(picture[0] > image_w / 2.0 && picture[0] + picture[2] <= image_w);
    assert!(picture[1] + picture[3] <= image_h, "{picture:?}");
    // At the 150 DPI of the scan.
    let dpi = right["dpi"].as_f64().unwrap();
    for i in [2, 3] {
        let pixels = area[i] * dpi / 150.0;
        assert!((pixels - picture[i]).abs() <= 1.0, "{right}");
    }
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "add_fill_zones": [
            {"rect": [0.5, 0.25, 0.1, 0.05], "coordinates": "sheet"}
        ]}),
    );
    let corner = &page["overrides"]["fill_zones"][0]["polygon"][0];
    for (i, part) in [(0, 0.5), (1, 0.25)] {
        let expected = area[i] + part * area[i + 2];
        assert!(
            (corner[i].as_f64().unwrap() - expected).abs() < 0.5,
            "{page}"
        );
    }
    s.call_json("set_page", json!({"page": "0R", "fill_zones": null}));
    let (content, is_error) = s.call("preview_sheet", json!({"offset": 5}));
    assert!(is_error && content[0]["text"].as_str().unwrap().contains("no pages"));

    // Nothing changed since: nothing to write.
    let (content, _) = s.call("list_pages", json!({}));
    let list: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(list["changed_pages"], 0, "{list}");
    assert_eq!(list["pages"][0]["output_status"], "up_to_date");
    let (content, _) = s.call(
        "set_page",
        json!({"page": "0R", "threshold_adjustment": 10}),
    );
    let page: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(page["output_status"], "outdated", "{page}");
    let (content, _) = s.call("process", json!({"only_changed": true}));
    let report: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["written"], 1, "{report}");
    assert_eq!(report["up_to_date"], json!(["0L"]));
    assert!(
        notes
            .iter()
            .any(|n| n["method"] == "notifications/progress" && n["params"]["progressToken"] == 7)
    );
    assert!(out_dir.join("scan_1L.tif").exists() && out_dir.join("scan_2R.tif").exists());

    // Both pages in one PDF: 0L is grayscale (JPEG), 0R black and white (JBIG2).
    let pdf = tmp.0.join("book.pdf");
    let report = s.call_json("export_pdf", json!({"path": pdf, "jpeg_quality": 70}));
    assert_eq!(report["page_count"], 2, "{report}");
    assert_eq!(report["pages"][0]["page"], "0L");
    assert_eq!(report["pages"][0]["encoding"], "jpeg", "{report}");
    assert_eq!(report["pages"][1]["encoding"], "jbig2", "{report}");
    assert_eq!(report["skipped"], json!([]));
    let bytes = std::fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-") && bytes.ends_with(b"%%EOF\n"));
    assert_eq!(report["bytes"], bytes.len());
    assert_eq!(report["title"], Value::Null);
    let project = s.call_json("get_project", json!({}));
    assert_eq!(project["options"]["pdf"]["jpeg_quality"], 70);
    // What the PDF says of the book is kept in the options, and taken back with null.
    let about = json!({"path": pdf, "title": "Um livro", "author": " ", "language": "por"});
    let report = s.call_json("export_pdf", about);
    assert_eq!(report["title"], "Um livro", "{report}");
    assert_eq!(
        (&report["author"], &report["language"]),
        (&Value::Null, &json!("pt"))
    );
    let says = |what: &str| {
        let bytes = std::fs::read(&pdf).unwrap();
        bytes.windows(what.len()).any(|w| w == what.as_bytes())
    };
    assert!(says("/Title (Um livro)") && says("/Lang (pt)"));
    let (content, is_error) = s.call("export_pdf", json!({"path": pdf, "language": "português"}));
    assert!(is_error, "{content:?}");
    s.call_json(
        "export_pdf",
        json!({"path": pdf, "title": null, "language": null}),
    );
    assert!(!says("/Title") && !says("/Lang"));
    let (_, is_error) = s.call("export_pdf", json!({"path": "/elsewhere/book.pdf"}));
    assert!(is_error, "paths outside --allow-dir must be refused");

    // OCR: with a language Tesseract has not, or without Tesseract, no PDF; with English, the
    // text of the pages is read when Tesseract is installed.
    let info = s.call_json("server_info", json!({}));
    let ocr = &info["ocr"];
    assert!(
        ocr["tesseract"].is_string() || ocr["unavailable"].is_string(),
        "{ocr}"
    );
    let searchable = tmp.0.join("searchable.pdf");
    let args = json!({"path": searchable, "ocr": true, "ocr_languages": "zzz"});
    let (content, is_error) = s.call("export_pdf", args);
    assert!(is_error, "{content:?}");
    assert!(!searchable.exists());
    let english = ocr["languages"]
        .as_array()
        .is_some_and(|l| l.contains(&json!("eng")));
    if english {
        let args = json!({"path": searchable, "ocr_languages": "eng"});
        let report = s.call_json("export_pdf", args);
        assert_eq!(report["page_count"], 2, "{report}");
        assert!(
            report["ocr"]["engine"]
                .as_str()
                .unwrap()
                .starts_with("Tesseract")
        );
        assert_eq!(report["ocr"]["languages"], "eng");
        assert_eq!(report["language"], "en");
        assert!(report["pages"][0]["words"].is_u64(), "{report}");
        assert!(out_dir.join("ocr").join("scan_1L.tif.hocr").exists());
        // Without the unsure lines, and a page read turned: only that one is read again.
        s.call_json(
            "set_page",
            json!({"page": "0R", "ocr_rotation": "right", "ocr_zones": [
                {"rect": [0, 0, 0.5, 0.5], "coordinates": "preview", "rotation": "left"},
            ]}),
        );
        let args =
            json!({"path": searchable, "ocr_min_confidence": 100, "ocr_skip_drawings": true});
        let mut report = s.call_json("export_pdf", args);
        assert_eq!(report["ocr"]["recognized"], 2, "{report}");
        let right = report["pages"][1].take();
        assert_eq!(
            (&right["ocr_rotation"], &right["ocr_areas"]),
            (&json!(90), &json!(1))
        );
        assert_eq!(right["words"], 0, "{right}");
        let args = json!({"path": searchable, "ocr_min_confidence": 0});
        let report = s.call_json("export_pdf", args);
        assert_eq!(report["ocr"]["cached"], 2, "{report}");
        s.call_json(
            "set_page",
            json!({"page": "0R", "ocr_rotation": null, "ocr_zones": null}),
        );
    }
    let project = s.call_json("get_project", json!({}));
    assert_eq!(project["options"]["pdf"]["ocr"], true);
    s.call_json("set_options", json!({"options": {"pdf": {"ocr": false}}}));

    // Fill zones: replaced, added to, checked, and the page is to be written again.
    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [{"rect": [10, 10, 40, 20]}],
               "add_fill_zones": [{"polygon": [[0, 0], [30, 0], [0, 30]], "color": "#000000"}]}),
    );
    let zones = &page["overrides"]["fill_zones"];
    assert_eq!(zones.as_array().map(Vec::len), Some(2), "{page}");
    assert_eq!(zones[0]["polygon"][2], json!([50.0, 30.0]));
    assert!(
        zones[0].get("color").is_none(),
        "white is the default: {zones}"
    );
    assert_eq!(zones[1]["color"], json!([0, 0, 0]));
    assert_eq!(page["output_status"], "outdated", "{page}");
    let (content, is_error) = s.call(
        "set_page",
        json!({"page": "0L", "add_fill_zones": [{"polygon": [[0, 0], [1, 1]]}]}),
    );
    assert!(is_error, "{content:?}");
    let page = s.call_json("set_page", json!({"page": "0L", "fill_zones": null}));
    assert!(page["overrides"].get("fill_zones").is_none(), "{page}");

    // The black and white of a page: its own despeckling, and areas with settings of their own.
    let zone = json!({"rect": [10, 10, 40, 20], "despeckle": "off"});
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "despeckle": "cautious", "bw_zones": [zone], "add_bw_zones": [
            {"rect": [0.1, 0.1, 0.2, 0.2], "coordinates": "preview", "threshold_adjustment": 30}
        ]}),
    );
    assert_eq!(page["effective"]["despeckle"], "cautious", "{page}");
    let zones = page["overrides"]["bw_zones"].as_array().unwrap();
    assert_eq!(zones.len(), 2, "{page}");
    assert_eq!(zones[0]["polygon"][2], json!([50.0, 30.0]));
    assert_eq!(zones[0]["despeckle"], "off");
    assert!(zones[0].get("threshold_adjustment").is_none(), "{page}");
    assert_eq!(zones[1]["threshold_adjustment"], 30);
    assert_eq!(page["output_status"], "outdated", "{page}");
    for (zone, why) in [
        (json!({"rect": [10, 10, 40, 20]}), "a threshold_adjustment"),
        (
            json!({"rect": [10, 10, 40, 20], "despeckle": "some"}),
            "despeckle is",
        ),
    ] {
        let (content, is_error) = s.call("set_page", json!({"page": "0R", "bw_zones": [zone]}));
        let text = content[0]["text"].as_str().unwrap();
        assert!(is_error && text.contains(why), "{text}");
    }
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "despeckle": null, "bw_zones": null}),
    );
    assert_eq!(page["effective"]["despeckle"], "normal", "{page}");
    assert!(page["overrides"].get("bw_zones").is_none(), "{page}");

    // The threshold of each page as its print needs, unless the page has its own.
    let options = s.call_json(
        "set_options",
        json!({"options": {"output": {"threshold": {"auto": true}}}}),
    );
    assert_eq!(options["options"]["output"]["threshold"]["auto"], true);
    assert!(options.get("threshold_auto_note").is_none(), "{options}");
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "threshold_adjustment": null}),
    );
    let found = &page["analysis"]["light_print"];
    assert!(found.is_i64() || found.is_u64(), "{page}");
    assert_eq!(&page["effective"]["threshold"]["adjustment"], found);
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "threshold_adjustment": 10}),
    );
    assert_eq!(page["effective"]["threshold"]["adjustment"], 10);
    s.call_json(
        "set_options",
        json!({"options": {"output": {"threshold": {"auto": null}}}}),
    );

    // The pictures found made zones: the page stops finding them by itself, until told to.
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "color_mode": "mixed", "zones_from_pictures": true}),
    );
    assert_eq!(page["overrides"]["picture_shape"], "off", "{page}");
    let page = s.call_json(
        "set_page",
        json!({"page": "0R", "color_mode": null, "picture_shape": null, "picture_zones": null}),
    );
    assert!(page["overrides"].get("picture_shape").is_none(), "{page}");

    let file = tmp.0.join("project.json");
    s.call_json("save_project", json!({"path": file}));
    let reopened = s.call_json("open_project", json!({"path": file}));
    assert_eq!(reopened["analyzed_images"], 1);
    assert_eq!(
        reopened["images"][0]["page_overrides"]["0L"]["color_mode"],
        "color_grayscale"
    );

    drop(s.stdin);
    let status = s.child.wait().unwrap();
    assert!(status.success());
}

/// A book in a folder of its own: `scans` spreads of two pages.
fn book(name: &str, scans: usize) -> TempDir {
    let tmp = TempDir(std::env::temp_dir().join(format!("st-mcp-{name}-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    let input = tmp.0.join("in");
    std::fs::create_dir_all(&input).unwrap();
    let scan = OutputImage::Gray(sample::spread(100, 1.0, false).to_gray());
    let first = input.join("scan0.png");
    let none = TiffCompression::None;
    save_image(&scan, &first, OutputFormat::Png, Dpi::square(100), none).unwrap();
    for i in 1..scans {
        std::fs::copy(&first, input.join(format!("scan{i}.png"))).unwrap();
    }
    tmp
}

/// Long work that the client does not wait for goes on: it is asked about, waited for and
/// stopped, and what a server that ends in the middle wrote is not lost.
#[test]
fn work_goes_on_in_the_background() {
    let tmp = book("background", 4);
    let root = tmp.0.to_str().unwrap();
    let start = || Session::start(&["--accel", "cpu", "--jobs", "1", "--allow-dir", root]);
    let (input, out) = (tmp.0.join("in"), tmp.0.join("out"));
    let new = json!({"inputs": [input], "output_dir": out, "options": {"output": {"dpi": 100}}});
    let autosave = out.join("scantailor-autosave.json");
    let mut s = start();
    let idle = s.call_json("job_status", json!({}));
    assert_eq!(idle["running"], Value::Null);
    let project = s.call_json("new_project", new.clone());
    assert!(project.get("autosaved").is_none(), "{project}");

    let begun = s.call_json("analyze", json!({"wait_seconds": 0}));
    assert_eq!(begun["running"], "analyze", "{begun}");
    // The project can be looked at meanwhile, not changed.
    s.call_json("get_project", json!({}));
    let (content, is_error) = s.call("set_options", json!({"options": {"layout": 2}}));
    let text = content[0]["text"].as_str().unwrap();
    assert!(is_error && text.contains("job_status"), "{text}");
    let done = s.call_json("job_status", json!({"wait_seconds": 300}));
    assert_eq!(done["finished"], "analyze", "{done}");
    // Asked again, as when the answer was lost.
    let again = s.call_json("job_status", json!({}));
    assert_eq!(again, done);
    // And after a call that ended by itself.
    let whole = s.call_json(
        "analyze",
        json!({"from_stage": "select_content", "wait_seconds": 300}),
    );
    assert_eq!(whole["analyzed"], 4, "{whole}");
    let after = s.call_json("job_status", json!({}));
    assert_eq!(after, json!({"finished": "analyze", "result": whole}));

    let begun = s.call_json("process", json!({"wait_seconds": 0}));
    assert_eq!(begun["running"], "process", "{begun}");
    let stopped = s.call_json("job_status", json!({"stop": true, "wait_seconds": 300}));
    let written = stopped["result"]["written"].as_u64().unwrap();
    assert_eq!(stopped["result"]["autosaved"], json!(autosave), "{stopped}");
    assert!(written <= 8 && autosave.is_file(), "{stopped}");
    // The client goes away without saving.
    let _ = s.child.kill();
    let _ = s.child.wait();

    let mut s = start();
    let project = s.call_json("new_project", new);
    assert_eq!(project["autosaved"], json!(autosave), "{project}");
    let opened = s.call_json("open_project", json!({"path": autosave}));
    assert_eq!(opened["analyzed_images"], 4, "{opened}");
    let rest = s.call_json(
        "process",
        json!({"only_changed": true, "wait_seconds": 300}),
    );
    assert_eq!(rest["written"], 8 - written, "{rest}");
    let list = s.call_json("list_pages", json!({"brief": true}));
    assert_eq!(list["changed_pages"], 0, "{list}");
    assert_eq!(list["pages"].as_array().unwrap().len(), 8);
    // Saved by the user, the project needs no other copy.
    s.call_json("save_project", json!({"path": tmp.0.join("book.json")}));
    assert!(!autosave.exists());
}

/// Settings of many pages from a file, as a list and as an object, and those of OCR.
#[test]
fn page_settings_from_a_file() {
    let tmp = book("file", 1);
    let root = tmp.0.to_str().unwrap();
    let mut s = Session::start(&["--accel", "cpu", "--allow-dir", root]);
    let (input, out) = (tmp.0.join("in"), tmp.0.join("out"));
    s.call_json("new_project", json!({"inputs": [input], "output_dir": out}));
    s.call_json("analyze", json!({}));
    let file = tmp.0.join("pages.json");
    let list = json!([
        {"page": "0L", "rotation": 0.5},
        {"page": "0R", "ocr_languages": "por", "ocr_ignore_zones": [{"rect": [1, 2, 30, 40]}]},
    ]);
    let read = |s: &mut Session, page: &str| s.call_json("get_page", json!({"page": page}));
    for (content, turn) in [(list.clone(), 0.5), (json!({"pages": list}), 0.5)] {
        s.call_json(
            "set_pages",
            json!({"pages": [{"page": "0L", "reset": true}]}),
        );
        std::fs::write(&file, content.to_string()).unwrap();
        s.call_json("set_pages", json!({"file": file}));
        assert_eq!(read(&mut s, "0L")["overrides"]["rotation"], turn);
        let right = &read(&mut s, "0R")["overrides"];
        assert_eq!(right["ocr_languages"], "por", "{right}");
        assert_eq!(
            right["ocr_ignore_zones"][0]["polygon"][2],
            json!([31.0, 42.0])
        );
    }
    std::fs::write(&file, "{").unwrap();
    let (content, is_error) = s.call("set_pages", json!({"file": file}));
    assert!(is_error, "{content:?}");
    let (content, is_error) = s.call("set_pages", json!({"file": file, "pages": []}));
    assert!(is_error, "{content:?}");
}

/// The box of the red pixels of an image file, `[x, y, width, height]` as fractions of its size.
fn red_box(file: &Path) -> Option<[f64; 4]> {
    let page = load_image(file).unwrap();
    let rgb = page.color.expect("a page in color");
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..rgb.height() {
        for x in 0..rgb.width() {
            let [r, g, b] = rgb.get(x, y);
            if r > 100 && g < r / 2 && b < r / 2 {
                (x0, y0) = (x0.min(x), y0.min(y));
                (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    let (w, h) = (rgb.width() as f64, rgb.height() as f64);
    let (x, y) = (x0 as f64 / w, y0 as f64 / h);
    (x1 > 0).then_some([x, y, x1 as f64 / w - x, y1 as f64 / h - y])
}

/// A zone over a mark, from where `preview_page` shows it, covers it in the written file, on a
/// page dewarped as on one that is not.
#[test]
fn zones_from_the_preview_of_a_dewarped_page() {
    let name = format!("st-mcp-dewarped-{}", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    std::fs::create_dir_all(&tmp.0).unwrap();
    // A spread whose left page has a red mark.
    let mut scan = sample::spread(150, 1.5, true);
    for y in 300..336 {
        for x in 180..216 {
            let i = (y * scan.width() as usize + x) * 3;
            scan.data_mut()[i..i + 3].copy_from_slice(&[210, 0, 0]);
        }
    }
    let input = tmp.0.join("scan.png");
    save_image(
        &OutputImage::Rgb(scan),
        &input,
        OutputFormat::Png,
        Dpi::square(150),
        TiffCompression::None,
    )
    .unwrap();
    let root = tmp.0.to_str().unwrap();
    let mut s = Session::start(&["--accel", "cpu", "--allow-dir", root]);
    let out = tmp.0.join("out");
    let output = json!({"dpi": 300, "color_mode": "color_grayscale", "format": "png"});
    s.call_json(
        "new_project",
        json!({"inputs": [input], "output_dir": out, "options": {"output": output}}),
    );
    s.call_json("analyze", json!({}));

    // Where the mark is in the preview, and in the file written.
    let seen = |s: &mut Session| {
        let (content, is_error) = s.call("preview_page", json!({"page": "0L", "format": "png"}));
        assert!(!is_error, "{content:?}");
        let png = base64::engine::general_purpose::STANDARD
            .decode(content[1]["data"].as_str().unwrap())
            .unwrap();
        let file = tmp.0.join("preview.png");
        std::fs::write(&file, png).unwrap();
        red_box(&file)
    };
    let written = |s: &mut Session| {
        let report = s.call_json("process", json!({"pages": ["0L"], "wait_seconds": 300}));
        red_box(&out.join(report["outputs"][0]["file"].as_str().unwrap()))
    };
    // A little more than the mark.
    let around = |[x, y, w, h]: [f64; 4]| [x - 0.004, y - 0.004, w + 0.008, h + 0.008];
    // That box in the pixels of the page, taking the preview for the page as it is.
    let flat = |s: &mut Session, [x, y, w, h]: [f64; 4]| {
        let page = s.call_json("get_page", json!({"page": "0L"}));
        let r = &page["layout"]["page_rect"];
        let r = ["x", "y", "w", "h"].map(|k| r[k].as_f64().unwrap());
        [r[0] + x * r[2], r[1] + y * r[3], w * r[2], h * r[3]]
    };

    let corners = |page: &Value, zones: &str| -> Vec<[f64; 2]> {
        serde_json::from_value(page["overrides"][zones][0]["polygon"].clone()).unwrap()
    };

    // Without a dewarping, both are the same zone.
    let mark = around(seen(&mut s).expect("the mark"));
    let rect = flat(&mut s, mark);
    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [{"rect": rect}]}),
    );
    let pixels = corners(&page, "fill_zones");
    assert_eq!(written(&mut s), None);
    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [{"rect": mark, "coordinates": "preview"}]}),
    );
    for (a, b) in corners(&page, "fill_zones").iter().zip(&pixels) {
        // The output has a whole number of pixels, the page has not.
        assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 0.5, "{a:?} {b:?}");
    }
    assert_eq!(written(&mut s), None);

    // Curves that take the mark elsewhere: the pixels of the page are not where they were.
    let curves = json!({
        "top": [[130, 100], [430, 230], [720, 120]],
        "bottom": [[110, 1130], [410, 1150], [700, 1140]],
    });
    s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [], "dewarping": "manual", "dewarp_curves": curves}),
    );
    let mark = around(seen(&mut s).expect("the mark"));
    let rect = flat(&mut s, mark);
    s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [{"rect": rect}]}),
    );
    assert!(written(&mut s).is_some());
    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": [{"rect": mark, "coordinates": "preview"}]}),
    );
    assert_eq!(written(&mut s), None);
    assert_eq!(seen(&mut s), None);
    // Kept in the pixels of the page, where it is no rectangle.
    let kept = corners(&page, "fill_zones");
    assert!((kept[0][1] - kept[1][1]).abs() > 1.0, "{kept:?}");

    // The other zones, as polygons and with set_pages, are the same place.
    let [x, y, w, h] = mark;
    let polygon = [[x, y], [x + w, y], [x + w, y + h], [x, y + h]];
    let zone = json!([{"polygon": polygon, "coordinates": "preview"}]);
    s.call_json(
        "set_pages",
        json!({"pages": [
            {"page": "0L", "fill_zones": null, "add_fill_zones": zone},
            {"page": "0L", "picture_zones": zone},
            {"page": "0L", "add_ocr_ignore_zones": zone},
        ]}),
    );
    let page = s.call_json("get_page", json!({"page": "0L"}));
    for zones in ["fill_zones", "picture_zones", "ocr_ignore_zones"] {
        for (a, b) in corners(&page, zones).iter().zip(&kept) {
            assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6, "{zones}: {page}");
        }
    }
    assert_eq!(written(&mut s), None);

    // With other settings in the same call, it is on the page that was seen: the curves taken
    // away, it is still on the mark. A rotation turns the pixels of the page: refused.
    let page = s.call_json(
        "set_page",
        json!({"page": "0L", "dewarping": "off", "margins": 20, "fill_zones": zone}),
    );
    for (a, b) in corners(&page, "fill_zones").iter().zip(&kept) {
        assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 1e-6, "{page}");
    }
    assert_eq!(written(&mut s), None);
    let (content, is_error) = s.call(
        "set_page",
        json!({"page": "0L", "rotation": 5, "fill_zones": zone}),
    );
    let text = content[0]["text"].as_str().unwrap();
    assert!(
        is_error && text.contains("set the rotation first"),
        "{text}"
    );
}

/// The specks listed come with the zones that cover them, on a page that is dewarped too, where
/// they are no rectangles.
#[test]
fn specks_of_a_dewarped_page_are_found_and_covered() {
    let name = format!("st-mcp-specks-{}", std::process::id());
    let tmp = TempDir(std::env::temp_dir().join(name));
    std::fs::create_dir_all(&tmp.0).unwrap();
    // A spread with blots above and below the text of its left page.
    let mut scan = sample::spread(150, 1.5, false).to_gray();
    for (x, y) in [(400, 1215), (600, 1190), (250, 1200), (500, 70)] {
        for dy in 0..7 {
            for dx in 0..7 {
                scan.set(x + dx, y + dy, 20);
            }
        }
    }
    let input = tmp.0.join("scan.png");
    let none = TiffCompression::None;
    let scan = OutputImage::Gray(scan);
    save_image(&scan, &input, OutputFormat::Png, Dpi::square(150), none).unwrap();
    let root = tmp.0.to_str().unwrap();
    let mut s = Session::start(&["--accel", "cpu", "--allow-dir", root]);
    let out = tmp.0.join("out");
    s.call_json(
        "new_project",
        json!({"inputs": [input], "output_dir": out, "options": {"output": {"dpi": 300}}}),
    );
    s.call_json("analyze", json!({}));
    let curves = json!({
        "top": [[130, 100], [430, 230], [720, 120]],
        "bottom": [[110, 1130], [410, 1150], [700, 1140]],
    });
    s.call_json(
        "set_page",
        json!({"page": "0L", "content_box": [60, 40, 700, 1215], "dewarping": "manual",
               "dewarp_curves": curves}),
    );
    let find = |s: &mut Session| {
        let (content, is_error) = s.call("find_specks", json!({"pages": ["0L"]}));
        assert!(!is_error, "{content:?}");
        let found: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
        (found, content)
    };
    let (found, content) = find(&mut s);
    assert!(found["marks"].as_u64().unwrap() >= 4, "{found}");
    // The letters near others are counted only.
    assert!(found["doubtful_not_listed"].is_u64(), "{found}");
    assert_eq!(content[1]["mimeType"], "image/png", "{found}");
    assert_eq!(found["pages"][0]["page"], "0L");
    let marks = found["pages"][0]["marks"].as_array().unwrap();
    for (i, mark) in marks.iter().enumerate() {
        assert_eq!(mark["n"], i + 1, "{found}");
        assert!(mark["size_mm"].as_f64().unwrap() >= 0.6, "{found}");
    }
    let zones: Vec<Value> = marks.iter().map(|m| m["zone"].clone()).collect();
    let corners: Vec<[f64; 2]> = serde_json::from_value(zones[0]["polygon"].clone()).unwrap();
    assert!((corners[0][1] - corners[1][1]).abs() > 1.0, "{corners:?}");

    // Filled, they are gone; and so they are where the threshold of their areas takes all away.
    let covered = json!({"page": "0L", "add_fill_zones": zones});
    s.call_json("set_page", covered);
    assert_eq!(find(&mut s).0["marks"], 0);
    let faint: Vec<Value> = zones
        .into_iter()
        .map(|mut z| {
            z["threshold_adjustment"] = json!(-250);
            z
        })
        .collect();
    s.call_json(
        "set_page",
        json!({"page": "0L", "fill_zones": null, "bw_zones": faint}),
    );
    assert_eq!(find(&mut s).0["marks"], 0);
    s.call_json("set_page", json!({"page": "0L", "bw_zones": null}));
    assert_eq!(find(&mut s).0["marks"], found["marks"]);
    // A page in gray has none.
    s.call_json(
        "set_page",
        json!({"page": "0L", "color_mode": "color_grayscale"}),
    );
    let (gray, _) = find(&mut s);
    assert_eq!(gray["marks"], 0, "{gray}");
    assert_eq!(gray["not_black_and_white"], json!(["0L"]), "{gray}");
}

/// Clients start the server with every session, used or not: the GPU, which takes hundreds of
/// MB, is not even looked for before a tool needs it.
#[test]
fn unused_server_leaves_the_gpu_alone() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"))
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the server");
    let mut stdin = child.stdin.take().unwrap();
    let methods = ["initialize", "tools/list", "prompts/list"];
    for (id, method) in methods.iter().enumerate() {
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {}});
        writeln!(stdin, "{msg}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    let answers = String::from_utf8_lossy(&out.stdout).lines().count();
    assert_eq!(answers, methods.len());
    assert!(log.contains("ready on stdio"), "{log}");
    assert!(!log.contains("GPU"), "{log}");
}

/// `server_info` tells which GPU is used, or why none is, before any tool needed one.
#[test]
fn server_info_tells_the_gpu() {
    let mut s = Session::start(&[]);
    let info = s.call_json("server_info", json!({}));
    let a = &info["accelerator"];
    assert_ne!(
        a["gpu"].is_null(),
        a["gpu_unavailable_because"].is_null(),
        "{a}"
    );
    drop(s.stdin);
    assert!(s.child.wait().unwrap().success());
}

#[test]
fn print_config() {
    let dir = std::env::temp_dir().join("my scans");
    let second = std::env::temp_dir().join("pages");
    // Several folders after one --allow-dir, as an MCP bundle passes them, and an option after.
    let out = Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"))
        .args(["--print-config", "--allow-dir"])
        .args([&dir, &second])
        .args(["--accel", "cpu"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let exe = std::fs::canonicalize(env!("CARGO_BIN_EXE_scantailor-mcp")).unwrap();
    let name = exe.file_name().unwrap().to_str().unwrap();
    let line = text
        .lines()
        .find(|l| {
            l.trim_start()
                .starts_with("claude mcp add --scope user scantailor -- ")
        })
        .unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains(name), "{line}");
    // The folder has a space: it is quoted.
    assert!(
        line.contains("--allow-dir \"") || line.contains("--allow-dir '"),
        "{line}"
    );
    assert!(
        text.contains("codex mcp add scantailor -- ") && text.contains("[mcp_servers.scantailor]"),
        "{text}"
    );
    let json_start = text.find('{').unwrap();
    let json_end = text.rfind('}').unwrap();
    let entry: Value = serde_json::from_str(&text[json_start..=json_end]).unwrap();
    let server = &entry["mcpServers"]["scantailor"];
    assert!(server["command"].as_str().unwrap().ends_with(name));
    let absolute = |p: &PathBuf| {
        std::path::absolute(p)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(
        server["args"],
        json!([
            "--allow-dir",
            absolute(&dir),
            "--allow-dir",
            absolute(&second),
            "--accel",
            "cpu"
        ])
    );
}

/// The manifest of the MCP bundle (packaging/mcpb) lists the tools of the server, lets the
/// installed one serve when it is newer, and passes the folders the user picks to --allow-dir.
#[test]
fn mcpb_manifest() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/mcpb/manifest.json"
    );
    let text = std::fs::read_to_string(path)
        .unwrap()
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"))
        .replace("@EXE@", ".exe")
        .replace("@PLATFORM@", "win32");
    let manifest: Value = serde_json::from_str(&text).expect("the manifest is JSON");

    let mut s = Session::start(&["--accel", "cpu"]);
    let (list, _) = s.request("tools/list", json!({}));
    let tools: Vec<&Value> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    let listed: Vec<&Value> = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(listed, tools, "the tools of packaging/mcpb/manifest.json");
    drop(s.stdin);
    s.child.wait().unwrap();

    let server = &manifest["server"];
    assert_eq!(server["entry_point"], "server/scantailor-mcp.exe");
    assert_eq!(
        server["mcp_config"]["command"],
        "${__dirname}/server/scantailor-mcp.exe"
    );
    assert_eq!(
        server["mcp_config"]["args"],
        json!([
            "--prefer-installed",
            "--allow-dir",
            "${user_config.allowed_directories}"
        ])
    );
    // The installed server may have tools of its own.
    assert_eq!(manifest["tools_generated"], true);
    let folders = &manifest["user_config"]["allowed_directories"];
    assert_eq!(folders["type"], "directory");
    assert_eq!(folders["multiple"], true);
}

/// The server as the Claude Desktop extension starts it (src/installed.rs), with a program that
/// stands in for the server of the installed application: only debug builds take one.
#[cfg(debug_assertions)]
mod extension {
    use std::io::Read;
    use std::path::Path;

    use super::*;

    const SERVER: &str = env!("CARGO_BIN_EXE_scantailor-mcp");
    /// Names the program that stands in for the installed server.
    const INSTALLED: &str = "SCANTAILOR_INSTALLED_MCP";

    fn start(installed: &Path, args: &[&str]) -> Session {
        Session::of(
            Command::new(SERVER)
                .arg("--prefer-installed")
                .args(args)
                .env(INSTALLED, installed)
                .env_remove("RUST_LOG")
                .stderr(Stdio::piped()),
        )
    }

    /// Closes the standard input, as a client that is done. The exit code and the log.
    fn close(mut s: Session) -> (Option<i32>, String) {
        drop(s.stdin);
        let mut log = String::new();
        let mut stderr = s.child.stderr.take().unwrap();
        stderr.read_to_string(&mut log).unwrap();
        (s.child.wait().unwrap().code(), log)
    }

    /// A program that runs `commands` of the shell, in the new folder `dir`.
    fn program(dir: &Path, commands: &str) -> PathBuf {
        let (name, first_line) = if cfg!(windows) {
            ("mcp.cmd", "@echo off\r\n")
        } else {
            ("mcp", "#!/bin/sh\n")
        };
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, format!("{first_line}{commands}")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        path
    }

    /// Stands in for an installed server: it tells its `version`, or writes its arguments in
    /// args.txt, has the server under test do the work, and ends with the code 7. That server
    /// must not find the stand-in again, even if it is told to look for it.
    fn installed(dir: &Path, version: &str) -> PathBuf {
        let commands = if cfg!(windows) {
            format!(
                "if \"%~1\"==\"--version\" (echo scantailor-mcp {version}& exit /b)\r\n\
                 echo %*> \"%~dp0args.txt\"\r\n\
                 set {INSTALLED}=\r\n\
                 \"{SERVER}\" %*\r\n\
                 exit /b 7\r\n"
            )
        } else {
            format!(
                "if [ \"$1\" = --version ]; then echo scantailor-mcp {version}; exit; fi\n\
                 echo \"$@\" > \"${{0%/*}}/args.txt\"\n\
                 unset {INSTALLED}\n\
                 \"{SERVER}\" \"$@\"\n\
                 exit 7\n"
            )
        };
        program(dir, &commands)
    }

    fn temp_dir(name: &str) -> TempDir {
        TempDir(std::env::temp_dir().join(format!("st-{name}-{}", std::process::id())))
    }

    #[test]
    fn a_newer_installed_server_serves() {
        let tmp = temp_dir("newer");
        let newer = installed(&tmp.0.join("Program Files"), "999.0.0");
        let (scans, pages) = (tmp.0.join("my scans"), tmp.0.join("pages"));
        let folders = [scans.to_str().unwrap(), pages.to_str().unwrap()];
        let mut s = start(
            &newer,
            &["--accel", "cpu", "--allow-dir", folders[0], folders[1]],
        );
        let (init, _) = s.request("initialize", json!({"protocolVersion": "2025-06-18"}));
        assert_eq!(init["result"]["serverInfo"]["name"], "scantailor-mcp");
        // It got the folders, and works on both messages and answers.
        for (folder, allowed) in [(&scans, true), (&pages, true), (&tmp.0, false)] {
            let file = folder.join("book.json");
            let (content, is_error) = s.call("open_project", json!({"path": file}));
            let text = content[0]["text"].as_str().unwrap();
            assert!(is_error && text.contains("outside") != allowed, "{text}");
        }
        let (code, log) = close(s);
        assert_eq!(code, Some(7), "{log}");
        assert!(log.contains("the installed 999.0.0 serves"), "{log}");
        assert_eq!(log.matches("ready on stdio").count(), 1, "{log}");
        let args = std::fs::read_to_string(newer.with_file_name("args.txt")).unwrap();
        assert!(args.starts_with("--accel cpu --allow-dir "), "{args}");
        assert!(!args.contains("--prefer-installed"), "{args}");
    }

    #[test]
    fn the_extension_serves_itself_otherwise() {
        let tmp = temp_dir("otherwise");
        let dir = |name: &str| tmp.0.join(name);
        let older = installed(&dir("older"), "0.0.1");
        let not_a_program = dir("older").join(if cfg!(windows) { "text.exe" } else { "text" });
        std::fs::write(&not_a_program, "not a program").unwrap();
        for (installed, why) in [
            (dir("nothing").join("mcp"), "is not installed"),
            (older.clone(), "the installed 0.0.1 is not newer"),
            // The same version.
            (PathBuf::from(SERVER), "is not newer"),
            (not_a_program, "does not start"),
            (program(&dir("fails"), "exit 3\n"), "does not start: exit"),
            (
                program(&dir("other"), "echo 999.0.0\n"),
                "does not start: unexpected answer",
            ),
        ] {
            let mut s = start(&installed, &["--accel", "cpu"]);
            let (init, _) = s.request("initialize", json!({}));
            let version = env!("CARGO_PKG_VERSION");
            assert_eq!(init["result"]["serverInfo"]["version"], version);
            let (code, log) = close(s);
            assert_eq!(code, Some(0), "{log}");
            assert!(log.contains(why), "{why}: {log}");
            assert!(log.contains(&format!("this {version} serves")), "{log}");
        }
        assert!(!older.with_file_name("args.txt").exists());
    }

    /// On Windows the installed server is a second process, and a client may end the one it
    /// started, without closing the standard input.
    #[cfg(windows)]
    #[test]
    fn the_installed_server_ends_with_the_extension() {
        let tmp = temp_dir("ends");
        let mut s = start(&installed(&tmp.0, "999.0.0"), &["--accel", "cpu"]);
        s.request("initialize", json!({}));
        s.child.kill().unwrap();
        // The standard output closes when the last process that has it ends.
        let end = s.rx.recv_timeout(Duration::from_secs(30));
        assert_eq!(end, Err(mpsc::RecvTimeoutError::Disconnected));
    }
}

/// `--register` runs the command line of the client: here a stand-in that writes down what it
/// is asked.
#[test]
fn register_runs_the_client() {
    let dir = std::env::temp_dir().join(format!("st-register-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let calls = dir.join("calls.txt");
    let _ = std::fs::remove_file(&calls);
    if cfg!(windows) {
        let script = "@echo off\r\necho %*>> \"%~dp0calls.txt\"\r\n";
        std::fs::write(dir.join("claude.cmd"), script).unwrap();
    } else {
        let path = dir.join("claude");
        // Not dirname: the PATH of the server below has only this folder.
        let script = "#!/bin/sh\necho \"$@\" >> \"${0%/*}/calls.txt\"\n";
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let scans = dir.join("my scans");
    // Only the stand-in can be found: not a real client of this computer.
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"))
            .args(args)
            .env("PATH", &dir)
            .env("PATHEXT", ".EXE;.CMD")
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .env("APPDATA", &dir)
            .env("LOCALAPPDATA", &dir)
            .output()
            .unwrap()
    };
    let out = run(&[
        "--register",
        "claude",
        "--allow-dir",
        scans.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout} {stderr}");
    assert!(stdout.contains("Registered in Claude Code"), "{stdout}");
    let log = std::fs::read_to_string(&calls).unwrap();
    let lines: Vec<&str> = log.lines().map(str::trim).collect();
    assert_eq!(lines[0], "mcp remove --scope user scantailor", "{log}");
    assert!(
        lines[1].starts_with("mcp add --scope user scantailor -- "),
        "{log}"
    );
    assert!(
        lines[1].contains("--allow-dir") && lines[1].contains("my scans"),
        "{log}"
    );

    // Codex is not there: registering fails and tells how to do it by hand; unregistering
    // fails too, so that the uninstaller can tell, after taking the server out of the others.
    let out = run(&["--register", "codex"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("codex mcp add scantailor -- "), "{stderr}");
    let out = run(&["--unregister", "codex", "--unregister", "claude"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("not taken out of Codex"), "{stderr}");
    let log = std::fs::read_to_string(&calls).unwrap();
    assert_eq!(
        log.lines().last().unwrap().trim(),
        "mcp remove --scope user scantailor"
    );
    let out = run(&["--unregister", "claude"]);
    assert!(out.status.success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clients that have the server in a JSON file: only that entry of the file changes.
#[test]
fn register_in_configuration_files() {
    let dir = std::env::temp_dir().join(format!("st-clients-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"))
            .args(args)
            .env("HOME", &dir)
            .env("USERPROFILE", &dir)
            .env("APPDATA", dir.join("settings"))
            .env("XDG_CONFIG_HOME", dir.join("settings"))
            .output()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (out.status.success(), text(&out.stdout) + &text(&out.stderr))
    };
    let code = if cfg!(target_os = "macos") {
        "Library/Application Support/Code/User/mcp.json"
    } else {
        "settings/Code/User/mcp.json"
    };
    for (client, file, key) in [
        ("vscode", code, "servers"),
        ("cursor", ".cursor/mcp.json", "mcpServers"),
        ("lmstudio", ".lmstudio/mcp.json", "mcpServers"),
        ("gemini", ".gemini/settings.json", "mcpServers"),
    ] {
        let file = dir.join(file);
        let config =
            || -> Value { serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap() };
        // Without its folder the client is not there: nothing is made for it.
        let (ok, text) = run(&["--register", client]);
        assert!(
            !ok && text.contains("by hand") && text.contains(key),
            "{text}"
        );
        assert!(!file.parent().unwrap().exists());

        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let (ok, text) = run(&["--register", client]);
        assert!(ok, "{text}");
        assert_eq!(config()[key]["scantailor"]["args"], json!([]));

        let mut other = config();
        other["other"] = json!({"kept": true});
        std::fs::write(&file, other.to_string()).unwrap();
        let (ok, text) = run(&["--register", client, "--jobs", "2"]);
        assert!(ok, "{text}");
        let registered = config();
        let server = &registered[key]["scantailor"];
        let command = server["command"].as_str().unwrap();
        assert!(command.contains("scantailor-mcp"), "{command}");
        assert_eq!(server["args"], json!(["--jobs", "2"]));
        assert_eq!(registered["other"], json!({"kept": true}));

        // The installer leaves the options that the user gave.
        let (ok, text) = run(&["--register", client, "--keep-registered"]);
        assert!(ok && text.contains("left as it is"), "{text}");
        assert_eq!(config(), registered);

        let (ok, text) = run(&["--unregister", client]);
        assert!(ok, "{text}");
        assert_eq!(config()[key], json!({}));
        assert!(!run(&["--unregister", client]).0);

        // Comments would be lost: the file is left alone.
        let comment = "{\n  // mine\n}\n";
        std::fs::write(&file, comment).unwrap();
        let (ok, text) = run(&["--register", client]);
        assert!(!ok && text.contains("by hand"), "{text}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), comment);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

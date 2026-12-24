//! Drives the server binary over stdio the way an MCP client does.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use scantailor_core::io::{OutputFormat, OutputImage, TiffCompression, save_image};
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
        let mut child = Command::new(env!("CARGO_BIN_EXE_scantailor-mcp"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
    assert_eq!(tools.len(), 17);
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
    let project = s.call_json("get_project", json!({}));
    assert_eq!(project["options"]["pdf"]["jpeg_quality"], 70);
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
        assert!(report["pages"][0]["words"].is_u64(), "{report}");
        assert!(out_dir.join("ocr").join("scan_1L.tif.hocr").exists());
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

/// The manifest of the MCP bundle (packaging/mcpb) lists the tools of the server, and passes
/// the folders the user picks to --allow-dir.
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
        json!(["--allow-dir", "${user_config.allowed_directories}"])
    );
    let folders = &manifest["user_config"]["allowed_directories"];
    assert_eq!(folders["type"], "directory");
    assert_eq!(folders["multiple"], true);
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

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
    let (init, _) = s.request("initialize", json!({"protocolVersion": "1999-01-01"}));
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    s.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));

    let (list, _) = s.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 14);
    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
    }
    let (resp, _) = s.request("tools/call", json!({"name": "nope", "arguments": {}}));
    assert_eq!(resp["error"]["code"], -32602);
    let (resp, _) = s.request("no/such/method", json!({}));
    assert_eq!(resp["error"]["code"], -32601);
    let (resp, _) = s.request("ping", json!({}));
    assert_eq!(resp["result"], json!({}));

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

    let (resp, notes) = s.request(
        "tools/call",
        json!({"name": "process", "arguments": {}, "_meta": {"progressToken": 7}}),
    );
    let report: Value =
        serde_json::from_str(resp["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(report["written"], 2, "{report}");
    assert!(
        notes
            .iter()
            .any(|n| n["method"] == "notifications/progress" && n["params"]["progressToken"] == 7)
    );
    assert!(out_dir.join("scan_1L.tif").exists() && out_dir.join("scan_2R.tif").exists());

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

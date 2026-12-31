//! MCP (Model Context Protocol) server for the ScanTailor Universal Rust port: JSON-RPC 2.0
//! over stdio, one message per line. Tool calls run one at a time on a worker thread, so pings
//! and cancellations are answered while a long batch runs; the longest work has a thread of its
//! own ([`job`]). Logs go to stderr.
//!
//! Clients start the server with every session and leave it running, used or not. So it opens
//! the GPU when a tool needs it, and gives its memory back after [`IDLE`] without a tool call.

mod clients;
mod extension;
mod installed;
mod job;
mod prompts;
mod server;
mod tools;

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use scantailor_core::{AccelMode, Accelerator};
use serde_json::{Value, json};

use crate::clients::Client;
use crate::server::Server;

/// Protocol revisions this server speaks, newest first.
const PROTOCOL_VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

const HELP: &str = "\
scantailor-mcp: MCP server (stdio) of the ScanTailor Universal Rust port.

Usage: scantailor-mcp [options]

Options:
  --accel <auto|cpu|gpu>  Where image processing runs (default auto: the GPU when available)
  -j, --jobs <n>          Images processed in parallel (default: CPU cores / 4, 1 to 4)
  --project <file>        Open this project file at startup
  --allow-dir <dir>...    Only read and write files inside these directories (one or
                          more, up to the next option; repeatable; default: no
                          restriction)
  -v, --verbose           More log output on stderr (-vv for even more)
  --register <client>     Register this server, with the other options given, in an AI
                          application, replacing an earlier registration (repeatable):
                            claude          Claude Code, for all your projects
                            claude-desktop  Claude Desktop: opens it with an extension
                                            to accept, where you choose the folders
                            codex           OpenAI Codex
                            vscode          VS Code (GitHub Copilot)
                            cursor          Cursor
                            lmstudio        LM Studio
                            gemini          Gemini CLI
  --keep-registered       With --register: leave a registration of this same program as it
                          is, with the options it has
  --unregister <client>   Take this server out of an application (repeatable); fails when
                          it is not there to take out
  --extension <file>      Write the Claude Desktop extension (.mcpb) with this server, to
                          install in its Settings > Extensions
  --print-config          Print how to register this server, with the other options given,
                          in these applications and in other MCP clients
  --prefer-installed      Let the server of the ScanTailor Rust installed on this computer
                          (by its Windows installer, or in an Applications folder of
                          macOS) serve instead, with the other options given, when it is
                          newer than this one: for the Claude Desktop extension
  -h, --help              Print this help
  -V, --version           Print the version

Register it in an MCP client as a stdio server, for example:
  scantailor-mcp --register claude --allow-dir D:\\scans
";

/// How long the server waits for a tool call before it gives its memory back. Opening the GPU
/// again takes about half a second.
const IDLE: Duration = Duration::from_secs(120);

struct Config {
    accel: AccelMode,
    jobs: usize,
    project: Option<PathBuf>,
    allow: Vec<PathBuf>,
    verbose: u8,
    /// The options to give the server when it is registered (`--print-config`).
    server_args: Vec<String>,
}

fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 4).clamp(1, 4)
}

fn parse_args() -> Result<Option<Config>> {
    let mut cfg = Config {
        accel: AccelMode::Auto,
        jobs: default_jobs(),
        project: None,
        allow: Vec::new(),
        verbose: 0,
        server_args: Vec::new(),
    };
    let mut print_config = false;
    let mut keep = false;
    let mut extension = None;
    let mut register = Vec::new();
    let mut unregister = Vec::new();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        let (key, inline) = match arg.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k.to_string(), Some(v.to_string())),
            _ => (arg.clone(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next())
                .with_context(|| format!("{key} needs a value"))
        };
        match key.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("scantailor-mcp {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--accel" => {
                let v = value()?;
                cfg.accel = AccelMode::parse(&v).context("--accel must be auto, cpu or gpu")?;
                cfg.server_args.extend(["--accel".into(), v]);
            }
            "-j" | "--jobs" => {
                cfg.jobs = value()?
                    .parse::<usize>()
                    .context("--jobs must be a number")?
                    .max(1);
                cfg.server_args
                    .extend(["--jobs".into(), cfg.jobs.to_string()]);
            }
            "--project" => {
                let p = PathBuf::from(value()?);
                cfg.server_args
                    .extend(["--project".into(), absolute_arg(&p)]);
                cfg.project = Some(p);
            }
            "--allow-dir" => {
                let mut dirs = vec![value()?];
                // More directories may follow up to the next option: the way an MCP bundle
                // (Claude Desktop) passes the folders the user picked.
                if inline.is_none() {
                    while let Some(dir) = args.next_if(|a| !a.starts_with('-')) {
                        dirs.push(dir);
                    }
                }
                for dir in dirs {
                    let p = PathBuf::from(dir);
                    cfg.server_args
                        .extend(["--allow-dir".into(), absolute_arg(&p)]);
                    cfg.allow.push(p);
                }
            }
            "--print-config" => print_config = true,
            "--keep-registered" => keep = true,
            "--extension" => extension = Some(PathBuf::from(value()?)),
            "--register" => register.push(Client::parse(&value()?)?),
            "--unregister" => unregister.push(Client::parse(&value()?)?),
            // `main` has seen to it; a server registered with it needs it again.
            installed::OPTION => cfg.server_args.push(key),
            "-v" | "--verbose" => cfg.verbose += 1,
            "-vv" => cfg.verbose += 2,
            other => bail!("unknown argument {other:?} (see --help)"),
        }
    }
    if print_config {
        print!("{}", clients::print_config(&cfg.server_args)?);
        return Ok(None);
    }
    if let Some(file) = extension {
        let exe = std::env::current_exe().context("cannot find the path of this program")?;
        extension::write(&file, &exe, &cfg.server_args)?;
        println!("Wrote {}", file.display());
        return Ok(None);
    }
    if !register.is_empty() || !unregister.is_empty() {
        // Every client is tried; the uninstaller tells the user when one was not reached.
        let mut missed = Vec::new();
        for client in unregister {
            if let Err(e) = clients::unregister(client) {
                eprintln!("scantailor-mcp: {e:#}");
                missed.push(client.name());
            }
        }
        for client in register {
            clients::register(client, &cfg.server_args, keep)?;
        }
        if !missed.is_empty() {
            bail!("scantailor was not taken out of {}", missed.join(", "));
        }
        return Ok(None);
    }
    Ok(Some(cfg))
}

/// A path given on the command line, made absolute: the MCP client starts the server in a
/// folder of its own.
fn absolute_arg(p: &Path) -> String {
    std::path::absolute(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

fn init_logging(verbose: u8) {
    let (own, noisy) = match verbose {
        0 => (log::LevelFilter::Info, log::LevelFilter::Error),
        1 => (log::LevelFilter::Debug, log::LevelFilter::Warn),
        _ => (log::LevelFilter::Trace, log::LevelFilter::Debug),
    };
    let mut b = env_logger::Builder::new();
    b.target(env_logger::Target::Stderr)
        .filter_level(log::LevelFilter::Warn)
        .format_timestamp_millis();
    for m in [
        "scantailor_mcp",
        "scantailor_core",
        "scantailor_gpu",
        "scantailor_imageproc",
    ] {
        b.filter_module(m, own);
    }
    // The graphics stack is chatty (Vulkan loader messages etc.).
    for m in ["wgpu", "wgpu_core", "wgpu_hal", "naga"] {
        b.filter_module(m, noisy);
    }
    b.parse_default_env().init();
}

fn main() -> ExitCode {
    let given = std::env::args_os().skip(1);
    let (prefer_installed, others): (Vec<OsString>, Vec<OsString>) =
        given.partition(|arg| arg == installed::OPTION);
    if !prefer_installed.is_empty() {
        installed::serve_instead(&others);
    }
    let cfg = match parse_args() {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("scantailor-mcp: {e:#}");
            return ExitCode::from(2);
        }
    };
    init_logging(cfg.verbose);
    match run(cfg) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cfg: Config) -> Result<()> {
    let accel = match cfg.accel {
        // Fails here when there is no GPU.
        AccelMode::Gpu => Accelerator::new(cfg.accel)?,
        AccelMode::Auto | AccelMode::Cpu => Accelerator::lazy(cfg.accel),
    };
    let mut server = Server::new(accel, cfg.jobs, &cfg.allow);
    if let Some(file) = &cfg.project {
        server
            .open(file)
            .with_context(|| format!("cannot open the project {}", file.display()))?;
        log::info!("project {} opened", file.display());
    }

    let shared = Arc::new(Shared::default());
    let (tx, rx) = mpsc::channel::<Call>();
    let worker = {
        let shared = shared.clone();
        std::thread::Builder::new()
            .name("tools".into())
            .stack_size(16 << 20)
            .spawn(move || run_tools(server, rx, &shared))?
    };

    log::info!(
        "scantailor-mcp {} ready on stdio",
        env!("CARGO_PKG_VERSION")
    );
    let mut input = std::io::stdin().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match input.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                log::error!("cannot read stdin: {e}");
                break;
            }
        }
        let text = String::from_utf8_lossy(&buf);
        let line = text.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(msg) => handle_message(msg, &tx, &shared),
            Err(e) => send(&error_response(
                Value::Null,
                PARSE_ERROR,
                &format!("parse error: {e}"),
            )),
        }
    }
    log::info!("stdin closed, shutting down");
    shared.shutdown.store(true, Ordering::SeqCst);
    drop(tx);
    let _ = worker.join();
    Ok(())
}

/// State shared by the reader and the tool worker.
#[derive(Default)]
struct Shared {
    /// Ids (as JSON text) of requests the client cancelled.
    cancelled: Mutex<HashSet<String>>,
    /// Set when stdin is closed: running tools stop at the next occasion.
    shutdown: AtomicBool,
}

impl Shared {
    fn cancel(&self, id: &Value) {
        let mut set = self.cancelled.lock().unwrap();
        if set.len() > 1000 {
            set.clear();
        }
        set.insert(id.to_string());
    }

    fn is_cancelled(&self, id: &Value) -> bool {
        self.shutdown.load(Ordering::SeqCst)
            || self.cancelled.lock().unwrap().contains(&id.to_string())
    }

    /// Forgets the request; returns whether it was cancelled.
    fn finish(&self, id: &Value) -> bool {
        self.cancelled.lock().unwrap().remove(&id.to_string())
    }
}

/// A `tools/call` request waiting for the worker.
struct Call {
    id: Value,
    name: String,
    args: Value,
    progress_token: Option<Value>,
}

/// What a running tool can do besides computing its result: report progress and notice
/// cancellation.
pub struct Ctx<'a> {
    shared: &'a Shared,
    id: &'a Value,
    progress_token: Option<&'a Value>,
    last_progress: Cell<Option<usize>>,
}

impl Ctx<'_> {
    /// Sends a progress notification (when the client asked for them) and logs it.
    pub fn progress(&self, done: usize, total: usize, message: &str) {
        log::info!("{message}");
        self.notify(done, total, message);
    }

    /// Sends a progress notification, when the client asked for them and there is progress.
    pub fn notify(&self, done: usize, total: usize, message: &str) {
        let Some(token) = self.progress_token else {
            return;
        };
        // The progress value must increase with every notification.
        if self.last_progress.get().is_some_and(|last| done <= last) {
            return;
        }
        self.last_progress.set(Some(done));
        send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": done,
                "total": total,
                "message": message,
            }
        }));
    }

    /// Fails if the request was cancelled or the server is shutting down.
    pub fn check(&self) -> Result<()> {
        if self.shared.is_cancelled(self.id) {
            bail!("cancelled");
        }
        Ok(())
    }
}

/// The next tool call; `None` when there will be no more. `idle` runs once if none comes for
/// `wait`.
fn next_call(rx: &mpsc::Receiver<Call>, wait: Duration, idle: impl FnOnce()) -> Option<Call> {
    match rx.recv_timeout(wait) {
        Ok(call) => Some(call),
        Err(mpsc::RecvTimeoutError::Disconnected) => None,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            idle();
            rx.recv().ok()
        }
    }
}

/// How often the server looks at the work in the background while no call comes.
const LOOK_AT_WORK: Duration = Duration::from_millis(250);

/// [`next_call`] of a server that may have work in the background, which is looked after until
/// the call comes; the server is not idle before its end.
fn next_call_for(server: &mut Server, rx: &mpsc::Receiver<Call>) -> Option<Call> {
    while server.is_working() {
        match rx.recv_timeout(LOOK_AT_WORK) {
            Ok(call) => return Some(call),
            Err(mpsc::RecvTimeoutError::Timeout) => server.poll(),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                server.stop_work();
                return None;
            }
        }
    }
    next_call(rx, IDLE, || server.release())
}

fn run_tools(mut server: Server, rx: mpsc::Receiver<Call>, shared: &Shared) {
    while let Some(call) = next_call_for(&mut server, &rx) {
        if shared.is_cancelled(&call.id) {
            shared.finish(&call.id);
            continue;
        }
        let started = Instant::now();
        let ctx = Ctx {
            shared,
            id: &call.id,
            progress_token: call.progress_token.as_ref(),
            last_progress: Cell::new(None),
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            server.call(&call.name, &call.args, &ctx)
        }));
        if shared.finish(&call.id) {
            log::info!("{} cancelled", call.name);
            continue;
        }
        let result = match outcome {
            Ok(Ok(content)) => {
                log::info!(
                    "{} done in {:.2} s",
                    call.name,
                    started.elapsed().as_secs_f64()
                );
                json!({ "content": content })
            }
            Ok(Err(e)) => {
                log::warn!("{} failed: {e:#}", call.name);
                tool_error(&format!("{e:#}"))
            }
            Err(panic) => {
                let msg = job::panic_message(&*panic);
                log::error!("{} panicked: {msg}", call.name);
                tool_error(&format!("internal error: {msg}"))
            }
        };
        send(&json!({"jsonrpc": "2.0", "id": call.id, "result": result}));
    }
}

fn tool_error(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

fn handle_message(msg: Value, tx: &mpsc::Sender<Call>, shared: &Shared) {
    let Some(obj) = msg.as_object() else {
        let reason = if msg.is_array() {
            "batches are not supported"
        } else {
            "a message must be a JSON object"
        };
        send(&error_response(Value::Null, INVALID_REQUEST, reason));
        return;
    };
    let method = obj.get("method").and_then(Value::as_str);
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    match (method, obj.get("id")) {
        // A response to a request of ours: the server sends none.
        (None, _) => log::debug!("ignored message without a method"),
        (Some(method), None) => handle_notification(method, &params, shared),
        (Some(method), Some(id)) => handle_request(method, id.clone(), params, tx),
    }
}

fn handle_notification(method: &str, params: &Value, shared: &Shared) {
    match method {
        "notifications/cancelled" => {
            if let Some(id) = params.get("requestId") {
                log::info!(
                    "request {id} cancelled by the client{}",
                    params
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default()
                );
                shared.cancel(id);
            }
        }
        "notifications/initialized" => log::debug!("client initialized"),
        _ => log::debug!("ignored notification {method}"),
    }
}

fn handle_request(method: &str, id: Value, params: Value, tx: &mpsc::Sender<Call>) {
    let result = match method {
        "initialize" => Ok(initialize(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::list() })),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if tools::find(name).is_none() {
                Err((INVALID_PARAMS, format!("unknown tool {name:?}")))
            } else {
                let call = Call {
                    id: id.clone(),
                    name: name.to_string(),
                    args: params.get("arguments").cloned().unwrap_or(Value::Null),
                    progress_token: params.pointer("/_meta/progressToken").cloned(),
                };
                match tx.send(call) {
                    // The worker answers.
                    Ok(()) => return,
                    Err(_) => Err((INTERNAL_ERROR, "the tool worker has stopped".to_string())),
                }
            }
        }
        "prompts/list" => Ok(json!({ "prompts": prompts::list() })),
        "prompts/get" => prompts::get(&params).map_err(|e| (INVALID_PARAMS, e)),
        // Not advertised, but some clients ask anyway.
        "resources/list" => Ok(json!({ "resources": [] })),
        "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
        _ => Err((METHOD_NOT_FOUND, format!("method not found: {method}"))),
    };
    send(&match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => error_response(id, code, &message),
    });
}

fn initialize(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = PROTOCOL_VERSIONS
        .iter()
        .find(|v| **v == requested)
        .copied()
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    let client = params.get("clientInfo");
    log::info!(
        "initialize: client {} {}, protocol {requested} -> {version}",
        client
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("?"),
        client
            .and_then(|c| c.get("version"))
            .and_then(Value::as_str)
            .unwrap_or("")
    );
    json!({
        "protocolVersion": version,
        "capabilities": {
            "tools": { "listChanged": false },
            "prompts": { "listChanged": false },
        },
        "serverInfo": {
            "name": "scantailor-mcp",
            "title": "ScanTailor Universal (Rust port)",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": tools::INSTRUCTIONS,
    })
}

fn error_response(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Writes one message to stdout, on one line.
fn send(msg: &Value) {
    let mut line = msg.to_string();
    line.push('\n');
    let mut out = std::io::stdout().lock();
    if let Err(e) = out.write_all(line.as_bytes()).and_then(|()| out.flush()) {
        log::debug!("cannot write to stdout: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The server gives its memory back once each time it is left alone, and never between
    /// calls that follow each other.
    #[test]
    fn idle_between_calls() {
        let call = |name: &str| Call {
            id: json!(1),
            name: name.into(),
            args: Value::Null,
            progress_token: None,
        };
        let (tx, rx) = mpsc::channel();
        let idle = Cell::new(0);
        let next = |ms| {
            next_call(&rx, Duration::from_millis(ms), || idle.set(idle.get() + 1)).map(|c| c.name)
        };
        tx.send(call("a")).unwrap();
        tx.send(call("b")).unwrap();
        assert_eq!(next(60_000).as_deref(), Some("a"));
        assert_eq!(next(60_000).as_deref(), Some("b"));
        assert_eq!(idle.get(), 0);
        // A call that comes after many times the wait.
        let late = tx.clone();
        let call = call("late");
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            late.send(call).unwrap();
        });
        assert_eq!(next(5).as_deref(), Some("late"));
        assert_eq!(idle.get(), 1);
        sender.join().unwrap();
        // The client is gone.
        drop(tx);
        assert_eq!(next(60_000), None);
        assert_eq!(idle.get(), 1);
    }
}

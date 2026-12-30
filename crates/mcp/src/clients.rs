//! Registers this server in the AI applications (MCP clients) of this computer: `--register`,
//! `--unregister` and `--print-config`. The Windows installer runs the first two.
//!
//! Each application is told in its own way: by its command line, in its configuration file, or
//! with an extension that it opens and the user accepts (Claude Desktop, src/extension.rs).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::extension;

/// The name of this server in MCP clients.
const SERVER_NAME: &str = "scantailor";

/// An application that can use this server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Client {
    /// Claude Code: `claude mcp add --scope user`.
    Claude,
    /// Claude Desktop: an extension, which it installs when the user accepts it.
    ClaudeDesktop,
    /// OpenAI Codex: `codex mcp add`, in `~/.codex/config.toml`.
    Codex,
    VsCode,
    Cursor,
    LmStudio,
    Gemini,
}

/// How a client is told about a server.
enum Way {
    /// By the command line program of this name.
    Program(&'static str),
    /// In a JSON file, in the object of this name. The folder of the file is there once the
    /// client was started for the first time.
    File(Option<PathBuf>, &'static str),
    /// By opening an extension.
    Extension,
}

const CLIENTS: &[(&str, Client)] = &[
    ("claude", Client::Claude),
    ("claude-code", Client::Claude),
    ("claude-desktop", Client::ClaudeDesktop),
    ("codex", Client::Codex),
    ("vscode", Client::VsCode),
    ("cursor", Client::Cursor),
    ("lmstudio", Client::LmStudio),
    ("gemini", Client::Gemini),
];

impl Client {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.to_ascii_lowercase();
        match CLIENTS.iter().find(|(id, _)| *id == s) {
            Some((_, client)) => Ok(*client),
            None => {
                let ids: Vec<&str> = CLIENTS.iter().map(|(id, _)| *id).collect();
                bail!("unknown MCP client {s:?}: one of {}", ids.join(", "))
            }
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Client::Claude => "Claude Code",
            Client::ClaudeDesktop => "Claude Desktop",
            Client::Codex => "Codex",
            Client::VsCode => "VS Code",
            Client::Cursor => "Cursor",
            Client::LmStudio => "LM Studio",
            Client::Gemini => "Gemini CLI",
        }
    }

    fn way(self) -> Way {
        let in_home = |file: &str| home().map(|h| h.join(file));
        match self {
            Client::Claude => Way::Program("claude"),
            Client::Codex => Way::Program("codex"),
            Client::ClaudeDesktop => Way::Extension,
            Client::VsCode => {
                let settings = if cfg!(windows) {
                    folder("APPDATA")
                } else if cfg!(target_os = "macos") {
                    in_home("Library/Application Support")
                } else {
                    folder("XDG_CONFIG_HOME").or_else(|| in_home(".config"))
                };
                let file = settings.map(|s| s.join("Code").join("User").join("mcp.json"));
                Way::File(file, "servers")
            }
            Client::Cursor => Way::File(in_home(".cursor/mcp.json"), "mcpServers"),
            Client::LmStudio => Way::File(in_home(".lmstudio/mcp.json"), "mcpServers"),
            Client::Gemini => Way::File(in_home(".gemini/settings.json"), "mcpServers"),
        }
    }

    /// The arguments of its program that add this server; its command follows.
    fn add_args(self) -> &'static [&'static str] {
        match self {
            Client::Claude => &["mcp", "add", "--scope", "user", SERVER_NAME, "--"],
            _ => &["mcp", "add", SERVER_NAME, "--"],
        }
    }

    /// The arguments of its program that remove this server.
    fn remove_args(self) -> &'static [&'static str] {
        match self {
            Client::Claude => &["mcp", "remove", "--scope", "user", SERVER_NAME],
            _ => &["mcp", "remove", SERVER_NAME],
        }
    }

    /// The arguments of its program that show this server.
    fn get_args(self) -> &'static [&'static str] {
        match self {
            Client::Codex => &["mcp", "get", SERVER_NAME, "--json"],
            _ => &["mcp", "get", SERVER_NAME],
        }
    }
}

/// The folder that the environment variable `name` holds.
fn folder(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home() -> Option<PathBuf> {
    folder(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

fn this_exe() -> Result<PathBuf> {
    std::env::current_exe().context("cannot find the path of this program")
}

/// `--register`: adds this server, with `args`, to `client`, replacing what was registered
/// under its name. With `keep`, a registration of this same program stays as it is, with the
/// options it has: the folders it may use, for instance.
pub fn register(client: Client, args: &[String], keep: bool) -> Result<()> {
    let exe = this_exe()?;
    let exe_text = exe.to_string_lossy();
    let name = client.name();
    let kept = || println!("Already registered in {name} as {SERVER_NAME}: left as it is");
    match client.way() {
        Way::Program(program_name) => {
            let command = add_command(client, program_name, &exe_text, args);
            let Some(program) = find_program(program_name) else {
                bail!(
                    "{name} ({program_name}) not found: install it, or register this server \
                     with\n  {}",
                    command_line(&command)
                );
            };
            if keep
                && let Ok((true, text)) = run_client(&program, client.get_args())
                && names_program(&text, &exe_text)
            {
                kept();
                return Ok(());
            }
            // `mcp add` refuses a name that is taken: an earlier installation, another folder.
            let _ = run_client(&program, client.remove_args());
            let (ok, text) = run_client(&program, &command[1..])?;
            if !ok {
                bail!(
                    "{name} could not register this server: {text}\n  {}",
                    command_line(&command)
                );
            }
            println!(
                "Registered in {name} as {SERVER_NAME}: {}",
                command_line(&command)
            );
        }
        Way::File(file, key) => {
            let entry = file_entry(client, &exe_text, args);
            let by_hand = || {
                let entry = json!({key: {SERVER_NAME: entry}});
                format!("register this server by hand:\n{entry:#}")
            };
            let file = file
                .filter(|f| f.parent().is_some_and(Path::is_dir))
                .with_context(|| {
                    format!(
                        "{name} not found: install it and start it once, or {}",
                        by_hand()
                    )
                })?;
            let text = read_config(&file)?;
            if keep
                && let Ok(config) = serde_json::from_str::<Value>(without_bom(&text))
                && let Some(command) = config[key][SERVER_NAME]["command"].as_str()
                && names_program(command, &exe_text)
            {
                kept();
                return Ok(());
            }
            let text = with_server(&text, key, Some(&entry))
                .with_context(|| format!("cannot change {}: {}", file.display(), by_hand()))?;
            write_config(&file, &text)?;
            println!(
                "Registered in {name} as {SERVER_NAME}, in {}",
                file.display()
            );
        }
        Way::Extension => {
            let version = env!("CARGO_PKG_VERSION");
            // Claude Desktop reads the file when the user accepts the extension: it stays.
            let file = std::env::temp_dir().join(format!("ScanTailorRust-{version}.mcpb"));
            let Some(program) = find_claude_desktop() else {
                bail!(
                    "{name} not found: install it and try again, or write the extension with \
                     --extension <file.mcpb> and install it in Settings > Extensions of {name}"
                );
            };
            extension::write(&file, &exe, args)?;
            open_in(&program, &file)
                .with_context(|| format!("cannot open {} in {name}", file.display()))?;
            println!(
                "{name} opens the extension: accept it there and choose the folders it may use \
                 ({})",
                file.display()
            );
        }
    }
    Ok(())
}

/// `--unregister`: takes this server out of `client`. An error when the client or the server
/// is not there: registered for another account, for instance.
pub fn unregister(client: Client) -> Result<()> {
    let name = client.name();
    match client.way() {
        Way::Program(program_name) => {
            let program = find_program(program_name)
                .with_context(|| format!("{name} ({program_name}) not found"))?;
            let (ok, text) = run_client(&program, client.remove_args())?;
            if !ok {
                bail!("{name} did not remove {SERVER_NAME}: {text}");
            }
        }
        Way::File(file, key) => {
            let file = file
                .filter(|f| f.is_file())
                .with_context(|| format!("{name} has no configuration file"))?;
            let text = with_server(&read_config(&file)?, key, None)
                .with_context(|| format!("cannot take {SERVER_NAME} out of {}", file.display()))?;
            write_config(&file, &text)?;
        }
        Way::Extension => bail!("remove the extension in Settings > Extensions of {name}"),
    }
    println!("Removed {SERVER_NAME} from {name}");
    Ok(())
}

/// Whether `text`, which a client tells or has in its configuration, names the program `exe`.
fn names_program(text: &str, exe: &str) -> bool {
    let plain = |s: &str| {
        if cfg!(windows) {
            // Backslashes may be doubled, as in JSON.
            s.replace("\\\\", "\\").replace('/', "\\").to_lowercase()
        } else {
            s.to_string()
        }
    };
    plain(text).contains(&plain(exe))
}

/// This server in the configuration file of `client`.
fn file_entry(client: Client, exe: &str, args: &[String]) -> Value {
    let mut entry = json!({"command": exe, "args": args});
    if client == Client::VsCode {
        entry["type"] = json!("stdio");
    }
    entry
}

/// The configuration file of a client; nothing when it is not there yet.
fn read_config(file: &Path) -> Result<String> {
    match std::fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        text => text.with_context(|| format!("cannot read {}", file.display())),
    }
}

/// Written in place: a link stays a link, and the file keeps its permissions.
fn write_config(file: &Path, text: &str) -> Result<()> {
    std::fs::write(file, text).with_context(|| format!("cannot write {}", file.display()))
}

fn without_bom(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// The members of a JSON object, in their order, with the values as they are written.
#[derive(Default)]
struct Members(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Members {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = Members;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Members, A::Error> {
                let mut members = Vec::new();
                while let Some(member) = map.next_entry()? {
                    members.push(member);
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

impl Members {
    /// The object as text, its members `depth` indentations deep.
    fn text(&self, indent: &str, depth: usize) -> String {
        if self.0.is_empty() {
            return "{}".into();
        }
        let members: Vec<String> = self
            .0
            .iter()
            .map(|(k, v)| format!("{}{}: {v}", indent.repeat(depth), json!(k)))
            .collect();
        format!(
            "{{\n{}\n{}}}",
            members.join(",\n"),
            indent.repeat(depth - 1)
        )
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.0.iter().position(|(k, _)| k == name)
    }

    /// Puts `value` under `name`, in the place of the one there.
    fn set(&mut self, name: &str, value: String) -> Result<()> {
        let value = RawValue::from_string(value)?;
        match self.position(name) {
            Some(i) => self.0[i].1 = value,
            None => self.0.push((name.into(), value)),
        }
        Ok(())
    }
}

/// The JSON configuration `text` with this server as `entry` in its object `key`, or without it.
/// The rest stays as the user wrote it. An error when it has something that JSON has not, such as
/// comments, which would be lost.
fn with_server(text: &str, key: &str, entry: Option<&Value>) -> Result<String> {
    let bom = if text.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let crlf = text.contains("\r\n");
    let text = without_bom(text).replace("\r\n", "\n");
    let mut config: Members = if text.trim().is_empty() {
        Members::default()
    } else {
        serde_json::from_str(&text).context("it is not plain JSON")?
    };
    let indent = text
        .lines()
        .find(|l| l.trim_start().starts_with('"'))
        .map(|l| &l[..l.len() - l.trim_start().len()])
        .filter(|i| !i.is_empty())
        .unwrap_or("  ");
    let mut servers: Members = match config.position(key) {
        Some(i) => serde_json::from_str(config.0[i].1.get())
            .with_context(|| format!("its {key:?} is not an object"))?,
        None => Members::default(),
    };
    match entry {
        Some(entry) => {
            let mut object = Members::default();
            for (k, v) in entry.as_object().context("not an object")? {
                object.set(k, v.to_string())?;
            }
            servers.set(SERVER_NAME, object.text(indent, 3))?;
        }
        None => {
            let i = servers
                .position(SERVER_NAME)
                .with_context(|| format!("{SERVER_NAME} is not there"))?;
            servers.0.remove(i);
        }
    }
    config.set(key, servers.text(indent, 2))?;
    let mut out = config.text(indent, 1);
    if text.is_empty() || text.ends_with('\n') {
        out.push('\n');
    }
    if crlf {
        out = out.replace('\n', "\r\n");
    }
    Ok(format!("{bom}{out}"))
}

/// The command line that registers this program, with `args`, in `client`.
fn add_command(client: Client, program: &str, exe: &str, args: &[String]) -> Vec<String> {
    let mut command = vec![program.to_string()];
    command.extend(client.add_args().iter().map(|s| s.to_string()));
    command.push(exe.to_string());
    command.extend(args.iter().cloned());
    command
}

fn command_line(command: &[String]) -> String {
    let words: Vec<String> = command.iter().map(|a| shell_quote(a)).collect();
    words.join(" ")
}

/// A TOML basic string: JSON's escapes are TOML's.
fn toml_string(s: &str) -> String {
    json!(s).to_string()
}

/// `--print-config`: how to register this program, with `args`, in MCP clients.
pub fn print_config(args: &[String]) -> Result<String> {
    let exe = this_exe()?.to_string_lossy().into_owned();
    let entry = json!({"mcpServers": {SERVER_NAME: {"command": exe, "args": args}}});
    let toml_args: Vec<String> = args.iter().map(|a| toml_string(a)).collect();
    let this = |client: &str| {
        let mut command = vec![exe.clone(), "--register".into(), client.into()];
        command.extend(args.iter().cloned());
        command_line(&command)
    };
    let mut out = String::new();
    writeln!(
        out,
        "Claude Code (--scope user: in all your projects; local: only in the current folder):\n  \
         {}\n  or: {}\n",
        command_line(&add_command(Client::Claude, "claude", &exe, args)),
        this("claude")
    )?;
    writeln!(
        out,
        "Codex:\n  {}\n  or: {}\n  or in ~/.codex/config.toml:\n[mcp_servers.{SERVER_NAME}]\n\
         command = {}\nargs = [{}]\n",
        command_line(&add_command(Client::Codex, "codex", &exe, args)),
        this("codex"),
        toml_string(&exe),
        toml_args.join(", ")
    )?;
    writeln!(
        out,
        "Claude Desktop, as an extension:\n  {}\n",
        this("claude-desktop")
    )?;
    for client in ["vscode", "cursor", "lmstudio", "gemini"] {
        writeln!(
            out,
            "{}:\n  {}",
            Client::parse(client)?.name(),
            this(client)
        )?;
    }
    writeln!(
        out,
        "\nOther MCP clients, and Claude Desktop without the extension \
         (claude_desktop_config.json):\n{entry:#}"
    )?;
    if !args.iter().any(|a| a == "--allow-dir") {
        out.push_str(
            "\nWith --allow-dir <folder> (repeatable) the server only reads and writes files in \
             the folders given: add it to --print-config.\n",
        );
    }
    Ok(out)
}

/// Where the command line program `name` is: in the PATH, or where its installers put it.
fn find_program(name: &str) -> Option<PathBuf> {
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.to_ascii_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    // The native installer of Claude Code, and npm, when their folders are not in the PATH
    // of this process.
    if let Some(home) = home() {
        dirs.push(home.join(".local").join("bin"));
        if !cfg!(windows) {
            dirs.push(home.join(".npm-global").join("bin"));
        }
    }
    if cfg!(windows) {
        dirs.extend(folder("APPDATA").map(|d| d.join("npm")));
        // The Codex application has its command line program in a folder for each version, and
        // may leave those of older ones: the newest first.
        if name == "codex"
            && let Some(local) = folder("LOCALAPPDATA")
            && let Ok(versions) = std::fs::read_dir(local.join("OpenAI").join("Codex").join("bin"))
        {
            let mut versions: Vec<_> = versions
                .flatten()
                .filter_map(|d| {
                    let written = d
                        .path()
                        .join("codex.exe")
                        .metadata()
                        .ok()?
                        .modified()
                        .ok()?;
                    Some((written, d.path()))
                })
                .collect();
            versions.sort();
            dirs.extend(versions.into_iter().rev().map(|(_, dir)| dir));
        }
    }
    dirs.iter()
        .flat_map(|d| exts.iter().map(move |e| d.join(format!("{name}{e}"))))
        .find(|p| p.is_file())
}

/// Where Claude Desktop is.
fn find_claude_desktop() -> Option<PathBuf> {
    let mut places = Vec::new();
    if cfg!(windows) {
        if let Some(local) = folder("LOCALAPPDATA") {
            // The alias of its package, and the program of its older installer.
            places.push(local.join(r"Microsoft\WindowsApps\claude-desktop.exe"));
            places.push(local.join(r"AnthropicClaude\claude.exe"));
        }
    } else if cfg!(target_os = "macos") {
        places.push("/Applications/Claude.app".into());
        places.extend(home().map(|h| h.join("Applications/Claude.app")));
    }
    // An alias is a link that only the system can follow.
    places.into_iter().find(|p| p.symlink_metadata().is_ok())
}

/// Opens `file` in the application `program`, which goes on after this program.
fn open_in(program: &Path, file: &Path) -> Result<()> {
    let mut command = if cfg!(target_os = "macos") {
        let mut open = Command::new("open");
        open.arg("-a").arg(program);
        open
    } else {
        Command::new(program)
    };
    command
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    keep_streams();
    command.spawn()?;
    Ok(())
}

/// Keeps the standard streams of this program from the programs it starts. An application that
/// got them would hold them open while it runs, and whoever reads the output of this program, an
/// AI agent for instance, would wait until then.
#[cfg(windows)]
fn keep_streams() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: only changes a flag of a handle of this process; it fails on none.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

/// Runs `program` with `args`; whether it succeeded, and its output.
fn run_client(program: &Path, args: &[impl AsRef<std::ffi::OsStr>]) -> Result<(bool, String)> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot run {}", program.display()))?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((out.status.success(), text))
}

/// `arg` as written in a shell: quoted when it has spaces or other special characters.
fn shell_quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:\\=+,@".contains(c));
    if plain {
        arg.to_string()
    } else if cfg!(windows) {
        // PowerShell and cmd; a Windows path cannot hold a double quote.
        format!("\"{arg}\"")
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> Value {
        json!({"command": "C:\\ScanTailor\\scantailor-mcp.exe", "args": []})
    }

    /// What the user has in the file stays as it is written: the order, the numbers, the
    /// indentation, the line endings.
    #[test]
    fn a_configuration_keeps_the_rest() {
        let before = "{\r\n\t\"zeta\": 1.50,\r\n\t\"servers\": {\r\n\t\t\"other\": {\r\n\t\t\t\
                      \"command\": \"x\"\r\n\t\t}\r\n\t},\r\n\t\"inputs\": []\r\n}";
        let after = with_server(before, "servers", Some(&entry())).unwrap();
        let expected = "{\r\n\t\"zeta\": 1.50,\r\n\t\"servers\": {\r\n\t\t\"other\": {\r\n\t\t\t\
                        \"command\": \"x\"\r\n\t\t},\r\n\t\t\"scantailor\": {\r\n\t\t\t\
                        \"args\": [],\r\n\t\t\t\
                        \"command\": \"C:\\\\ScanTailor\\\\scantailor-mcp.exe\"\r\n\t\t}\r\n\t},\
                        \r\n\t\"inputs\": []\r\n}";
        assert_eq!(after, expected);
        // Once more, it is replaced; taken out, the file is as before.
        assert_eq!(
            with_server(&after, "servers", Some(&entry())).unwrap(),
            expected
        );
        assert_eq!(with_server(&after, "servers", None).unwrap(), before);
        assert!(with_server(before, "servers", None).is_err());
    }

    #[test]
    fn a_configuration_without_servers() {
        for before in ["", "\n", "{}", "\u{feff}{ }\n", "{\"mcpServers\": {}}"] {
            let after = with_server(before, "mcpServers", Some(&entry())).unwrap();
            assert_eq!(
                after.starts_with('\u{feff}'),
                before.starts_with('\u{feff}')
            );
            let config: Value = serde_json::from_str(without_bom(&after)).unwrap();
            assert_eq!(config, json!({"mcpServers": {SERVER_NAME: entry()}}));
        }
    }

    /// A file this program would damage is left alone.
    #[test]
    fn a_configuration_that_is_not_json() {
        for text in [
            "{\n  // my servers\n  \"mcpServers\": {}\n}",
            "{\"mcpServers\": {},}",
            "{\"mcpServers\": []}",
            "[]",
        ] {
            assert!(
                with_server(text, "mcpServers", Some(&entry())).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn programs_that_clients_tell() {
        let exe = if cfg!(windows) {
            r"C:\Program Files\ScanTailor Rust\scantailor-mcp.exe"
        } else {
            "/opt/ScanTailor Rust/scantailor-mcp"
        };
        let told = format!("scantailor:\n  Command: {exe}\n  Args: --allow-dir D:/scans");
        assert!(names_program(&told, exe));
        assert!(names_program(&json!({"command": exe}).to_string(), exe));
        assert!(!names_program("Command: other/scantailor-mcp", exe));
    }
}

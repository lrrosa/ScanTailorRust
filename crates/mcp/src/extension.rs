//! Writes the extension of Claude Desktop (an MCP bundle, .mcpb) with this program as its server:
//! the one of the releases, which packaging/mcpb/stage.sh lays out from the same files. So an
//! installation needs no second copy of the server for it.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::installed;

const MANIFEST: &str = include_str!("../../../packaging/mcpb/manifest.json");
const ICON: &[u8] = include_bytes!("../../../packaging/icons/png/scantailor-rust-512.png");
const LICENSE: &[u8] = include_bytes!("../../../LICENSE");
const NOTICE: &[u8] = include_bytes!("../../../NOTICE-ScanTailor.txt");

const PLATFORM: &str = if cfg!(windows) {
    "win32"
} else if cfg!(target_os = "macos") {
    "darwin"
} else {
    "linux"
};

/// Writes the extension to `path`, with the program `exe` started with `args`. The folders of
/// `--allow-dir` are those it proposes: the user chooses them in Claude Desktop.
pub fn write(path: &Path, exe: &Path, args: &[String]) -> Result<()> {
    let written = File::create(path)
        .map_err(anyhow::Error::from)
        .and_then(|file| pack(file, exe, &manifest(args)?));
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.with_context(|| format!("cannot write {}", path.display()))
}

fn pack(file: File, exe: &Path, manifest: &Value) -> Result<()> {
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    for (name, data) in [
        ("manifest.json", format!("{manifest:#}\n").as_bytes()),
        ("icon.png", ICON),
        ("LICENSE.txt", LICENSE),
        ("NOTICE-ScanTailor.txt", NOTICE),
    ] {
        zip.start_file(name, options.unix_permissions(0o644))?;
        zip.write_all(data)?;
    }
    let server = format!("server/scantailor-mcp{}", std::env::consts::EXE_SUFFIX);
    zip.start_file(server, options.unix_permissions(0o755))?;
    let mut program = File::open(exe).with_context(|| format!("cannot read {}", exe.display()))?;
    io::copy(&mut program, &mut zip)?;
    zip.finish()?.sync_all()?;
    Ok(())
}

/// The manifest, for this program with `args`, options that each have a value.
fn manifest(args: &[String]) -> Result<Value> {
    let text = MANIFEST
        .replace("@VERSION@", env!("CARGO_PKG_VERSION"))
        .replace("@EXE@", std::env::consts::EXE_SUFFIX)
        .replace("@PLATFORM@", PLATFORM);
    let mut manifest: Value = serde_json::from_str(&text)?;
    let mut folders = Vec::new();
    let mut others = Vec::new();
    let mut args = args.iter().filter(|a| *a != installed::OPTION);
    while let Some(option) = args.next() {
        let value = args.next().context("an option without a value")?;
        if option == "--allow-dir" {
            folders.push(value);
        } else {
            others.extend([json!(option), json!(value)]);
        }
    }
    if !folders.is_empty() {
        manifest["user_config"]["allowed_directories"]["default"] = json!(folders);
    }
    // Before --allow-dir, which takes all the folders that follow it.
    let server_args = manifest["server"]["mcp_config"]["args"]
        .as_array_mut()
        .context("the manifest has no arguments")?;
    server_args.splice(1..1, others);
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_go_in_the_manifest() {
        let folders = "${user_config.allowed_directories}";
        let plain = manifest(&[]).unwrap();
        assert_eq!(plain["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(plain["compatibility"]["platforms"], json!([PLATFORM]));
        assert_eq!(
            plain["server"]["mcp_config"]["args"],
            json!([installed::OPTION, "--allow-dir", folders])
        );
        let choice = &plain["user_config"]["allowed_directories"];
        assert!(choice.get("default").is_none());

        let args = [
            "--allow-dir",
            "D:\\scans",
            "--accel",
            "cpu",
            "--allow-dir",
            "E:\\b",
        ];
        let given = manifest(&args.map(String::from)).unwrap();
        assert_eq!(
            given["server"]["mcp_config"]["args"],
            json!([installed::OPTION, "--accel", "cpu", "--allow-dir", folders])
        );
        assert_eq!(
            given["user_config"]["allowed_directories"]["default"],
            json!(["D:\\scans", "E:\\b"])
        );
    }
}

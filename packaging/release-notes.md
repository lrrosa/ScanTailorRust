This version makes it easier to use ScanTailor Rust from an AI: the Windows installer sets up the AI applications it finds on the computer, and a guide for the AI comes with the programs. The processing of the pages is the same as in 0.3.2.

## What's new in 0.3.3

- **AI applications in the Windows installer**: it looks for Claude Desktop, Claude Code, Codex, VS Code (GitHub Copilot), Cursor, LM Studio and Gemini CLI, and offers those it finds. The Codex application is found too, not only its command line. Uninstalling takes the server out of them again.
- **Claude Desktop**: the extension no longer needs a download of its own. Choose *Claude Desktop* in the installer: at the end Claude opens with the extension, and you accept it and choose the folders it may use. Then turn it on in *Settings > Extensions > ScanTailor Rust*: Claude leaves it off until you do.
- **On every system**: `scantailor-mcp --register <application>` does the same at any time, with `claude`, `claude-desktop` (Windows and macOS), `codex`, `vscode`, `cursor`, `lmstudio` or `gemini`. With `--allow-dir <folder>` the server only uses the folders you give.
- **A guide for the AI**: `AI-GUIDE.md`, in the folder of the programs, tells an AI agent how to connect and how to process a book. Give it that file when it does not know ScanTailor Rust yet.
- **Your options are kept**: the installer replaced the registration of the server in Claude Code and Codex at each update, and the folders you had allowed were lost. It now leaves a registration of the same program as it is.

### If you already have ScanTailor Rust

An update made by the application (*Update Now*) does not ask about the AI applications. To set one up, run the installer of this version yourself, over the one you have, or use `scantailor-mcp --register`. The tools appear in the next session of the AI application.

If you have the Claude Desktop extension of 0.3.2, there is nothing to do: it follows the application.

## Downloads

| File | |
|---|---|
| `ScanTailorRust-@VERSION@-windows-x64-setup.exe` | **Windows 10 and 11**: installer, for all users or for the current user only. It adds ScanTailor Rust to the Start menu, can add the command-line programs to the `PATH`, and can set up the AI applications it finds (Claude Desktop, Claude Code, Codex, VS Code, Cursor, LM Studio, Gemini CLI) to use it |
| `ScanTailorRust-@VERSION@-windows-x64.zip` | Windows, portable: unzip anywhere and run `scantailor-gui.exe` |
| `ScanTailorRust-@VERSION@-macos-universal.dmg` | **macOS 11 or newer**, Apple silicon and Intel: drag *ScanTailor Rust* to *Applications* |
| `ScanTailorRust-@VERSION@-macos-universal.tar.gz` | macOS, the three programs without the application |
| `ScanTailorRust-@VERSION@-linux-x86_64.tar.gz` | **Linux** x86-64 with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 or later) |
| `ScanTailorRust-@VERSION@-windows-x64.mcpb`, `ScanTailorRust-@VERSION@-macos-universal.mcpb` | The MCP server alone, as a **Claude Desktop** extension, for those who do not install ScanTailor Rust: install the file in *Settings > Extensions*, choose the folders it may use and turn it on |
| `SHA256SUMS.txt` | SHA-256 checksums of the files |

Each download but the `.mcpb` files has the desktop application (`scantailor-gui`), the batch processor (`scantailor-cli`) and the MCP server (`scantailor-mcp`). In the macOS application the last two are in `ScanTailor Rust.app/Contents/MacOS/`. On every system, `scantailor-mcp --register <application>` sets up an AI application, and `AI-GUIDE.md` tells an AI agent how to connect and how to process a book.

The programs are not signed with a certificate, so the system warns before their first start:

- **Windows**: "Windows protected your PC": click *More info*, then *Run anyway*.
- **macOS**: "Apple could not verify...": click *Done*, open *System Settings > Privacy & Security* and click *Open Anyway* next to ScanTailor Rust. Or, in the Terminal: `xattr -dr com.apple.quarantine "/Applications/ScanTailor Rust.app"`.

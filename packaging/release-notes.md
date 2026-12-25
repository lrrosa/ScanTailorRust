This version is for those who use ScanTailor Rust from Claude or another MCP client: the server takes next to no memory while nobody uses it, and the Claude Desktop extension follows the application. The application and the command line work as in 0.3.1.

## What's new in 0.3.2

- **Memory of the MCP server**: Claude starts a server with every session and leaves it running, used or not. Each one opened the graphics card at its start, and held about 220 MB of memory and 150 MB of the card. It now opens the card when a tool needs it; after two minutes without a call it closes it and drops the last image it read. A server that was never used takes about 2 MB, and one that was used about 80 MB (on Windows, with a GeForce GTX 1650). The project stays open, and the next call that needs the card takes about half a second longer.
- **Updates of the Claude Desktop extension**: Claude Desktop does not update this extension. When the ScanTailor Rust installed on the computer is newer, the extension now runs the server that came with it, so updating the application is enough. In all other cases it runs its own, as before.

### After updating

- Servers that are running stay as they are until their session ends: start Claude again to have the new one.
- If you use the **Claude Desktop extension**, install the `.mcpb` of this version once more: the extensions of 0.3.1 and earlier do not follow the application. From then on this one does, when the application was installed with the Windows installer or is in an *Applications* folder of macOS. Claude Desktop goes on showing the version of the extension; the one that runs is in `server_info`.

## Downloads

| File | |
|---|---|
| `ScanTailorRust-@VERSION@-windows-x64-setup.exe` | **Windows 10 and 11**: installer, for all users or for the current user only. It adds ScanTailor Rust to the Start menu and can add the command-line programs to the `PATH` |
| `ScanTailorRust-@VERSION@-windows-x64.zip` | Windows, portable: unzip anywhere and run `scantailor-gui.exe` |
| `ScanTailorRust-@VERSION@-macos-universal.dmg` | **macOS 11 or newer**, Apple silicon and Intel: drag *ScanTailor Rust* to *Applications* |
| `ScanTailorRust-@VERSION@-macos-universal.tar.gz` | macOS, the three programs without the application |
| `ScanTailorRust-@VERSION@-linux-x86_64.tar.gz` | **Linux** x86-64 with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 or later) |
| `ScanTailorRust-@VERSION@-windows-x64.mcpb`, `ScanTailorRust-@VERSION@-macos-universal.mcpb` | The MCP server alone, as a **Claude Desktop** extension: open the file with Claude Desktop and choose the folders it may use |
| `SHA256SUMS.txt` | SHA-256 checksums of the files |

Each download but the `.mcpb` files has the desktop application (`scantailor-gui`), the batch processor (`scantailor-cli`) and the MCP server (`scantailor-mcp`). In the macOS application the last two are in `ScanTailor Rust.app/Contents/MacOS/`.

The programs are not signed with a certificate, so the system warns before their first start:

- **Windows**: "Windows protected your PC": click *More info*, then *Run anyway*.
- **macOS**: "Apple could not verify...": click *Done*, open *System Settings > Privacy & Security* and click *Open Anyway* next to ScanTailor Rust. Or, in the Terminal: `xattr -dr com.apple.quarantine "/Applications/ScanTailor Rust.app"`.

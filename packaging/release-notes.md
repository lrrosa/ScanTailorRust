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

Each download but the `.mcpb` files has the desktop application (`scantailor-gui`), the batch
processor (`scantailor-cli`) and the MCP server (`scantailor-mcp`). In the macOS application the last two
are in `ScanTailor Rust.app/Contents/MacOS/`.

The programs are not signed with a certificate, so the system warns before their first start:

- **Windows**: "Windows protected your PC": click *More info*, then *Run anyway*.
- **macOS**: "Apple could not verify...": click *Done*, open *System Settings > Privacy &
  Security* and click *Open Anyway* next to ScanTailor Rust. Or, in the Terminal:
  `xattr -dr com.apple.quarantine "/Applications/ScanTailor Rust.app"`.

This version came out of a whole manual of 498 pages processed by an AI. Spiral holes, chapter tabs and blank pages are recognized better, a page can have OCR settings of its own, and long books no longer stop halfway in Claude and other AI applications.

## What's new in 0.4.0

In the application, the command line and the MCP server:

- **Spiral holes**: on a light background a scan shows only the pale shadows of the slots of a spiral, and they were taken for content. They are now left out, so the pages of such a book line up again. In that manual, the pages whose content box reached the holes went from 125 to 13, most of them because their text goes that far.
- **Chapter tabs**: a black tab with a white number at the edge of the paper is now part of the page, instead of being cut off as a shadow.
- **Blank pages**: pages with only holes or specks are recognized as blank, and are no longer turned or split in two.
- **Skew**: handwriting or a few marks no longer turn a page. The larger the skew found, the surer it has to be.
- **OCR languages of a page**: a cover in Portuguese and a text in English can each be read in their own language.
- **Areas that OCR does not read**: mark logos and handwriting that give nonsense words. The page still shows them; they are only left out of the text of the PDF.
- **PDF**: the exported file has its creation date.

In the application:

- The two OCR settings are in the *Output* stage: the languages in the options of the page, the areas drawn on the page like the fill zones.
- *Fix Orientation* marks the images that may be upside down but have too little text to be turned.
- The kind of area to draw stays chosen from page to page.

For AI applications (MCP server):

- **Long books**: `analyze`, `process` and `export_pdf` go on in the background and answer within 45 seconds, before the application gives up on them. The new tool `job_status` waits for the rest, tells how far the work is, or stops it.
- **Nothing is lost**: while the pages are written, the project is saved every 15 seconds. If the server is closed in the middle, the AI opens that file and writes only the pages that are left.
- **Many corrections at once**: `set_pages` also takes its list from a JSON file.
- **Smaller answers**: long books are summed up, and large images are reduced before they are sent.
- **Previews**: thin strokes in a reduced preview of the output show as they will be written.

### After updating

- The recognition of holes, tabs, blank pages and skew applies to pages analyzed with this version.
- A project that uses the OCR settings of a page does not open in earlier versions. The others still do.
- AI applications that are open keep the old server until their session ends: start them again. The Claude Desktop extension of 0.3.2 or later follows the application.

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

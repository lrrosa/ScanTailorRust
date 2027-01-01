This version came out of a service manual processed by an AI: 50 loose photocopied sheets, with printed frames, punched holes and circuit diagrams. The pages need far fewer corrections by hand, pale photocopies come out whole, and a searchable PDF no longer fills up with words read in the drawings.

## What's new in 0.4.1

In the application, the command line and the MCP server:

- **Printed frames**: a frame printed around the page, as in service manuals and forms, is now its content box. Punched holes, the shadows of a spiral and the dirt outside it are left out. In that manual all 40 framed pages had to be corrected before; now 37 have the box that was set by hand, within 3.5 mm.
- **Loose sheets**: dirt along the edge of the paper is no longer taken for a piece of the next page, and the margin is not cut off with it.
- **Light prints**: pages whose letters break because the copy is pale are recognized. With *Thicker on light prints* in the *Output* stage, or `--threshold-auto`, each of them gets the threshold that keeps its letters whole.
- **Skew of diagrams**: where the lettering leaves the angle open, as in circuit diagrams, the long vertical lines settle it.
- **Blank pages**: those with only punched holes, staples or the marks of a spiral along the edges are recognized as blank.
- **Fewer false warnings**: an upright page is no longer said to be maybe upside down because of labels in its drawing, and around a content box set by hand only text is reported, not holes and specks.

Searchable PDFs:

- **Drawings left out**: OCR can skip the drawings and pictures of the pages, where it reads words that are not there. *Leave out the drawings* in the *Output* stage, or `--pdf-ocr-skip-drawings`.
- **Least confidence**: leaves out the lines of text that Tesseract is not sure of. The pages are not read again for it. With these two, 300 of the 7,900 false words in the drawings of that manual are left, and 97% of the good words of its text stay.
- **Text on its side**: say how the text of a page runs, or of an area such as a circuit diagram, and OCR reads it. A search finds the words in their place. Titles and larger labels are read; most of the small lettering of a diagram is beyond Tesseract.
- **Title, author and language** of the book in the PDF.

In the application:

- A page can have its own despeckling, next to its thickness.
- The areas of a page with dewarping are shown and kept where you draw them. Before, an area drawn over a stain could miss it in the written page.

For AI applications (MCP server):

- **`find_specks`**: lists the marks that stand alone on the written pages, each with a picture of what is around it, for the AI to erase those that are dirt. Those that may be ink, such as a comma, a dash or the dots of a program listing, are only counted. It erases nothing by itself.
- **Areas by what was seen**: `preview_sheet` tells where each page is in the picture and its resolution, and areas can be given as fractions of the page in `preview_sheet` or `preview_page`, with dewarping too.
- **Pencil notes and faint stamps**: an area of a page can have a threshold and a despeckling of its own (`bw_zones`).
- `job_status` also tells the result of a work that ended in its own call.

### After updating

- Frames, cuts, skew, blank pages and light prints are found when a page is analyzed: analyze an older project again to have them.
- A project that uses one of the new settings (light prints, the despeckling of a page or an area, text on its side, drawings left out, least confidence, or the title, author and language of the PDF) does not open in earlier versions. The others still do.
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

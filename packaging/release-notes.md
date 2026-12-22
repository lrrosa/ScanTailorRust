This version corrects errors, some of which could cut off part of a page or replace a scan. Update if you process magazines, or write the pages in the folder of the scans.

## What's new in 0.3.1

- **Split pages**: the outer column of a magazine page, or part of a photograph or of a title, could be cut off as a piece of the next page. A strip is now cut off only when it looks like one: of 358 scans of single pages that 0.3.0 cut, 324 are cut at the same place and 34 stay whole.
- **Scans are not replaced**: an output page, the exported PDF or a project could be written over a scan of the same name in the same folder. Nothing is written over an input file any more.
- **Every page has a file of its own**: `a/scan.png`, `b/scan.png` and `b/scan_1.png` gave two files for three pages.
- **Damaged files**: a damaged image or PDF could end the program, or keep it busy without writing anything. It now costs its own pages only, and the message says why.
- **Graphics card**: the program ended when the card had no memory left. The processor now takes over.
- **TIFF**: files with a color palette, fax Group 3 or Huffman, LZMA, or gray of 2 or 4 bits are read, and a thumbnail is not taken for the page.
- **Transparent images and cropped PDF pages**: transparency is put on white paper instead of black, and a page cropped in a PDF editor is read as it was cropped.
- **Output files**: a file that cannot be written leaves no `.part` behind, and the pages stay up to date when the folder of the project moves.
- **Application**: opening a panel no longer changes settings outside its limits. *Apply to all images* keeps the rotation just given, *Thickness* works on mixed pages, and margins that differ change one by one. The application no longer ends when a page is zoomed too far.
- **Settings**: margins go from 0 to 1000 mm, and extreme threshold settings no longer hang or end the program. A project file with impossible page settings is refused, naming the page; a damaged analysis in it is made again.
- **Blur**: it is now exact with large windows too, so dewarped pages and pages in Robust, Grain or GrainEM may differ a little from those of 0.3.0.

### Projects you already have

They keep the splits that the earlier version found. To find them again, and write only the pages that change:

- in the application, in *Split Pages*, set *Find the cut* to *At lines* and back to *In the whitespace*, then use *Tools > Write Changed Pages*;
- or in the command line:

  ```sh
  scantailor-cli --project=book.json --start-filter=2 --only-changed --output-project=book.json
  ```

Splits set by hand stay as they are. If the left edge of a page changes, look again at the content box and the zones set by hand on it: they are measured from that edge.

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

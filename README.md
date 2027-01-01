# ScanTailor Universal — Rust port

A Rust port of [ScanTailor Universal](https://github.com/trufanov-nok/scantailor-universal), the
post-processing tool for scanned book pages: it splits two-page spreads, deskews, finds the
content, adds margins and writes clean black-and-white or color pages. This port has:

- **`scantailor-gui`**, the desktop application, with the six stages of ScanTailor, editing in
  the page view and the analysis running in the background;
- **`scantailor-cli`**, a batch processor with the upstream command-line options;
- **`scantailor-mcp`**, an [MCP](https://modelcontextprotocol.io) server, so that AI agents
  can run, inspect (with image previews) and correct the processing;
- **GPU acceleration** with [wgpu](https://wgpu.rs) compute shaders (Vulkan, DirectX 12,
  Metal), with a CPU fallback for every operation.

Status: the processing core, the CLI and the MCP server work; the GUI is a first version.

## Download

The [releases](https://github.com/lrrosa/ScanTailorRust/releases) have the three programs,
ready to run:

| Download | |
|---|---|
| `…-windows-x64-setup.exe` | Windows 10 and 11: installer, for all users or for the current user only. It adds ScanTailor Rust to the Start menu, can add `scantailor-cli` and `scantailor-mcp` to the `PATH`, and can set up the AI applications it finds on the computer (Claude Desktop, Claude Code, Codex, VS Code, Cursor, LM Studio, Gemini CLI) to use it: see [MCP server](#mcp-server) |
| `…-windows-x64.zip` | Windows, portable |
| `…-macos-universal.dmg` | macOS 11 or newer, Apple silicon and Intel: the application, with `scantailor-cli` and `scantailor-mcp` in `ScanTailor Rust.app/Contents/MacOS/` |
| `…-macos-universal.tar.gz` | macOS, the programs without the application |
| `…-linux-x86_64.tar.gz` | Linux x86-64 with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36 or later) |
| `…-windows-x64.mcpb`, `…-macos-universal.mcpb` | The MCP server alone, as an extension of Claude Desktop: see [Claude Desktop](#claude-desktop) |

They are not signed with a certificate, so the system warns before the first start. On Windows,
"Windows protected your PC": More info, then Run anyway. On macOS, "Apple could not verify...":
System Settings > Privacy & Security, Open Anyway; or `xattr -dr com.apple.quarantine
"/Applications/ScanTailor Rust.app"` in the Terminal.

From then on, the application offers the new versions and installs them itself: see
[Updates](#updates).

The programs read the scans as images (TIFF, PNG, JPEG, BMP, ...), multi-page TIFFs, PDF files
and comic book archives (cbz, cbr, cb7), every page of which is an image: nothing else needs
installing to read PDF files or archives (see [PDF and multi-page TIFF
input](#pdf-and-multi-page-tiff-input) and [Comic book archives](#comic-book-archives)). To make
the exported PDF searchable, [Tesseract](#searchable-pdfs-ocr) must be installed.

## Crates

| Crate | Contents |
|---|---|
| `crates/imageproc` | Image primitives ported from upstream's `imageproc/`: binary and gray images, morphology, seed fill, connected components, the threshold methods (upstream's nine, and 16 from scantailor-experimental with its Gaussian blur), despeckling (upstream's, and ScanTailor OCR's), the output filters of scantailor-experimental, dewarping (the text line tracer, the distortion model and the raster dewarper of ScanTailor's `dewarping/`), the picture detection of the mixed mode, skew finder, polynomial background surfaces |
| `crates/gpu` | wgpu compute shaders: affine warps (gray and RGB), illumination normalization, local thresholds (Sauvola, Wolf, Bradley) |
| `crates/core` | The pipeline stages, the project model (JSON), image I/O with resolution, the CPU/GPU dispatcher, previews |
| `crates/gui` | The `scantailor-gui` binary ([egui](https://github.com/emilk/egui)) |
| `crates/cli` | The `scantailor-cli` binary |
| `crates/mcp` | The `scantailor-mcp` binary |

## Pipeline

The stages are the ones of ScanTailor:

1. **Fix orientation**: rotation by quarter turns. The orientation of each image is found in
   its text (an addition; upstream has none): the direction of the lines from the nearest
   neighbor of every letter, and which way is up from the ascenders, more frequent than the
   descenders in Latin scripts. An image whose text does not tell (little text, pictures, other
   scripts) gets the orientation of the settings. Turning a page upside down needs much stronger
   evidence than turning one lying on its side.
2. **Split pages**: one page, one page with an offcut, or two pages, detected from the
   whitespace (`PageLayoutEstimator::cutAtWhitespace`), or set by hand. A spread is cut at its
   fold where the scan shows one (see [The fold of a spread](#the-fold-of-a-spread)). A strip
   along a side is cut off as an offcut when it looks like a piece of the next page, not like a
   column of this one or the dirt at the edge of the paper (see [Offcuts](#offcuts)). A page
   scanned on a dark background (an open lid), which often makes the image wider than tall, is cut
   at the edges of the paper instead of being split in two (what is printed dark along an edge,
   such as a photograph, a gray column or the side of a dark cover, is not taken for that
   background).
3. **Deskew**: projection-based skew detection (`SkewFinder`), or a manual angle. Where the rows
   of a page leave its angle open, as those of a circuit diagram, its long vertical lines settle
   it. A detected angle is not applied to a page without content.
4. **Select content**: detection of the content box (`ContentBoxFinder`: shadows and specks
   removed, blocks of content between the largest white rectangles, and the blocks along the
   sides that lie closer to the garbage, such as the texture of the paper edge, than to the text
   trimmed off), a manual box, the whole page, or a page marked blank; optionally with some
   millimeters of padding around every box. Where a frame is printed around the page, it is the
   box (see [Printed frames](#printed-frames)). The paper is found where dark borders (the scanner
   background) surround it (`PageFinder`). A row of punched holes along an edge (a spiral, comb
   or ring binding) is left out of the content: dark dots over a dark background, or only the
   shadows at the ends of the slots over a light one. The index tab of a chapter, a black block
   with a white number at the edge of the paper, is kept.
5. **Margins**: margins in millimeters around the content, alignment, and pages sized alike
   (`--match-layout`), which a page of another size can be left out of. Besides top, center,
   bottom, left and right, the content can keep its position on the paper (`original`): the
   extra space goes on each side in the proportion of the paper there; or go to the side of the
   paper it is near, if the paper on the other side is more than three times as large, else to
   the center (`auto`, ScanTailor Advanced's `HAUTO` and `VAUTO`). With `--auto-margins` (Margins
   from the paper in the GUI, `page_layout.auto_margins` in the MCP server) the margins of a page
   are the paper around its content, as Advanced's automatic margins: the page becomes the paper
   where the scan shows its edges (a page of 6 × 9 in on a scanner bed of 8.5 × 11 in comes out
   6 × 9 in), the whole scan elsewhere.
6. **Output**: black and white (25 [threshold methods](#threshold-methods): Otsu, Mean,
   BMTiled, Niblack, Gatos, Sauvola, Wolf, Window, Bradley, NICK, Grad, Singh, Fox, LAAB, LCaM,
   WAN, OBBPM, EdgePlus, BlurDiv, EdgeDiv, EdgeAdapt, Robust, Grain, GrainEM, MultiScale;
   an adjustment of the threshold found for each page, for [light prints](#light-prints);
   [despeckling](#despeckling)), color/grayscale (white margins, illumination normalization, which also
   turns cream or yellowed paper white, and leaves dark pages such as covers alone) or
   [mixed](#mixed-pages-and-picture-zones) (the text in black and white, the pictures found on
   the page in color or gray, picture zones adding or taking away some), written as
   TIFF (LZW, Deflate, PackBits, uncompressed, or CCITT Group 4 for black-and-white pages;
   bilevel pages as 1 bit) or PNG, with the resolution recorded. Areas of a page can be filled
   with white or another color (stains, punch holes, stamps), or have a threshold and a
   despeckling of their own (pencil notes, faint stamps). The automatic color mode
   (`auto`) chooses the mode of each page from its colors when it is written: black and white
   for text, mixed for text with pictures, color/grayscale for the rest, written in gray when
   the page has no color (see [Automatic color mode](#automatic-color-mode)). Before all that,
   the page can go through the [filters](#output-filters) of scantailor-experimental (denoising,
   sharpening, halftone screens, uneven paper), and be [dewarped](#dewarping): lines of text
   curved near the spine of a book straightened, or the trapezoid of a page photographed at an
   angle made a rectangle.

The written pages can then be put in one PDF, in the order of the book (`--pdf` in the CLI,
`export_pdf` in the MCP server, File > Export PDF in the GUI). Each page is an image the size of
its file at its resolution: black-and-white pages as lossless JBIG2 (`JBIG2Decode`, by default)
or CCITT Group 4 (`CCITTFaxDecode`), color and grayscale pages as JPEG (`DCTDecode`, quality 85
by default) or lossless Flate. Nothing is rendered again: a G4 TIFF goes into a G4 PDF as it is,
other files are decoded and encoded once, and the file is written page by page. Pages without an output file are left out, with a
warning; pages written before their last changes are included, with a warning. The PDF has the
date and time it was made (`CreationDate`). The text of the
pages can be read by Tesseract and put in the PDF, invisible over the images, so that it can be
searched and copied: see [Searchable PDFs (OCR)](#searchable-pdfs-ocr).

With `--tiff-compression=g4`, a black-and-white page at 600 DPI takes about 40% of its LZW size:
67 to 91 KB instead of 150 to 226 KB on six pages of a typeset book (2420 x 4240 pixels). The
files open in libtiff (and so in most programs) with the same pixels. Color and grayscale pages,
which G4 cannot hold, are written with LZW.

Only the pages whose settings, analysis, layout or input changed since they were last written
need to be written again: `--only-changed` in the CLI, `only_changed` in the MCP `process`
tool, Tools > Write Changed Pages in the GUI. What each output file was made from is recorded
in the project.

### Threshold methods

Nine methods come from ScanTailor Universal and 16 from
[scantailor-experimental](https://github.com/ImageProcessing-ElectronicPublications/scantailor-experimental)
(`imageproc/Binarize.cpp`). The method is chosen with `--threshold-method` (CLI) or
`output.threshold.method` (projects, MCP). All of them take the adjustment (`--threshold`:
negative = thinner strokes, positive = thicker); the local ones also take a window in pixels
of the output image (`--threshold-window-size`) and a coefficient (`--threshold-coef`). These
two are shared by all methods and default to 200 and 0.3, which suit Universal's methods, so
set them when you switch to one of the others:

| Method | From | Window | Coef | |
|---|---|---:|---:|---|
| `otsu` | Universal | | | Global: Otsu's threshold of the content (the default) |
| `mean` | experimental | | | Global: distance from the dominant gray level |
| `bmtiled` | experimental | 101 | 0.75 | Bimodal thresholds of tiles, interpolated and mixed with the global one |
| `niblack` | experimental | 201 | 0.2 | `mean - k * (deviation - adjustment)`: needs a negative adjustment on noisy paper |
| `gatos` | experimental | 201 | 0.2 | Gatos et al.: Wiener filter, Niblack, background estimate under the strokes |
| `sauvola` | Universal | 200 | 0.3 | |
| `wolf` | Universal | 200 | 0.3 | |
| `window` | Universal | 200 | 0.3 | |
| `bradley` | Universal | 200 | 0.3 | |
| `nick` | experimental | 201 | 0.1 | N.I.C.K.: Niblack with the squared mean added under the root |
| `grad` | Universal | 200 | 0.3 | |
| `singh` | experimental | 201 | 0.3 | Mean and the pixel's difference from it |
| `fox` | experimental | 201 | 0.3 | Wolf with Singh's contrast term |
| `laab` | experimental | 51 | 0.1 | Local adaptive automatic binarization; for light paper |
| `lcam` | experimental | 11 | 0.75 | Local contrast and mean |
| `wan` | experimental | 201 | 0.3 | Sauvola over the average of the local mean and maximum |
| `obbpm` | experimental | 201 | 0.1 | Overlay-modified BBPM |
| `edgeplus` | Universal | 200 | 0.3 | |
| `blurdiv` | Universal | 200 | 0.3 | |
| `edgediv` | Universal | 200 | 0.3 | |
| `edgeadapt` | experimental | 11 | 0.75 | EdgeDiv with the EdgePlus part set from the image's contrast |
| `robust` | experimental | 41 | 0.2 | "OFF center-surround" filter, then a bimodal threshold |
| `grain` | experimental | 31 | 0.75 | High-pass "grain extract" filter, then a bimodal threshold |
| `grainem` | experimental | 11 | 0.75 | Grain, then a denoiser of flat areas |
| `multiscale` | experimental | 41 | 0.2 | Mid-ranges of blocks from half the page down to the window size |

The suggested values are the defaults of the fork, whose radius `r` is a window of `2r + 1`
pixels. Not ported from the fork: its "Otsu", a bimodal threshold close to Universal's Otsu
(it ends Robust, Grain and GrainEM here), Dots8 (ordered dithering, for halftone pictures
rather than text), Engraving (an artistic line effect) and the bounds below and above which
pixels are always black or white (off by default there).

## Building

Requires Rust 1.95 or newer for the GUI; the rest builds with 1.92 (`cargo build --release -p
scantailor-cli -p scantailor-mcp`).

```sh
cargo build --release
cargo test --workspace
```

The binaries are `target/release/scantailor-gui`, `target/release/scantailor-cli` and
`target/release/scantailor-mcp`.

On Windows this was developed with the GNU toolchain (`stable-x86_64-pc-windows-gnu`). rustc
needs a `dlltool` with its assembler for the `windows-*` crates; the one shipped with rustup
lacks `as.exe`, so install [WinLibs](https://winlibs.com) (`winget install
BrechtSanders.WinLibs.POSIX.MSVCRT`) and point rustc to it in `~/.cargo/config.toml`:

```toml
[target.x86_64-pc-windows-gnu]
rustflags = ["-C", "dlltool=C:/path/to/winlibs/mingw64/bin/dlltool.exe"]
```

The icon of `scantailor-gui.exe` is compiled into it by `crates/gui/build.rs`: with `windres`,
also from WinLibs, which must be on the PATH (`C:/path/to/winlibs/mingw64/bin`), or with
`rc.exe` of the Windows SDK for the MSVC toolchain.

The [releases](#releases) are built with the MSVC toolchain on Windows, on Linux and on macOS,
where the programs are tried on a sample page; the tests have been run on Windows with the GNU
toolchain. On Linux the build needs no development packages: the GUI opens the X11, Wayland and
OpenGL libraries at run time.

### Releases

The workflow [`.github/workflows/release.yml`](.github/workflows/release.yml) builds the
[downloads](#download) on GitHub Actions:

- Windows: the MSVC toolchain, with the C runtime linked in (no Visual C++ redistributable
  needed), and an [Inno Setup](https://jrsoftware.org/isinfo.php) installer
  ([`packaging/windows/scantailor-rust.iss`](packaging/windows/scantailor-rust.iss)), which the
  workflow installs and uninstalls to check it;
- Linux: Ubuntu 22.04, the oldest glibc of the runners;
- macOS: both processors, joined into universal programs with `lipo`, and the application
  ([`packaging/macos/Info.plist`](packaging/macos/Info.plist)), signed ad hoc, in a disk image.

The icon of the programs and the packages is drawn in
[`packaging/icons/scantailor-rust.svg`](packaging/icons/scantailor-rust.svg), and for 16 to 24
px in `scantailor-rust-small.svg`. After changing them, make the `.ico`, the `.icns` and the
PNGs again, and commit them:

```sh
cargo run --release --manifest-path packaging/icons/make-icons/Cargo.toml
```

Each build also processes a sample page with `scantailor-cli`. To publish a release, set the
version in `Cargo.toml` (`[workspace.package]`), write what is new at the top of
[`packaging/release-notes.md`](packaging/release-notes.md), in place of what was new in the last
release (one line for each paragraph: GitHub keeps the line breaks), commit, and push a tag `v`
followed by that version:

```sh
git tag v0.1.0
git push origin v0.1.0
```

The workflow checks that the tag matches the version, builds, and creates the release with the
downloads, their SHA-256 checksums and these notes. Started by hand (Actions > Release > Run
workflow), it only builds: the downloads are then in the artifacts of the run.

The workflow sets `SCANTAILOR_SELF_UPDATE` when it builds: the application of these builds
installs the next releases itself ([Updates](#updates)). It finds its download in a release by
the end of the file name (`-windows-x64-setup.exe`, `-windows-x64.zip`, `-linux-x86_64.tar.gz`,
`-macos-universal.tar.gz`, `-macos-universal.dmg`) and checks it against its SHA-256, the one
GitHub gives or the one in `SHA256SUMS.txt`: keep these names, and the files of the archives in
one folder at their top. The installer test also runs an update as the application does.

## Desktop application

```sh
scantailor-gui                       # start empty: File > New Project, or drop images on the window
scantailor-gui book.json             # open a project
scantailor-gui scans/                # a new project from images and folders, written to scans/out
scantailor-gui book.pdf              # a new project from the pages of a PDF, written to out/
scantailor-gui magazine.cbr          # a new project from the pages of a comic book archive
scantailor-gui fr-project/           # a new project from the pages of an ABBYY FineReader project
```

The window has the stages on the left, each with the options of the current page and of all
pages; the page in the middle; the pages (or, in the first two stages, the images) on the right;
the progress and the GPU in use at the bottom.

- **Adding images.** File > Add Images… and Add Folders… put more images in the open project,
  after its others (those it has already are left out); images dropped on the window are added
  to it too, or make a new project, as asked. They are analyzed as the others are; undo does not
  take them away.
- **Editing in the view.** Fix Orientation: an image turned with the buttons keeps that
  orientation, whatever its text shows, until Reset. Split Pages: drag a cutter line or one of its
  ends. Deskew: turn the page with the round handles, against a grid. Select Content: drag the
  edges, the corners or the inside of the box; in the panel, Whole page makes the whole page the
  content of this page (only the paper when a dark border, the scanner's background, surrounds it,
  as with the detection off), Blank marks it blank (it is written white, with the size of the
  others), and the Delete key, like Automatic, drops a box set by hand. Margins: the page with its
  margins (green) around the content (red); in the panel, Same margin on every side changes the
  four together (it is off on a page whose margins differ), and Same size as the other pages off
  keeps a sheet of another size out of the matched size.
  Output: the page as it will be written, rendered at the resolution of the screen; Ctrl+drag on
  it adds an area filled with white (a stain, a hole, a stamp), Ctrl and clicks on its corners
  a polygon (closed by a click on its first corner or Enter, dropped with Esc); near the pointer
  the corners of an area show, to be dragged, removed with a right click, or added with Ctrl and
  a click on a side; a right click elsewhere on an area removes it, or picks its fill color from
  the page (with the next click, the color around it as written) or makes it white again; the
  panel chooses what is added: such an area, a picture or an area of text of a
  [mixed page](#mixed-pages-and-picture-zones), an area that [OCR](#searchable-pdfs-ocr) does
  not read, hatched because the page still shows it, or one whose text runs upwards or downwards,
  with an arrow that shows how; the choice stays from page to page; on a
  [dewarped](#dewarping) page an area is drawn, and shown, where it is on the page as written;
  the areas with a threshold or a despeckling of their own, which the MCP server and projects
  make, are shown, moved and removed there too; in the panel, Thickness and Despeckle are those
  of this page, and Thicker on light prints, for all pages, finds the thickness of each
  ([light prints](#light-prints));
  in the panel, Even out the illumination turns it on or off for this color page (off for a
  cover or a photograph). After writing, an orange mark in the list shows the pages with ink
  just outside their content box, which may cut text; a check mark the pages written, gray when
  they were written before their last changes. The mouse wheel zooms, dragging the background
  pans, a double click fits the page.
- **Background analysis.** The analysis (orientation, split, deskew, content) runs on worker
  threads: the current page first, then the pages in the list on screen, then all the others
  (View > Analyze All Images in the Background). A change shows at once and the pages it affects
  are analyzed again; a manual content box needs no new analysis.
- **Many pages at once.** Ctrl+click and Shift+click select pages in the list; Ctrl+A, the Select
  menu and the menu of a right click on a page in the list (which makes it the current page)
  select all pages, the current page and the following ones, every other page from the current
  one (from an odd page, the odd pages; from an even one, the even pages), or the pages not
  selected. The panels then offer to apply a setting to the selected pages, besides the current
  one or all. The list can be sorted by deskew angle, skew confidence, or content width or
  height, to find the pages that need a look. In Fix Orientation, a question mark marks the
  images whose proportions differ from those of most images and whose orientation was neither
  found in their text nor set by hand: often a scan in the wrong orientation. It also marks those
  whose text looks upside down but is too little to turn them for it, until their orientation is
  set by hand; the panel tells which of the two it is.
- **Writing.** The button next to a stage analyzes all images (stages 1 to 5) or writes all
  pages (stage 6), in the background, with progress and a Cancel button. Tools > Write Changed
  Pages writes only the pages never written, or changed since. File > Export PDF (or the button
  in the PDF section of the Output stage, where JPEG or lossless and the JPEG quality are
  chosen) puts the written pages in one PDF, in the background too. Searchable text (OCR), in
  the same section, reads the text of the pages with Tesseract, in the languages chosen among
  those it has (when it is first turned on, the language of the interface, if Tesseract has
  it, and English), leaving out the drawings or the lines it is not sure of, if asked; a page can
  have languages of its own, text that runs another way, and its drawings left out or not (in its
  options, for the selected pages too). Title, Author and Language, there too, are what the PDF
  says of the book.
- **Projects** are the same JSON files as for the CLI and the MCP server: a project can be
  prepared by an agent and checked in the GUI, or the other way round.

Keys: Page Up / Page Down (previous / next page), Home / End, Ctrl+A (select all pages), Delete
(in Select Content, back to the automatic content box), Ctrl+Z / Ctrl+Y or Ctrl+Shift+Z (undo
and redo), Ctrl+N, Ctrl+O, Ctrl+S, Ctrl+Shift+S, Ctrl+Q.

**Undo.** Edit > Undo takes back the latest change of the settings: of a page (its rotation,
split, content box, margins, zones, curves...), of an image or of the options; Redo makes it
again. A value dragged, or a change applied to many pages at once, is one step. The analyses
follow the settings brought back, and are made again where they changed. Up to 200 steps are
kept while the project is open.

Options: `--accel auto|cpu|gpu`, `--jobs <n>`, `--output <dir>` (of a new project), `--stage
<1-6 or name>` and `--page <id>` (what to show first), `--lang <code>` (the language of this
run), `--size <WxH>`, and `--screenshot <file.png>`, which saves a picture of the window once the
page is ready, then quits (for tests and documentation).

The window is drawn with OpenGL (eframe's glow renderer); the image processing still uses wgpu.
In Windows release builds the application has no console: `--help` and errors are shown in a
dialog.

### Updates

When it starts, the application asks GitHub whether there is a newer release (Tools > Settings
turns this off), and Help > Check for Updates asks at any time. A new version is offered with a
link to its notes; Update Now downloads the file for this installation, checks its SHA-256,
installs it and starts the new version, with the project that was open (after asking about
unsaved changes):

- installed with the Windows installer: the installer of the new version runs, with its progress
  window only, in the same folder and for the same users (Windows asks for an administrator's
  consent when it was installed for all users), then starts the application;
- the Windows zip, the Linux or macOS tarball: the files of the new version replace those of the
  folder. On Windows a running program cannot be overwritten, but it can be renamed: the old
  programs are renamed `*.update-old`, and deleted at the next start if they are still running
  (the MCP server of an agent, say);
- the macOS application: the application of the new disk image replaces it.

The first and the last also update the MCP server that the [Claude Desktop](#claude-desktop)
extension runs.

Skip This Version stops offering a version when the application starts. A copy in a folder the
user cannot write to, and a build from the sources, only open the page of the release: only the
builds of the release workflow install updates. Debug builds read the list of releases from
`SCANTAILOR_RELEASES_URL` when it is set, to try updates with a local server.

### Languages

The interface is in English, Bulgarian (`bg`), Czech (`cs`), German (`de`), Spanish (`es`),
French (`fr`), Croatian (`hr`), Italian (`it`), Japanese (`ja`), Korean (`ko`), Polish (`pl`),
Brazilian Portuguese (`pt-BR`), Russian (`ru`), Slovak (`sk`), Ukrainian (`uk`) and Chinese,
simplified (`zh-CN`) and traditional (`zh-TW`). It starts in the language of the
system, if it has it (or one of the same language from another country: Spanish for `es-MX`),
else in English; Chinese goes by its script, traditional for `zh-Hant` and in Taiwan, Hong Kong
and Macau, simplified elsewhere. View > Language changes it at once, and View > Theme picks a
light or dark theme. Numbers are written in the way of the language (`1,5 mm` in Portuguese) and
either decimal separator can be typed.

The texts are in English in the code, inside `tr!` (or `trn!` for counts, `trc!` with a
context), and their translations are gettext catalogs built into the program:
`crates/gui/po/<language>.po`. To add a language, copy the template `crates/gui/po/scantailor-gui.pot`
to `po/<code>.po`, translate it (with Poedit, for example), and add the language to `LANGUAGES`
in `crates/gui/src/i18n.rs`, with its plural rule and decimal separator. The tests fail when a
catalog lacks a text of the code, keeps one the code no longer has, or changes its `{names}`,
and when the template is out of date; after changing texts, update it with
`SCANTAILOR_UPDATE_POT=1 cargo test -p scantailor-gui template`.

The fonts built into the program (egui's) cover Latin, Greek and Cyrillic. Chinese, Japanese and
Korean, in a catalog or in the name of a file or folder, are drawn with the fonts of the system,
looked up when a text first needs them (`crates/gui/src/fonts.rs`): Windows and macOS have them,
and Linux has them with Noto Sans CJK (the `fonts-noto-cjk` package of Debian and Ubuntu,
`noto-fonts-cjk` of Arch), for example. Since the three languages draw some of the same
ideographs differently, the fonts are those of the language of the interface when it is one of
them, else of the first of them among the languages of the system. A test checks that every
character of the catalogs is in the fonts of the program or is Chinese, Japanese or Korean, and
then, where the system has fonts for these, in them too. A language in another script the
built-in fonts lack (Arabic or Hindi, for example) fails that test: it would first need to be
tried in the interface.

## Command line

```sh
scantailor-cli scans/ out/
scantailor-cli --layout=2 --margins=5 --output-dpi=600 scans/*.tif out/
scantailor-cli book.pdf out/
scantailor-cli --color-mode=color_grayscale --normalize-illumination scans/ out/
scantailor-cli --color-mode=auto scans/ out/
scantailor-cli --analyze-only --json scans/ out/
scantailor-cli --tiff-compression=g4 --pdf=book.pdf scans/ out/
scantailor-cli --project=book.json --output-project=book.json
```

The inputs are files or directories (scanned in natural order: `page2` before `page10`),
followed by the output directory. Every page of a multi-page TIFF, of a PDF or of a comic book
archive (cbz, cbr, cb7) is an input image. Output files are named like upstream's: `scan.tif`
gives `scan.tif` for a single page and `scan_1L.tif`, `scan_2R.tif` for split spreads; page 3 of
`book.pdf`, of `book.cbz` or of a multi-page `book.tif` gives `book_page0003.tif`, or
`book_page0003_1L.tif` and `book_page0003_2R.tif`. Inputs that would give the same output
file (`a/scan.tif` and `b/scan.tif`, or `scan_page0001.png` and page 1 of `scan.pdf`) get their
index in the project after the name: `scan_0.tif` and `scan_1.tif`; an index that would give the
name of another input again (`a/scan.tif`, `b/scan.tif` and `b/scan_1.tif`) is added to that one
too.

Nothing is written over an input file: a page whose output file would be the scan of any image of
the project is reported instead of written, and so is a PDF, a project file or an analysis
overlay named as one of them. A page, a PDF or a project takes the place of the file that was
there only once it is complete: one that cannot be written (a full disk, a file open in another
program) leaves the old one as it was, and no piece of the new one.

The options follow upstream's `scantailor-cli` (`--layout`, `--deskew`, `--rotate`,
`--content-box`, `--margins-*`, `--alignment-*`, `--dpi`, `--output-dpi`, `--color-mode`,
`--threshold`, `--despeckle`, `--tiff-compression`, ...); `scantailor-cli --help` lists them.
`--tiff-compression` also takes `g4` (CCITT Group 4 for black-and-white pages, LZW for the
others). Additions:

| Option | |
|---|---|
| `--accel auto\|cpu\|gpu` | Where image processing runs (see [GPU](#gpu)) |
| `-j, --jobs <n>` | Images processed at the same time (each is also processed in parallel) |
| `--project <file>`, `--output-project <file>` | Load and save a project: images, options, per-image and per-page settings, analysis results. Input files given with `--project` are added to it, but for those it already has |
| `--analyze-only` | Run stages 1 to 5 and print what was found, with a warning for the images whose proportions differ from those of most (often a scan in the wrong orientation) |
| `--detect-orientation true\|false` | Turn the images whose text shows they lie on their side or upside down (default true); `--orientation` applies to the others |
| `--json` | Machine-readable results |
| `--overlay-dir <dir>` | Write the analysis drawn over each input, named as its output file (`scan_analysis.png`): page outlines (blue), the paper where dark borders were found around it (magenta), content boxes (red), pages with margins (green) |
| `--split-detection whitespace\|lines` | How the split stage finds the cut: in the widest whitespace, then at the fold (default), or at vertical lines first, as upstream does (see [The fold of a spread](#the-fold-of-a-spread)) |
| `--start-filter <1-6>` | Run the stages again from this one (1 fix orientation, 2 split pages, 3 deskew, 4 select content, 5 margins, 6 output): the stages before it keep what the analysis of the `--project` found, even when their options changed; images not analyzed yet are analyzed whole. The MCP server's `analyze` has it as `from_stage` |
| `--end-filter <1-6>` | Stop after this stage (default 6): below 6 nothing is written, as with `--analyze-only` (the analysis runs stages 1 to 4 together; the margins are worked out from it) |
| `--only-changed` | Write only the pages whose output files are missing or were made from other settings, analysis or input (the project must have been saved with `--output-project` when they were written) |
| `--filter <name>:<coef>[:<size>]` | An [output filter](#output-filters) of scantailor-experimental, with its coefficient (-1 to 1; 0 removes it) and size (1 to 99; the filter's default when left out); repeat it for more filters |
| `--threshold-auto` | The threshold of each page adjusted until its letters are whole, in place of `--threshold`: see [Light prints](#light-prints) (with `otsu`) |
| `--morphology <0-1>\|off` | The [morphology](#morphology) of scantailor-experimental on the text of black-and-white and mixed pages, with its strength (1 is usual; default off) |
| `--dewarping off\|auto\|trapezoid\|marginal\|manual` | [Dewarping](#dewarping) of every page: `auto` straightens lines of text curved near the spine (pages whose lines are straight stay as they are), `trapezoid` the lines of a page photographed at an angle, `marginal` a page curling up near the spine on a dark background (from the edges of its paper), `manual` by the curves set by hand in a project (default off) |
| `--even-letter-widths` | Dewarped pages: even out the widths of the letters where the depth was guessed wrong |
| `--depth-perception <1-3>` | How deep the curve of a dewarped page is taken to be (default 2): more when pages come out too narrow in the middle |
| `--picture-shape free\|rectangular\|off` | The pictures of [mixed pages](#mixed-pages-and-picture-zones): their outline (default), the box around each, or none found (only the picture zones of a project) |
| `--higher-picture-sensitivity` | Mixed pages: find pictures with fainter tones too |
| `--picture-box-sensitivity <0-100>` | With `--picture-shape rectangular`: below 100 (the default), each box cut down to its first and last rows and columns that are more than this percent picture |
| `--alignment-vertical auto`, `--alignment-horizontal auto` | The content to the side of the paper it is near, else centered (ScanTailor Advanced's `VAUTO`, `HAUTO`) |
| `--auto-margins` | The margins of each page are the paper around its content: the page becomes the paper |
| `--text-color black\|original\|reduced` | The text of black-and-white and mixed pages: black (default), in the [colors](#colored-text-and-posterizing) it has on the page, or in a few of them |
| `--text-colors N` | How many colors `--text-color=reduced` leaves, black one of them: 2 to 16 (default 6) |
| `--posterize LEVELS` | [Posterize](#colored-text-and-posterizing) color and grayscale pages, and text in its colors: steps a channel, 2 to 255 (4 is usual) |
| `--posterize-normalize`, `--posterize-keep-grays` | With `--posterize`: stretch the colors to the full range first; keep grayish colors instead of making them black or white |
| `--content-padding <mm>` | Add this much around every content box, within the page, and keep what lies there (accents and descenders that a tight box would cut) |
| `--pdf <file>` | After writing, put the output files of all pages in this PDF, in the order of the book; pages without an output file are left out with a warning (with `--project ... --only-changed`, a PDF of a book written earlier) |
| `--pdf-bilevel-compression jbig2\|g4` | How black-and-white pages go in the PDF, both lossless (default [JBIG2](#lossless-jbig2)) |
| `--pdf-image-compression jpeg\|flate`, `--pdf-jpeg-quality <1-100>` | How color and grayscale pages go in the PDF (default JPEG at 85) |
| `--pdf-ocr <languages>` | Read the text of the pages with [Tesseract](#searchable-pdfs-ocr) and put it in the PDF, invisible over the images: the languages of the text, Tesseract's names joined with `+` (`eng`, `por+eng`), or `off` |
| `--pdf-ocr-min-confidence <0-100>` | Leave out the lines of that text that Tesseract is less sure of (default 0: none). At 50 most of what it reads in pictures and stains goes, and hardly any text |
| `--pdf-ocr-skip-drawings` | Do not read the [drawings](#searchable-pdfs-ocr) found on the pages |
| `--pdf-title <text>`, `--pdf-author <text>`, `--pdf-language <language>` | The title, the author and the language (`pt-BR`, `en`) of the book in the PDF; `""` for none. Without a language it is the first one of `--pdf-ocr` |
| `--tesseract <file>` | The Tesseract program, when it is neither on the `PATH` nor where its installer puts it |
| `--gpu-info`, `--benchmark` | Show the GPU; time the accelerated operations on the GPU and the CPU |

### Project files

A project is JSON. Every field has a default, so a hand-written project can be short. Image
paths and the output directory are relative to the project file:

```json
{
  "output_dir": "out",
  "options": {
    "page_layout": { "margins": { "left": 5, "top": 5, "right": 5, "bottom": 5 } },
    "output": { "dpi": { "x": 600, "y": 600 }, "color_mode": "black_and_white" }
  },
  "images": [
    { "path": "scans/001.tif" },
    { "path": "scans/book.pdf", "page": 3 },
    {
      "path": "scans/002.tif",
      "overrides": { "split": { "type": "two_pages", "split": { "top": 0.5, "bottom": 0.5 } } },
      "pages": { "left": { "rotation": 0.5, "color_mode": "color_grayscale" }, "right": { "blank": true } }
    }
  ]
}
```

An image is a file, or a `page` (counted from 1) of a multi-page TIFF, of a PDF or of a comic
book archive. A project
with such pages is saved as version 3, which earlier versions of the programs refuse to open
(they would take every page for the first); the others are still saved as version 2.

The settings of a page are `rotation`, `content_box`, `full_page` (the whole page is the
content, whatever the detection finds), `blank` (no content, whatever the detection finds),
`margins`, `match_layout` (`false` keeps the size of the page out of the matched size, for a
sheet of another size; `true` matches it when the option is off), `color_mode`,
`threshold_adjustment`, `despeckle` (`off`, `cautious`, `normal` or `aggressive`, whatever the
option says), `bw_zones` (areas of the black and white with a threshold, a despeckling or both
of their own, for what those of the page lose, such as pencil notes:
`{"polygon": [[x, y], ...], "threshold_adjustment": 60, "despeckle": "off"}`, in pixels of the
deskewed page like `content_box`), `normalize_illumination` (`true` or `false` for this color or
grayscale page, whatever the option says; `true` whitens its margins too), `dewarping` (`off`,
`auto`, `trapezoid`, `marginal` or `manual`, whatever the option says), `dewarp_curves` (the
curves of the manual dewarping: `{"top": [[x, y], ...], "bottom": [[x, y], ...]}`, points from
left to right in pixels of the original image that the curves pass through), `fill_zones` (areas
filled with a color in the output: `{"polygon": [[x, y], ...], "color": [r, g, b]}`, white when
the color is left out, in pixels of the deskewed page like `content_box`) and `picture_zones`
(areas of a [mixed page](#mixed-pages-and-picture-zones) kept as pictures or written in black and
white: `{"polygon": [[x, y], ...], "kind": "text"}`, a picture when the kind is left out), with
`picture_shape` (the pictures this page finds by itself, as the option) and `zones_from_pictures`
(the pictures found made zones, [below](#mixed-pages-and-picture-zones)). A project that uses
`full_page`, `match_layout` or `normalize_illumination` on a page is saved as version 4, which
earlier versions refuse to open, as they would drop these settings; one with
[output filters](#output-filters) that are on (`options.output.filters`:
`[{"filter": "knn", "coef": 0.5, "size": 7}, ...]`) as version 5; one that
[dewarps](#dewarping) pages (`options.output.dewarping` and `depth_perception`, or `dewarping` on
a page) as version 6; one with picture zones, another `options.output.picture_shape` (or a
`picture_shape` of its own on a page) or `higher_picture_sensitivity`, as version 7; one with colored text or posterizing
(`options.output.text_color`, `text_colors`, `posterize`) as version 8; one with an `auto`
alignment or `options.page_layout.auto_margins` as version 9; one with the `marginal` or
`manual` dewarping, curves set by hand, or `options.output.even_letter_widths` as version 10;
one with the [morphology](#morphology) (`options.output.morphology`) as version 11; one with
`options.output.picture_box_sensitivity` below 100 as version 12; one with `ocr_languages` or
`ocr_ignore_zones` in a page as version 14; one with `despeckle`, `bw_zones`, `ocr_rotation`,
`ocr_zones` or `ocr_skip_drawings` in a page, with `options.output.threshold.auto`
([light prints](#light-prints)), or with one of the options of the PDF from `ocr_min_confidence`
on ([below](#searchable-pdfs-ocr)), as version 15.
`options.content.padding`
adds millimeters around every content box; `options.page_layout.horizontal` and `vertical` can
be `original`. `options.output.tiff_compression` is `lzw`, `deflate`, `packbits`, `none` or
`g4`; `options.pdf` holds `image_compression` (`jpeg` or `flate`), `jpeg_quality`, `ocr` (true
or false), `ocr_languages` (Tesseract's names joined with `+`, `eng` by default),
`ocr_min_confidence` (0 to 100), `ocr_skip_drawings` (true or false), `title`, `author` and
`language` for the PDF export.

A resolution can also be written as one number (`"dpi": 600`), margins as one number for all
sides, and a split line as one number for a vertical line. Resolutions go from 20 to 10000 DPI
and margins from 0 to 1000 mm, a content box has a positive width and height, and the
coefficient of a threshold method is a number: a project file with others is refused when it is
opened, naming the image or the page, and the command line and the MCP server refuse such
options too.

What the analysis found is kept in the file (`analysis` of each image). When its numbers do not
fit together, in a damaged file or in one changed by hand, it is left out with a warning, and
the image is analyzed again. An image file replaced by one of another size needs a new analysis
too, and its pages are not written before it: `--start-filter 1`, or `force` in the MCP server's
`analyze` (the GUI makes it by itself).

When a project is saved, the paths inside its folder are written relative to it, with `/`, so
the folder can be moved, or opened on another system, together with its scans; the pages written
before stay up to date there (`--only-changed`), if the scans keep their times. Paths outside
the folder are written as they are.

The `path` of an image can also be the folder of a page of an
[ABBYY FineReader project](#abbyy-finereader-projects); its `label` then gives its number in the
document, which names it in the lists and names its output files instead of the folder. A
project with such pages is saved as version 3 too.

### ABBYY FineReader projects

The pages of a project of ABBYY FineReader 12 or 14 (the folder of a FineReader document, with
its `_FRBatch.pac` and a folder per page, `0001`, `0002`...) can be the input of a project: in
the GUI, File > Open Project… and its `_FRBatch.pac`, or its folder dropped on the window or
added in New Project; in the CLI and the MCP server, the folder or the `_FRBatch.pac` among the
inputs. The pages come in the order of the document, the one FineReader shows after pages were
moved or added (the folders are numbered in the order the pages were added), and are named by
their numbers there: page 12 is written to `0012.tif`, whatever its folder.

The pages are read in place, with the resolution FineReader records: the gray image, with the
color of color pages (FineReader keeps it as YCbCr, the chrominance at half the resolution), or
the black-and-white image of the pages that have nothing else. Nothing is written in the
FineReader project, and the GUI proposes an output folder beside it, `<project> (ScanTailor)`.

## MCP server

`scantailor-mcp` speaks MCP over stdio (protocol revisions 2024-11-05 to 2025-11-25). It keeps
one project open and offers these tools:

| Tool | |
|---|---|
| `server_info` | Version, GPU in use (or why none), Tesseract and its languages (or why none), operation counters, project state |
| `new_project`, `open_project`, `save_project`, `get_project` | Create a project from files, directories and [FineReader projects](#abbyy-finereader-projects), or open, save and show one |
| `set_options` | Change project options with a partial object (`null` resets a field) |
| `analyze` | Orientation, split, deskew and content detection; per page: rotation, skew confidence and whether the skew was applied, content box; the images turned because their text showed another orientation, and those that may be upside down but have too little text to be turned (`maybe_upside_down`); the pages of [light print](#light-prints) and the adjustments they need (`light_prints`); warnings for the images whose proportions differ from those of most. For many images it sums up; `details` true gives them one by one |
| `list_pages`, `get_page` | Pages with their geometry, layout, settings, output file and warnings, and whether the output file is up to date (`output_status`; `changed_pages` counts the others); `brief` gives one short line a page |
| `set_page`, `set_image` | Per-page rotation, content box, whole page or blank, margins, matched size, color mode, threshold, despeckling, illumination, fill zones, areas with a threshold or despeckling of their own, and for OCR its languages, the areas it ignores, text on its side (the page, or areas of it) and whether it reads the drawings; per-image resolution, orientation, layout, manual split |
| `set_pages` | `set_page` for a list of pages in one call, given in the call or in a JSON file (`file`): all changes are checked before any is applied, and the images to analyze again are analyzed in parallel |
| `preview_page` | The page as it will be written, as an image, optionally zoomed into a region. A smaller preview is made at the output resolution and then reduced, so that thin strokes show as they will be |
| `preview_sheet` | A contact sheet of up to 100 pages, each with its name: the deskewed pages with their content boxes and margins drawn, or the pages as they will be written; the pages with ink just outside their content box are marked. Tells where the picture of each page is in the image, its resolution and what it shows of the page |
| `preview_analysis` | The input with the split, content boxes and page rectangles drawn over it |
| `find_specks` | The small marks that stand alone on the black-and-white pages, each with a picture of what is around it and the zone that covers it, for the agent to look at and erase the dirt with `add_fill_zones`. Those that may be ink (a comma far from its word, a dash, a number alone in a drawing) are only counted, or listed apart with `doubtful` |
| `process` | Write the output files (`only_changed`: only those not up to date); warnings for the pages with ink just outside their content box |
| `export_pdf` | Put the written pages in one PDF, in the order of the book (black and white as lossless JBIG2 or CCITT Group 4, color and grayscale as JPEG or Flate); the pages without an output file are listed in `skipped`, those written before their last changes in `warnings`; with `ocr` (and `ocr_languages`), the text of the pages is read by Tesseract and the PDF is searchable, with the words read on each page; `ocr_min_confidence` and `ocr_skip_drawings` keep out of it what is read in drawings and stains, and `note` tells when there is much of that. `title`, `author` and `language` say what the book is |
| `job_status` | Wait for the work that goes on in the background, ask how far it is, or stop it (`stop`); after a call that ended by itself, its result again |

The areas of a page (`fill_zones`, `picture_zones`, `bw_zones`, `ocr_ignore_zones`, `ocr_zones` and
their `add_` forms in `set_page` and `set_pages`) are in pixels of the deskewed page, like
`content_box`: on a [dewarped](#dewarping) page, those of the page before the dewarping, which are
not where `preview_page` shows them. An area over something seen there is given with
`"coordinates": "preview"`, in fractions of the page shown, dewarped or not:
`{"rect": [0.1, 0.2, 0.05, 0.04], "coordinates": "preview"}`, `[x, y, width, height]`, or a
`polygon`. The server takes its corners back through the dewarping and keeps them in those pixels,
as `get_page` shows them. `"coordinates": "sheet"` takes the fractions of the picture of the page
in `preview_sheet` (the sheet of the boxes), for what is large enough to be placed there.

It also offers three prompts, ready-made requests that walk an agent through a whole job and
tell it what to look for at each step (Claude Code shows them as `/mcp__scantailor__<name>`,
Claude Desktop in its prompt menu). Their arguments are optional: the agent asks for what is
missing.

| Prompt | Arguments | |
|---|---|---|
| `process_book` | `input`, `output_dir`, `goal` | From the scans to the pages, the PDF and the project: analyze, review every page with contact sheets, correct, choose the output, write |
| `review_pages` | `project`, `pages` | Review the pages of a project and correct content boxes, splits, deskew and blank pages; write again only what changed |
| `tune_output` | `pages` | Check the black-and-white pages at full resolution, tune the threshold, its method and despeckling; choose the pages that stay in color |

Long operations (`analyze`, `process`, `export_pdf`, and `set_pages` when images are analyzed
again) report progress notifications when the client asks for them and stop when the request is
cancelled. Clients give up on a call after a time, often a minute, so these calls answer after
45 s at most (`wait_seconds`), done or not: `running`, `done` and `total` then tell how far the
work is. It goes on in the background, and `job_status` waits for the rest and gives the
result. Meanwhile the project can be looked at, not changed. While `process` writes, the project
is saved every 15 s to `scantailor-autosave.json` in the output folder, apart from the project
file: if the server is closed before `save_project`, open that file with `open_project`, and
`process` with `only_changed` writes the pages that are left. `save_project` removes it.

The answers are kept small enough for the clients: the results of more than 40 pages are summed
up (`details` true gives them all), and an image above 2.5 MB is sent as a JPEG, reduced if need
be. Tool calls run one at a time; pings are answered while they run. Errors are tool results with `isError`, so that the agent can correct itself.

MCP clients start the server with every session and leave it running, used or not, often
several at once. So it opens the [GPU](#gpu) only when a tool needs it, and after two minutes
without a tool call it closes it and drops the last image it read. The project stays open, and
the next call that needs the GPU opens it again, in about half a second.

The Windows installer offers to register the server in the AI applications it finds on the
computer (an update made by the application itself does not ask: it keeps the choices of
before). It can be done at any time, on every system, with `scantailor-mcp --register
<application>`, which uses the path of the program and the other options given:

| Application | `--register` | |
|---|---|---|
| Claude Code | `claude` | For all your projects, with `claude mcp add` |
| Claude Desktop | `claude-desktop` | Claude opens and asks to install an [extension](#claude-desktop) (Windows, macOS) |
| Codex | `codex` | With `codex mcp add`: the command line or the application |
| VS Code (GitHub Copilot) | `vscode` | In `mcp.json` of the user's settings (default profile) |
| Cursor | `cursor` | In `~/.cursor/mcp.json` |
| LM Studio | `lmstudio` | In `~/.lmstudio/mcp.json` |
| Gemini CLI | `gemini` | In `~/.gemini/settings.json` |

It replaces an earlier registration, or, with `--keep-registered`, leaves one of the same program
as it is, with its options, as the installer does. The rest of a configuration file stays as it
was; a file with comments is not changed, and the entry to add is printed. `--unregister
<application>` takes the server out again, as uninstalling does (the extension of Claude Desktop is
removed in its settings). The tools appear in the next session of the application.
`scantailor-mcp --print-config` prints all this for the options given, and the entry for other
clients:

```sh
scantailor-mcp --register claude --allow-dir D:/scans
claude mcp add --scope user scantailor -- C:/path/to/scantailor-mcp.exe --allow-dir D:/scans
codex mcp add scantailor -- C:/path/to/scantailor-mcp.exe --allow-dir D:/scans
```

In Codex's `~/.codex/config.toml`:

```toml
[mcp_servers.scantailor]
command = "C:\\path\\to\\scantailor-mcp.exe"
args = ["--allow-dir", "D:\\scans"]
```

In other clients, or in Claude Desktop without the extension (`claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "scantailor": {
      "command": "C:\\path\\to\\scantailor-mcp.exe",
      "args": ["--allow-dir", "D:\\scans"]
    }
  }
}
```

Server options: `--accel auto|cpu|gpu`, `-j/--jobs`, `--project <file>` (open at startup),
`--allow-dir <dir>...` (one or more directories, up to the next option; repeatable), `-v`,
`--register <client>`, `--keep-registered`, `--unregister <client>`, `--print-config`,
`--extension <file>` and `--prefer-installed` (for both, see [Claude Desktop](#claude-desktop)).
Logs go to stderr.

**`--allow-dir` is recommended**: the tools read images and project files and write output
files and projects at paths chosen by the agent. With `--allow-dir`, only paths inside the
given directories are accepted. The check is on the path as written (`.` and `..` resolved),
not on where symbolic links point.

The server tells the agent how to use it when they connect. For an agent that is not connected
yet, [`AI-GUIDE.md`](packaging/AI-GUIDE.md), in the folder of the programs, explains how to connect
and how to process a book: give it that file.

A typical session: `new_project` → `analyze` → `preview_sheet`, `list_pages`,
`preview_analysis` and `preview_page` to check → `set_page` (`set_pages` for many) / `set_image` / `set_options` to
correct → `process` → `find_specks` for the dirt left → `export_pdf` → `save_project`. Pages are named by the 0-based image index plus `L` or `R` for split spreads
(`0`, `3L`, `3R`).

### Claude Desktop

Claude Desktop runs the server as an extension (an
[MCP bundle](https://github.com/modelcontextprotocol/mcpb)). With ScanTailor Rust installed, choose
Claude Desktop in the Windows installer, or run `scantailor-mcp --register claude-desktop`: the
server writes the extension from itself, and Claude opens to install it. Choose the folders it may
use (those of the scans and those for the pages and PDFs) and enable it; they can be changed later
in the extension's settings.

Without ScanTailor Rust, take the extension from the
[releases](https://github.com/lrrosa/ScanTailorRust/releases): `…-windows-x64.mcpb` for Windows,
`…-macos-universal.mcpb` for macOS. It is a download of its own, not in the installation folder;
nothing else needs installing. Install it in Settings > Extensions of Claude Desktop (opening the
file does it only where Windows or macOS opens `.mcpb` files with Claude). `scantailor-mcp
--extension <file.mcpb>` writes the same extension.

The extension has a server of its own, which Claude Desktop does not update. But when the
ScanTailor Rust installed on the computer is newer, the extension runs the server that came with
it, in the same folders: updating the application ([Updates](#updates)) updates the extension
too, the next time Claude Desktop starts it. The application is looked for where the Windows
installer put it, or in the Applications folders of macOS (that of the computer and that of the
user). Without a newer one, or when its server does not start, the extension runs its own. The
version Claude Desktop shows is always that of the extension; the one that runs is in
`server_info` and in the log of the extension.

**The extensions of version 0.3.1 and earlier do not do this**: install the `.mcpb` of a newer
release once more, and from then on the extension follows the application.

`packaging/mcpb` has its manifest, also for the extension that the server writes
(`crates/mcp/src/extension.rs`): `stage.sh` lays out a bundle for `mcpb pack`, and
`check.py` tries a packed bundle the way Claude Desktop runs it. The manifest starts the server
with `--prefer-installed`; the server of the application gets the other options, from an
extension that may be much older. So every later version has to accept them, and to begin the
answer to `--version` with `scantailor-mcp` and the version. Debug builds take the program in
`SCANTAILOR_INSTALLED_MCP`, when it is set, for the server of the application, to try this with
nothing installed.

## GPU

With `--accel auto` (the default) the GPU is used when one is available, and every GPU
operation falls back to the CPU if it fails (for instance on an image larger than the GPU's
buffer limit, or when the GPU has no memory left); a GPU lost on the way, as when its driver is
reset, is not used again in that run (the MCP server tries it again after two minutes without a
tool call). `--accel gpu` fails when there is no GPU and runs every accelerated operation on it;
`--accel cpu` never touches it. `scantailor-cli --gpu-info` shows the adapter.

On the GPU: the deskew and output warps (gray and color), illumination normalization, and
the Wolf threshold. Sauvola and Bradley run on the GPU only with `--accel gpu`. They are a
single pass over an integral image on the CPU, and moving a 600 DPI page to the GPU and back
costs about as much as that pass. The other threshold methods and the analysis stages run on
the CPU, in parallel.

`scantailor-cli --benchmark` on an A4 page at 600 DPI (4960×7016), GeForce GTX 1650 (Vulkan)
against a Ryzen 7 3700X (8 cores, 16 threads):

| Operation | CPU (ms) | GPU (ms) | Speedup |
|---|---:|---:|---:|
| Deskew warp (gray) | 107.6 | 39.3 | 2.7× |
| Illumination normalization | 73.0 | 61.2 | 1.2× |
| Sauvola threshold | 52.4 | 62.9 | 0.8× |
| Wolf threshold | 104.6 | 66.0 | 1.6× |
| Bradley threshold | 39.4 | 61.1 | 0.6× |

The GPU times include the transfers. They dominate: the kernels themselves take about 20 ms
for a threshold. Keeping the images on the GPU from one stage to the next is the next step to
make the GPU pay off more.

## Compared with upstream

Not ported yet:

- in the GUI: the per-stage options that the core lacks too (below);
- the text mask estimated before the content detection (`--content-text` of upstream's CLI):
  the blocks of content stand for the text.

Differences:

- PDF input (see [below](#pdf-and-multi-page-tiff-input)); Universal reads no PDF files.
- [Comic book archives](#comic-book-archives) (cbz, cbr, cb7) as input.
- 16 more [threshold methods](#threshold-methods), from scantailor-experimental.
- The [output filters](#output-filters) of scantailor-experimental.
- The resolution stored in each input file is used, as in Universal's GUI. A resolution below
  150 DPI is not: cameras and screen programs write 72 or 96, which would make the output many
  times larger than the scan, so such files get the default resolution (`--dpi`, 600) like files
  without one, and a warning. Universal's GUI only marks such a value as too small. A file
  resolution at which the image would be larger than 500 mm is used, with a warning. When the
  default resolution would make an image smaller than 90 mm (a JPEG of 840 x 1200 pixels at 600
  DPI is 36 x 51 mm), the resolution at which it is a page about 280 mm tall is used instead,
  rounded to a usual one, with a warning (`dpi_source` `estimated`).
- A spread is cut at its fold, found as ScanTailor Spectre finds it, rather than at a folding
  line found as upstream's GUI does (see [The fold of a spread](#the-fold-of-a-spread)).
- A strip along a side is cut off as an offcut only when it looks like a piece of the next page
  (see [Offcuts](#offcuts)).
- A page scanned on a dark background that makes the image wider than tall is one page cut at
  the paper, not two pages. What is printed dark along an edge of a page (a photograph, a gray
  column, a frame, the sides of a dark cover: not the even black of a scanner background) is not
  taken for that background, in the split stage and in the paper box.
- A row of punched holes along an edge of the paper (spiral, comb, wire or ring binding: solid
  blobs of one size, at regular intervals, within 14 mm of the edge, with nothing between them
  and the edge) is left out of the content detection, of the offcut detection, of the
  orientation and the deskew, and of the ink looked for outside a content box. So is a row of
  slots over a light background, of which the scan shows only the two short sides: bars of one
  width in a line along the edge, in two series with the same step. Where their shadow is too
  pale to be black, the content detection looks for them in the gray page.
- An index tab (a black block of 5 to 30 mm with a white number or letter, at an edge of the
  paper) belongs to the content and is not cut off with the offcut, though it looks like a
  shadow.
- A page with nothing but specks is blank, and so is one with only what single holes, staples or
  the wire of a spiral leave along its edges.
- A frame printed around the page is its content box (see [Printed frames](#printed-frames)).
- The larger the skew found, the more confidence it needs to be applied, and a page without
  anything as wide as a line of text (15 mm) is not turned: a few marks that happen to be in a
  line, or handwriting, are no measure. Where the rows leave the angle open (angles more than
  0.7° apart are almost as good), as on a circuit diagram, whose lines and labels run up the page,
  its columns are measured too, and when they are clear the angle best for both is taken.
- Illumination normalization of color pages evens out each color channel on its own (within 15%
  of the gray background), so that cream or yellowed paper comes out white; upstream divides the
  three by the gray background, which keeps the tint. A page whose background is darker than
  mid-gray (a dark cover) is left as it is, instead of turning into washed-out colors.
- A page can have its own matched size (`match_layout` of the page), its own illumination
  normalization, and its whole as content (`full_page`).
- The color mode of each page can be chosen from its colors
  ([Automatic color mode](#automatic-color-mode)), as in ScanTailor Spectre.
- Black-and-white pages are despeckled as ScanTailor OCR does it (see
  [Despeckling](#despeckling)); the content detection keeps upstream's despeckling.
- The threshold of each page can be adjusted until its letters are whole (see
  [Light prints](#light-prints)), and a page, or an area of one, can have a threshold and a
  despeckling of its own.
- The content detection keeps white text on a black band that bleeds off the page (a heading)
  as content; upstream takes such a band for a shadow.
- Deskew is measured on the analysis image at about 300 DPI instead of the full resolution.
- When several skew angles score the same, the middle one is taken.
- A detected skew is not applied to a page without content (found blank, or marked blank): there
  the detection measures the texture and the edges of the paper. Upstream rotates such pages.
- A page can be marked blank, whatever the content detection finds.
- A padding (`content.padding`, `--content-padding`, in millimeters) can be added around every
  content box: what lies there is kept too.
- When a page is written, ink found within 1.5 mm outside its content box, over 1 mm or more
  along a side, is reported: the box may cut or leave out text there (CLI log, MCP `process` and
  `preview_sheet`, GUI). Ink that touches the edges of the page (shadows, the edge of the paper)
  and specks far from the text are left out. Around a box set by hand, or along a printed frame,
  only text is reported: letters that a side of the box goes through, that continue a word in it,
  or that make a line outside it.
- The output files record what they were made from, so that only the pages changed since can be
  written again.
- The written pages can be exported to one PDF (black and white as lossless JBIG2 or CCITT
  Group 4), which upstream does not do; the image of each page goes in without being drawn again. The PDF can be made
  searchable with Tesseract (see [Searchable PDFs (OCR)](#searchable-pdfs-ocr)).
- The orientation of each image is found in its text (see [Pipeline](#pipeline)); upstream
  detects none. The images whose width/height differs by more than 20% from the median of all,
  and whose orientation was neither found nor set by hand, are reported (CLI, MCP, and in the
  GUI's Fix Orientation stage): often a scan in the wrong orientation.
- The pages of [ABBYY FineReader projects](#abbyy-finereader-projects) can be read.
- An off-by-one error of `removeAreasTouchingBorders` is fixed.
- The Gaussian blur of scantailor-experimental (used by several of its threshold methods and
  filters, and by the text line tracer of the dewarping) is computed in double precision. In the
  original's single precision, a standard deviation above about 100 pixels changes the level of
  the whole image, and the rounded coefficients blur less than asked.
- Cutter lines that reach the edge of the image map exactly to the image edge.
- A manual split that would leave an empty or crossed page (a split line on an edge, crossed or
  equal cutters) is an error for that image, in `set_image` and in the analysis of a project,
  instead of an empty output page; the GUI does not let a drag make one.

### Offcuts

A scan of one page often shows a strip of the next one. As the original does
(`PageLayoutEstimator`), the split stage looks for content near the left and right edges of the
image and cuts at the whitespace beside it. A magazine page printed almost to its edge looks the
same, and would lose its outer column, or part of a photograph or of a title. And on a loose sheet
the ragged edge of the paper, a speck there or the shadow of a spiral looks like content too: the
margin would be cut, close to the text. So a strip is cut off only when it looks like a piece of a
page that goes on beyond the image:

- at least half of its rows with ink have ink in the last millimeter along the edge, as lines of
  text cut by it; ink taller than 15 mm there (a photograph that bleeds off the page, a tab) does
  not count;
- there is ink in at least 3% of its rows: a speck or a shadow does not tell where a page begins;
- the cut does not go through dark areas longer than 5 mm in more than 15% of the rows, as in a
  photograph, a dark panel or large letters: the paper between two pages is light, and the shadow
  of the spine narrow;
- it is wider than 5% of the image, or the page has no [printed frame](#printed-frames): what is in
  the margin of a framed sheet is no other page.

What is in a narrower strip that is no such piece is dirt: the image is left whole, and the content
is looked for between the lines of the cut.

In the five books of the tests, the rule of the original cuts 169 images of single pages: 9 are
still cut at the same place, 146 are left whole with dirt at the edge, and 14 because the strip was
part of the page. The layout can be given instead of found: one page (`--layout 1`), or one page and
offcut (`--layout 1.5`), which always cuts. The CLI log (`RUST_LOG=scantailor_core=debug`) shows
what was measured on each strip.

### Printed frames

Service manuals, forms and drawings often have a frame printed around the page. It tells where
the content ends, and is the content box of such a page: the punched holes, the shadows of a
spiral, the ragged edge of the paper and the specks of a copy outside it are left out, however
dark they are. The box is the frame with 0.5 mm around it, made larger for the text outside: a
running title, a page number, a logo on the line, a title down the margin.

A frame is four lines near the edges of the page that span at least 75% of it each way. They may
slant up to 2° and be broken, as those of a light copy are, and one of them may be missing when
the lines across it end at the same height. Lines close to the edges of the scan are those of the
paper, and where the paper is lighter or darker outside than inside, they go around a panel or a
picture: these are no frames. `frame_box` in the analysis of a page tells that it has one.

On a manual of 50 loose sheets punched for a spiral, 40 of them with a frame, it was found on 39,
and on 37 every side of the box is within 3.5 mm of the one set by hand. Before, each of the 40
boxes had to be corrected. In the four other books of the tests, 13 pages have a frame: tables and
diagrams that fill them.

### The fold of a spread

The split stage cuts a spread in the middle of the widest whitespace between its pages
(`cutAtWhitespace`). That misses the fold when the inner margins differ, as in a stapled booklet
whose sheets shift in the scanner, and picks another gap when a page is mostly blank or a gap
inside a page is wider. Where the scan shows the fold, the spread is cut there instead. The
detector follows ScanTailor Spectre's (`SpineDarknessFinder`): at 100 DPI, along lines up to 2°
from the vertical, between the whitespace split and the middle of the image and a little beyond,
a fold is a thin line darker than the paper on both sides of it, along a long run of the height
broken only for a few rows (the crease of a booklet, the bottom of the gutter shadow of a bound
book, the edge where two sheets meet). Thin black lines (rules, frames, letters) neither count
for it nor break it. A line that crosses content, or that is as sharp as a printed line on most
of its length (a light frame or hairline is as dark as a crease at 100 DPI, but at most 0.2 mm
wide), is not a fold. Without a fold, the cut stays in the whitespace.

On 101 spreads of 12 folders of scanned manuals, newsletters and price lists, 21 were cut at
the fold instead: 17 from 1 to 17 mm away from the middle of the whitespace, and 4 that the
whitespace had cut through a table or a picture, or near an edge of the image. The other 80
kept the whitespace cut, two of them with a crease too faint to be taken. In the four books of
the tests, no fold was taken. The CLI log (`RUST_LOG=scantailor_core=debug`) shows the line the
detector found in each spread, how long it is dark and how much content it crosses.

Upstream looks for the fold first (`VertLineFinder` and `tryCutAtFoldingLine`): at 100 DPI, thin
vertical lines darker than their sides vote in a Hough transform over lines up to 7° from the
vertical, and the strongest line of each group decides the cut, the whitespace only when none
fits. It is ported, to compare, as the split detection `lines` (`--split-detection lines`,
`split_detection` in the MCP server and in a project, "Find the cut: At lines" in the GUI's split
stage; projects that use it are saved as version 13); `whitespace`, this port's, stays the default.
On 1518 images of 13 folders (the scans above and the books of the tests), with the layout found
automatically, `lines` gave the same cut as `whitespace` on 128. It split 639 single pages
scanned on a dark background in two, the page and the black beside it, where `whitespace` cuts the
paper out of the black; left 544 pages uncut that `whitespace` cut at the edge of their paper; and
cut 23 of 32 spreads of booklets and brochures elsewhere, at the edge of a sheet beside the staple
or at another fold of a brochure of three panels. With one page and offcut (`--layout 1.5`) on two
books of pages on a dark background (289 pages), it found the edges of the paper within 2 mm of
`whitespace` on 164 pages, and on 23 took a line of the page for one (the rule of a table, the
grid of a cover), cutting the page.

### Automatic color mode

With the color mode `auto` (`--color-mode=auto`, `color_mode` `auto` in the MCP server and in a
project, Automatic in the GUI, for all pages or for one), the mode of each page is chosen from
the colors of its content box when the page is written. The detector is a port of ScanTailor
Spectre's (`LeptonicaDetector`), in Rust, with the parts of Leptonica it uses:

- A page is in **color** when more than 3% of its pixels that are neither near black nor near
  white have channels 50 or more apart. When its paper is tinted (yellowed, cream), it is
  white-balanced against the paper and looked at again, so that the tint does not count.
- Otherwise its gray, with the background evened out, is looked at. A page that is not mostly
  paper and ink, or whose tones are spread over it, is **grayscale**: written as color/grayscale,
  in gray. A document with areas of continuous tone is **mixed**: its text in black and white,
  its [pictures](#mixed-pages-and-picture-zones) in gray. Other documents are **black and
  white**.
- The areas of continuous tone are found in 81 overlapping tiles of a fifth of the page, as in
  Spectre, and, an addition, as areas of 1% of the page or more where no pixel within about a
  millimeter is as light as the paper, mostly in midtones of varied tones: halftone photographs
  of magazines and manuals that the tiles miss, unlike text (thin strokes), bold titles and
  banners (black) and flat tints.

On a magazine of 72 pages, a book of 66 illustrated pages and three books of text (one in
Japanese), the photographs of 4 pages of 20 were taken for text: a light one, a nearly black
one and two small ones (Spectre's tiles alone miss 6); about 1% of the pages of text, mostly
drawings with shades of gray and poor photocopies, were made mixed or grayscale. The CLI log
(`RUST_LOG=scantailor_core=debug`) shows what each page was found to be and why; the MCP
`process` tool and the GUI (under the color modes of the page) tell what was chosen. A page the
detector gets wrong takes its own mode.

### Light prints

Otsu's threshold, the default, breaks the letters of a light print, such as a worn photocopy,
whose strokes are gray and full of gaps. The analysis looks for such pages. On them, narrow gaps
only a little lighter than the threshold make at least 4% of the length of the strokes, and half
of the ink or more is gray, not black. Then it counts the marks of the page, letters and pieces of
letters, at higher and higher thresholds: as the pieces join there are fewer, until letters touch
each other or the grain of the paper comes in. The adjustment of the page is the lowest one, in
steps of 5 up to 60, that joins nearly all the pieces. Screened pictures and long lines do not
count.

The adjustment is only told (`light_prints` in the result of `analyze`, `light_print` in
`get_page`), unless it is asked for: with `--threshold-auto`, with `auto` true in
`options.output.threshold`, or with Thicker on light prints in the GUI, each page takes its own in
place of that of the book, and a clear print takes none. A `threshold_adjustment` set on a page
comes first. It works with `otsu` only, and images analyzed by version 0.4.0 or earlier must be
analyzed again for it.

In the five books of the tests, 34 of the 40 pages of a photocopied manual are light prints, with
an adjustment of 45 in the middle (its owner had chosen 40 for all), 134 of 218 pages of a
typewritten manual, 32 of 163 of a book in Japanese, 25 of 72 of a magazine and 1 of 130 of a
typeset book.

What the threshold or the despeckling of the page loses in a part of it, such as pencil notes, a
faint stamp or small dots, can have its own: `bw_zones` of the page, each an area with a
`threshold_adjustment`, a `despeckle` level or both (`set_page` of the MCP server, or the project
file). Around pencil notes, `"despeckle": "off"` and an adjustment of 60 to 70 keep the strokes
whole, which the normal level takes for specks.

### Despeckling

The black-and-white output is despeckled as in ScanTailor OCR (2ndmax/scantailor-ocr), whose
despeckling replaces upstream's there; the content detection keeps upstream's. At the normal
level, a component (8-connected) at least 1 mm wide or high is kept, one smaller than
0.015 mm² is removed, and any other is kept when it is near a kept component not much smaller
than itself: within a reach that grows with the square root of its area, up to 3.5 mm. The
keeping spreads from the big components over their neighbours, so a dot leader is kept as a
whole; a component cut off from the text by others (a row of specks) looks up the nearest kept
pixel instead. Next to a big blot outside the text and on no line of it, the reach is shorter.
The sizes are in millimeters, so a level does the same at any resolution.

The port gives the same pixels as ScanTailor OCR on the generated pages of its tests, with one
of its rules left out: it also removes a small component next to a letter when it does not sit
where marks sit on the line of text (on the baseline, above the letter, across the baseline for
a comma, ...). That rule assumes text in lowercase Latin letters: in the test books it removed
dots of the letters of dot-matrix print (a manual, program listings), quotes and periods next
to capitals, and the dakuten, small strokes and middle dots of Japanese text.

On 25 pages of five scanned books at 600 DPI, at the normal level, it removed 31,300 components
that upstream's despeckling kept. 29,100 of them were on two pages of the Japanese manual: dots
of the print of the other side of the sheet showing through, which upstream's left in the boxes
of the program listings. The others were the noise along the edges of the scanned paper, single
pixels in the counters of letters, and the smallest dots of halftone pictures. It kept 57 that
upstream's removed: specks among other specks on dirty paper. It took from 0.3 to 2.6 s a page,
about as long as upstream's.

No level can tell a larger speck from a comma, so those are left for someone to look at. The
`find_specks` tool of the MCP server lists the marks of 0.6 to 3 mm that stand alone on the
written pages, each with a picture of what is around it and the zone that covers it, for
`add_fill_zones`. It erases nothing. Dots of a shaded drawing, dashes of a broken line and letters
of a word are no marks on their own. Those that may be ink are only counted, or listed apart with
`doubtful`: a comma far from its word, a dash, a colon, a number alone in a drawing, the dots that
stand for the rest of a program, and marks in a row, as the dashes of a list and the dots of a
grid are. On the manual above, already finished by hand, it lists 132 marks, all but two or three
of them dirt, and counts 299 that may be ink. On 125 pages of a typeset manual with program
listings, which have hardly any dirt left, it lists 5 and counts 690.

### Output filters

The filters of the output stage of
[scantailor-experimental](https://github.com/ImageProcessing-ElectronicPublications/scantailor-experimental)
(`OutputGenerator::colored()` and the filters of its `GrayImage.cpp`) can be applied to every
page: in the GUI under Filters in the output panel, on the command line with `--filter`, in the
MCP server in `output.filters`. Each filter has a size, a radius in pixels for most, and a
coefficient from -1 to 1, mostly the weight of the filtered image in a mix with the page: 1 is
the filter alone, 0 turns it off, and a negative coefficient goes the other way (Blur/Sharpen
sharpens). They run on the gray of the page before the rest of the output stage, always in the
order of the table, whatever the order they are given in; a color page then takes the new
brightness, keeping its colors. UnPaper runs last, on the colors, after the illumination is
evened out. Black-and-white pages are binarized from the filtered gray. The preview of the GUI,
rendered at the resolution of the screen, scales the radii to it; zoomed in until it is
rendered at the output resolution, it shows the page as it will be written.

| Filter | Default size | |
|---|---|---|
| `curve` (Curve) | | Contrast curve around the mean level |
| `sqr` (Sqr) | | Darker mid-tones (the square of each level) |
| `ris` (RIS undefect) | 2 | Sharpening by the difference from the page scaled down by the size and back up |
| `deblur5` (deBlur5) | 3 | Five iterations of deconvolution of a Gaussian blur |
| `autolevel` (Auto Level) | 10 | Stretches the levels of the blurred page to the full range |
| `balance` (Balance) | 23 | Overlays of two blurs, evening out the brightness |
| `overblur` (OverBlur) | 49 | Overlay of the inverted blur, lighter shadows and darker highlights |
| `retinex` (Retinex) | 31 | The ratio of the page to its blur |
| `subtractbg` (SubtractBG) | 45 | Subtracts the background, the median of a window |
| `equalize` (Equalize) | 6 | Histogram equalization by the levels of the blurred page |
| `wiener` (Wiener denoiser) | 3 | Wiener denoiser |
| `knn` (KNN denoiser) | 7 | K-nearest-neighbors denoiser |
| `em` (EM denoiser) | 9 | Smooths where the neighborhood varies little |
| `cdespeckle` (Despeckle) | 2 | Iterations of edge-preserving despeckling of the gray |
| `sigma` (Sigma) | 29 | Sigma filter |
| `blur` (Blur/Sharpen) | 1 | Gaussian blur; a negative coefficient is an unsharp mask |
| `smooth` (Smooth) | 1 | Savitzky-Golay smoothing, a window that grows with the size of the page |
| `screen` (Screen) | 5 | Against halftone screens: overlay of the equalized blur |
| `edgediv` (EdgeDiv) | 13 | EdgePlus and BlurDiv; a negative coefficient chooses EdgePlus from the page |
| `robust` (Robust) | 10 | Lightens the paper around dark strokes |
| `grain` (Grain) | 15 | High-pass filter that flattens the background |
| `bggauss` (BGGauss) | 5 | Subtracts a Gaussian estimate of the background |
| `comix` (Comix) | 6 | Comic-like flattening of tones |
| `engraving` (Engraving) | 15 | Engraving-like line pattern |
| `dots8` (Dots 8x8) | 17 | 8x8 dot pattern |
| `unpaper` (UnPaper) | 4 | Iterations that set the pixels near the color of the paper to that color |

The port differs from the fork in a few points: Retinex clamps its ratio to white where the
fork's conversion wraps around (a light pixel on a darker surround came out dark), Equalize
leaves pages of fewer than 256 pixels alone instead of dividing by zero, and Smooth fits its
polynomials with positions centered on the window, which gives the same kernel with less
rounding error. The fork's automatic RIS undefect, which sharpens a page whose output resolution
differs from the scan's, is not applied: every filter is off unless asked for. For its
morphology of black-and-white pages see [below](#morphology), for its colored text
[Colored text and posterizing](#colored-text-and-posterizing).

On a magazine page in color at 600 DPI (35 megapixels), which takes 3.7 s to write, each filter
adds at most 1.3 s (KNN; deBlur5 0.9 s, SubtractBG 0.5 s, most less).

### Morphology

The morphology of scantailor-experimental smooths the text of black-and-white and mixed pages
(in the GUI, Morphology in the output panel; `--morphology <0..1>` on the command line;
`output.morphology` in the MCP server). Its strength goes from 0 to 1, 1 being usual; it is off
by default. The gray of the page is smoothed before its threshold (`smoothToGrayscale`, a
Savitzky-Golay filter whose window and degree grow with the strength and the resolution), then
the edges of the letters after it (`morphologicalSmoothInPlace`): the page is enlarged three
times by the Scale3x rules, opened and closed with a square brick of 3 pixels, 2 more for each
step of the strength times the resolution over 300 DPI, its stairs of pixels taken away by
ScanTailor's hit-miss patterns in the four directions, and reduced again by a majority of each
3 x 3 block. Specks and notches finer than the brick go, and the edges of the letters come out
straighter. The fork guesses the resolution from the size of the page; here it is the page's. It
adds about 0.6 s to a page at 300 DPI. Projects that use it are saved as version 11.

### Dewarping

The dewarping of ScanTailor (`dewarping/` and `OutputGenerator::processWithDewarping`) is ported
with its modes `auto`, `trapezoid`, `marginal` and `manual`, in the GUI in the output panel (for
every page, and for the page shown), on the command line with `--dewarping`,
`--depth-perception` and `--even-letter-widths`, in the MCP server in `output.dewarping`,
`output.even_letter_widths` and `set_page`'s `dewarping` and `dewarp_curves`. Off by default.

The lines of text of the page are traced on a gray copy of it at 200 DPI (`TextLineTracer`: the
second derivative of the blurred page across the lines, its ridges followed from seeds and
refined as snakes along the text), and the bounds of the text found on either side
(`detectVertContentBounds`). In `auto` mode, a page whose lines are straight gets the trapezoid
that its lines make, bent where they all bend; a page whose lines curve gets the curves that
straighten them best: two of them, a top and a bottom one, are the model (a cylinder seen in
perspective, `CylindricalSurfaceDewarper`), and the page is rendered from the scan through it
(`RasterDewarper`). `trapezoid` takes the lines as straight, for a page photographed at an
angle. A page with too few lines of text, or whose model fails, is left as it is.
`depth_perception` (1 to 3, 2 by default) is how deep the cylinder is taken to be: more when
pages come out too narrow in the middle, less when too wide.

The areas of a page (fill zones, picture zones, areas OCR does not read) are kept in the pixels of
the page before the dewarping, which takes their corners along: when it is changed or turned off,
the corners stay on what they were drawn on. The GUI shows the areas where they end up, and takes
what is pointed at on the dewarped page back through the model: an area drawn over a stain covers
it in the written page. The project file has the pixels of the page before the dewarping; the
[MCP server](#mcp-server) takes those, or places on the page as its preview shows it.

`marginal` (ScanTailor Advanced) is for pages that curl up near the spine, scanned on a dark
background: the top and the bottom curves start as the top and the bottom of the content box,
with five points near the spine (on the right of a single or left page, on the left of a right
page), and every point moves out to the edge of the paper, the first place coming from the edge
of the scan with 16 light pixels in a row. A page whose paper fills the scan gets the edges of
the scan. `manual` dewarps a page by curves set by hand: in the GUI, *Set the curves* in the
panel of the page shows it without its dewarping, with the two curves and the grid they make;
their points are dragged onto the top and the bottom lines of the text, Ctrl and a click on a
curve adds a point, a right click removes one, and *Reset the curves* goes back to those of the
automatic mode, which a page has until its curves are set. A curve passes through its points
(a Catmull-Rom spline, where ScanTailor drags the control points of an X-spline). As in
ScanTailor Advanced, a page dewarped `marginal` or `manual` is deskewed again afterwards, since
its curves need not follow the lines of text: the skew of the dewarped page is found at 150 DPI
and turned back about its middle.

`even_letter_widths` (ScanTailor OCR) evens out the letters of a dewarped page where the depth was
guessed wrong: the widths of the horizontal runs of ink against the thickness of the strokes (the
vertical runs, which the dewarping hardly changes), measured at 300 DPI in windows a quarter of
an inch wide, tell how much each part of the page came out too narrow or too wide, and the
horizontal positions of the dewarped page are redistributed to give each part its width back.
Parts change by 40% at most, and a page that would change by less than 3%, or has too little
text, is left as it is.

The port differs from ScanTailor in a few points:

- the curves are cubic B-splines with seven control points fit by least squares in the frame of
  each line, where ScanTailor fits X-splines with its own optimizer (`spfit`);
- a dewarped line is straightened at the height of its highest (or lowest) point, so what is
  above the top curve moves up with it: here the dewarped page is then moved so that the top of
  its ink stays where it was, and kept on the page, which has no margins by default; ink that
  would come out larger than the page is made smaller rather than cut;
- an enlarged page (an output resolution above the scan's) is interpolated as the pages without
  dewarping are, where ScanTailor averages areas and makes it blocky;
- the curves of `manual` and `marginal` are Catmull-Rom splines through their points, not
  X-splines.

Lines that start with capitals or ascenders ("The") are traced a little high there, as in
ScanTailor, which can leave the start of the lines near the top and bottom of a page a fraction
of a millimeter off. Tracing and dewarping add about 0.3 s to a page at 600 DPI.

### Mixed pages and picture zones

The mixed color mode is ScanTailor's: the text of the page is binarized as on a black-and-white
page, and its pictures are kept in color or gray, as on a color page (their illumination evened
out only when the color options ask for it). The pictures are found as in ScanTailor
(`detectPictures`, on a copy of the page at 300 DPI): the gray gradient of the page, its small
dark areas (the strokes of letters) filled by a reconstruction, inverted, its holes filled; what
stays light is a picture. The option `picture_shape` (in the GUI, Pictures in the output panel;
`--picture-shape` on the command line) keeps their outline (`free`, the default), makes each the
box around it, pictures closer than 16 pixels in one box (`rectangular`), or finds none (`off`);
`higher_picture_sensitivity` (Fainter pictures too) finds pictures with fainter tones too.
`picture_box_sensitivity` (Box sensitivity in the GUI, `--picture-box-sensitivity` on the command
line), ScanTailor Advanced's sensitivity of the rectangular shape, cuts each box down below 100 %
(the default, the whole box): to its first and last rows, then columns, that are more than that
percent picture, leaving out bits of text or specks joined to the picture. Higher cuts more, and
cuts a round or irregular picture down to its fullest rows; 50 is a good start. Advanced counts
whole words of 32 pixels in the rows and compares the columns with the width of the box; here the
pixels are counted, each row and column against its own length. Projects that use it are saved
as version 12.

Picture zones, set on a page, add a picture the detection missed or cut (kind `picture`) or take
away text it took for one (kind `text`): pictures are added first, then text areas taken away,
and nothing outside the content box is a picture. In the GUI they are drawn on the output like
the fill zones, with Ctrl and a drag or clicks, after choosing what they add in the output panel
(magenta outlines for pictures, orange for text); in the MCP server they are `set_page`'s
`picture_zones` and `add_picture_zones`. In the pictures, black and white are made 1 and 254
(`reserveBlackAndWhite`), so that the pure black and white of the page are its text and paper.

The pictures found on a page can be made zones, to be edited as ScanTailor's picture zones are:
Make zones of the pictures found, in the output panel of a mixed page (`set_page`'s
`zones_from_pictures` in the MCP server), adds them to the page's picture zones (the box of each
with the `rectangular` shape, else its outline as a polygon, to within a millimeter or so)
and stops the page finding pictures by itself (its own `picture_shape`, `off`), so that only its
zones count; Find pictures by itself again brings back the option of all pages.

Unlike ScanTailor, a mixed page on which no picture is found is written in black and white, as a
bilevel file, which is smaller and goes in a PDF as [JBIG2](#lossless-jbig2); one with pictures
goes in a PDF in [two layers](#lossless-jbig2), its text in JBIG2 over its pictures. Finding the
pictures adds about 0.5 s to a page at 600 DPI; a page with pictures is rendered twice, in black
and white and in color. The layers of ScanTailor Advanced's zones (foreground and background)
are not ported.

### Colored text and posterizing

The text of black-and-white pages can keep its colors (`--text-color` on the command line,
`text_color` in the MCP server, Text in the GUI's output panel), as in ScanTailor Advanced and
ScanTailor OCR. The page is binarized as usual, and its text, the black of the result, takes the
colors it has on the color page (with its illumination evened out), on white:

- `original`, Advanced's color segmentation: the text is cut into segments of one color (black,
  yellow, magenta, cyan, red, green and blue: the channels that are dark under their Otsu
  thresholds), small segments are taken as noise, what they leave goes to the nearest segments,
  and each segment is painted in its average color. A gray page gives each letter its gray.
- `reduced`, the k-means of ScanTailor OCR: the colors of the text are grouped in CIE Lab into
  `--text-colors` colors, pure black one of them; each letter (a connected area of up to a quarter
  inch squared) takes the color of each of its segments, larger areas keep their shading.

It applies to pages in the black-and-white mode, not to the ones the automatic mode makes black
and white (they have no colors), and to the text of mixed pages. Posterizing (`--posterize`,
`posterize` in the MCP server) puts the colors of color and grayscale pages, and of text in its
`original` colors, in groups of a few steps a channel, each group in the color of its most
frequent member, and makes grayish colors black or white (as in Advanced; normalization, which
stretches the colors first, is off by default).

Text in a few colors goes in a PDF as a stencil mask for each color, in JBIG2: two pages of the
Telebrasil magazine at 600 DPI with blue headings and rules take 273 KB with `reduced` (4 colors)
and 309 KB with `original` and `--posterize 4`, against 253 KB in black and white; Ghostscript
renders them pixel for pixel. A page of up to 4096 flat colors, half of it white at least, as text in its `original` colors
without posterizing, goes in Flate when that is smaller than JPEG (2.4 MB instead of 9.1 MB for
the same pages). The colors take 3 to 6 s more a page at 600 DPI.

### PDF and multi-page TIFF input

Every page of a multi-page TIFF is an image, with the resolution of its own image directory;
reduced-resolution copies (thumbnails, `NewSubfileType` 1) and transparency masks are left out,
wherever they are in the file, unless it has nothing else. The files may be classic TIFF or
BigTIFF, in strips or tiles, in black and white, gray, a palette or colors (RGB, CMYK, or YCbCr of
8 bits), uncompressed or compressed with PackBits, CCITT Huffman, Group 3 or Group 4 (fax), LZW,
Deflate, JPEG, LZMA or WebP. The other compressions (the JPEG of TIFF 6.0, JBIG, JPEG 2000,
Zstandard, ...) are refused by their name.

Every page of a PDF is an image too. A scanned page, whose content is one image that covers most
of it, gives that image as it is stored in the file (JPEG, CCITT G3/G4, JBIG2, JPEG 2000, Flate,
...), turned upright as the page shows it, without what lies outside the page (one cropped in a
PDF editor), at the resolution it has on the page: its size in pixels against its size in points
(a usual resolution when it is within 1% of one). The text that OCR programs put over the scan
(invisible) or under it is ignored, and so is what a clip hides: Adobe Acrobat's Paper Capture
(Recognize Text) keeps the rules and pictures it found in a scan over it, under an empty clip. The
annotations of a page (comments, stamps, form fields) are left out, from rendered pages too: they
were put on the page, not scanned. This is what the scantailor-deviant fork does with MuPDF,
rather than rendering every page at a fixed 144 DPI as scantailor-pdf-plus does; a PDF exported by
this program reads back as the pages it was made from. Any other page (visible text, drawings,
several images) is rendered at the resolution of its images, rounded to 150, 200, 300, 400 or 600
DPI, or at 300 DPI when it has none. The files are read, their images decoded and their pages
rendered by [hayro](https://github.com/LaurenzV/hayro), in Rust, so there is no library to
install. PDF files protected by a password are not read.

### Comic book archives

A cbz, cbr or cb7 file, a ZIP, RAR or 7z archive of the images of the pages, is read in place,
without extracting it: every image in it is a page, with the resolution its file records. The
format comes from the first bytes of the file, not from its extension: many `.cbr` files are ZIP
archives (a `.zip`, `.rar` or `.7z` file named as an input is read the same way; a directory only
gives its cbz, cbr and cb7 files). The images may be in folders, and go in the natural order of
their paths (`page 2` before `page 10`, folder by folder, ignoring case), whatever the order the
archive keeps them in. The files that are not images (`ComicInfo.xml`, text files) are left out,
and so is the `__MACOSX` folder of archives made on macOS, with its `._` copies of the images.

The archives are read in Rust, with no library to install: ZIP by
[zip](https://github.com/zip-rs/zip2), RAR of every version (1.5 to 4.x, 5 and 7), solid or not,
by [rars](https://github.com/bitplane/rars), 7z by
[sevenz-rust2](https://github.com/hasenbanck/sevenz-rust). A file of a solid archive (RAR or 7z)
can only be decoded with the ones before it, so the pages of the solid archive read last are
decoded at once and kept in memory, up to 1 GiB. Archives protected by a password, or split into
volumes, are not read.

### Transparent images, damaged files and limits of size

What is transparent in an image is white, as paper.

A file that cannot be read, because it is damaged or of a kind that is not supported, costs its own
pages only: the image is reported with the reason, all the others are processed, and
`scantailor-cli` ends with exit code 1. The same goes for anything that fails inside the program
on a page (an `internal error`).

A damaged file may give its image any size, and a wrong resolution or margins may give a page any,
so sizes are checked before the pixels are decoded or made. An image or a page that would take
more than 4 GiB is refused (an A0 sheet in color at 600 DPI takes 1.7 GB), and so is one for which
there is no memory; when there is not enough for the pages of `--jobs` images, fewer are written
at the same time. A TIFF file holds less than 4.3 GB, and the PDF at most 10 GB: a page that takes
more as it is compressed is refused, with what to change (another compression, PNG, a lower
resolution).

### Lossless JBIG2

In the PDF, black-and-white pages are coded with JBIG2 by default (`--pdf-bilevel-compression`
in the CLI, `bilevel_compression` in the MCP `export_pdf` tool, Black-and-white pages in the
GUI): each page is one generic region, with the arithmetic coder and typical prediction, as
`jbig2enc -p` writes it without `-s`. Nothing is lost: a page decodes to the pixels of its file.
The pages of the books below were read back with the same pixels by pdfium (Chrome, Edge) and
Ghostscript (jbig2dec), and the tests read them with hayro. Symbol coding, which makes smaller files, is left out: its
matching of shapes can put one letter in the place of a similar one.

| Book, 600 DPI | Pages | CCITT G4 | JBIG2 |
|---|---|---|---|
| Guide to the Dragon 32 (typeset) | 132 | 8.5 MB | 6.0 MB (−29%) |
| MS-DOS 3.3 manual | 475 | 23.3 MB | 16.3 MB (−30%) |

The G4 data of a TIFF is copied, while JBIG2 decodes and codes each page: the export of the 132
pages of the Dragon 32 takes 5.9 s instead of 2.7 s on 16 threads. JBIG2 is part of PDF 1.4,
which every current reader opens; `g4` is for the oldest ones.

A [mixed page](#mixed-pages-and-picture-zones) (its text pure black and white, its pictures in
other tones) goes in the PDF as two layers when they are smaller than the page as one image
("mixed raster content", as in DjVu): its pictures, cut to the box around them, in JPEG (or
Flate), and over them the black of its text as a stencil mask in JBIG2 (or G4). The text stays
sharp instead of going through JPEG, and the paper costs nothing. A page of the Telebrasil
magazine at 600 DPI with two photographs takes 1.0 MB instead of 5.0 MB as one JPEG; Ghostscript
renders it within a level of its file, its text exactly. With Flate the two layers give back the
pixels of the file. The `encoding` of such a page in the report is `jpeg+jbig2` (or
`flate+jbig2`, `jpeg+ccitt_g4`, ...).

### Searchable PDFs (OCR)

With OCR (`--pdf-ocr` in the CLI, `ocr` in the MCP `export_pdf` tool, Searchable text (OCR) in
the PDF section of the GUI's Output stage), the text of each page is read by
[Tesseract](https://github.com/tesseract-ocr/tesseract) and put in the PDF over its image, in
invisible text (render mode 3) that PDF readers search, select and copy, as Tesseract's own PDFs
and OCR programs do: one word at a time, stretched to the width Tesseract found for it, on the
line's baseline (a line that rises less than 2 points is written level). The font is a
"glyphless" TrueType font made by the program, every glyph of which is empty, with a `ToUnicode`
map, so any language of the basic Unicode plane comes out as it was read; characters outside it
become U+FFFD. Right-to-left and vertical writing are not handled yet.

Tesseract is a program of its own, which must be installed with the languages of the books:

- Windows: the [installer of the University of Mannheim](https://github.com/UB-Mannheim/tesseract/wiki)
  (`winget install UB-Mannheim.TesseractOCR`), choosing the languages during the installation;
  a language added later is a `.traineddata` file from
  [tessdata_fast](https://github.com/tesseract-ocr/tessdata_fast) (or tessdata, tessdata_best)
  copied to the `tessdata` folder of the installation.
- macOS: `brew install tesseract tesseract-lang`.
- Linux: the `tesseract-ocr` package and the `tesseract-ocr-<language>` ones.

The program is looked for in `SCANTAILOR_TESSERACT` (or `--tesseract` in the CLI), on the
`PATH`, then where its installers put it (`Program Files\Tesseract-OCR`, Scoop, Chocolatey,
Homebrew, `/usr/bin`, ...); the languages are those of `tesseract --list-langs`, which follows
`TESSDATA_PREFIX`. Languages are named as Tesseract names them (`eng`, `por`, `deu`,
`chi_sim`), several joined with `+` (`por+eng`): the first is the main one.

A page can have its own languages, such as the cover in Portuguese of a book in English
(`ocr_languages` of the page), and areas that are not read, such as logos and handwriting
(`ocr_ignore_zones`, in the pixels of its content box): Tesseract gets the page with those areas
white, and the output shows them as they are. In the GUI's Output stage, OCR languages, in the
options of the page, chooses its languages among those Tesseract has (As the book gives it those
of the book again), for the other selected pages too; the areas are drawn on the page like the
fill zones, after choosing An area OCR does not read in the panel, and are shown hatched in
violet. In the MCP server they are set with `set_page` or `set_pages`, and in the project file
in `images[].pages`. Neither makes the written pages out of date: they count in the next export.

**Text on its side.** Tesseract reads a page as it is, upright. `ocr_rotation` of a page tells how
its text lies, as the turn clockwise that makes it upright: `right` for lines that run upwards, as
those of most tables printed on their side, `left` for lines that run downwards, or `upside_down`.
`ocr_zones` does so for parts of an upright page, such as a circuit diagram on its side
(`{"polygon": [[x, y], ...], "rotation": "right"}`, in the pixels of the content box). Each is read
apart from the page, its text looked for anywhere in it, as labels are; give an area twice, with
two rotations, when its labels run two ways: of words read in the same place the surer stays. The
page is only turned for Tesseract: in the PDF the words run as they do on the page, and a search
marks them where they are. In the GUI, Its text runs (OCR) is for the page, and the areas are
drawn on it, with an arrow. On 11 circuit diagrams on their side, this finds the titles and the
larger labels, from 4 to 27 sure words each; most of their small lettering is beyond Tesseract.

**Drawings.** In diagrams, screened pictures and hatching, Tesseract reads hundreds of words that
are not there. With `ocr_skip_drawings` (`--pdf-ocr-skip-drawings`, Leave out the drawings in the
GUI), it gets the page without them, and without the rules of tables and frames. The drawings are
found mark by mark: letters stand in rows, near each other and about as high, and where there is
more ink in other marks than in those, there is a drawing. A dark background with rows of light
letters is none. A label in a drawing stays when it has 3 letters or more and its line is surely
text (80%); the areas of `ocr_zones` are read all the same, and a page can have its own
`ocr_skip_drawings`, `false` for one whose drawing has labels to read. The output shows
everything, as always.

**Unsure words.** `ocr_min_confidence` (`--pdf-ocr-min-confidence`, Least confidence in the GUI)
leaves out the lines that Tesseract is less sure of, from 0 to 100, by the average of their words:
a real word it is unsure of stays with the others of its line. At 50 most of what is no text goes,
and hardly any text. The pages are not read again for it, so it can be tried. Without a limit, the
programs tell when there are many such words.

On the manual of 50 sheets, at 600 DPI, Tesseract read 7,900 words in the diagrams, flow charts
and screened pictures, which its owner had marked by hand as areas to ignore. With both options and
no area marked, 300 of them stay, and 97% of the good words outside. On 16 color pages of a
magazine, with photographs and advertisements, leaving out the drawings keeps 99% of the 5,500 sure
words.

**What the book is.** `title`, `author` and `language` (`--pdf-title`, `--pdf-author`,
`--pdf-language`, and fields of the same names in the GUI) go in the PDF, with OCR or not. PDF
readers show the title in place of the name of the file; the language is for screen readers and
searches: `pt-BR`, `en`, `ja`, or a name of Tesseract's (`por`). Without one, a searchable PDF has
that of its first OCR language.

Pages are read in parallel, one Tesseract per page, the image given to it as it was written,
at its resolution. On a 16-thread processor, 20 pages of a typeset book at 600 DPI take 5 s more
than the PDF without text, and the text adds about 6 KB a page. What Tesseract read is kept, as
hOCR, in an `ocr` folder next to the output files (`ocr/<file>.hocr`), with the size and time
of the file, its resolution, the settings of its OCR and the version of Tesseract: the next export
reads again only the pages that changed. A page whose text cannot be read goes in the PDF
without text, and is reported.

## Debugging

- `SCANTAILOR_DEBUG_DIR=<dir>` makes the stages write their intermediate images there (like
  upstream's debug mode).
- `--overlay-dir` (CLI) and `preview_analysis` (MCP) show what the analysis found.
- `cargo run -p scantailor-core --example make_sample -- sample.png [dpi] [angle] [color]`
  writes a synthetic open book to try the pipeline on.
- `cargo run --release -p scantailor-core --example pdf_probe -- book.pdf ...` reads PDF files
  as the programs do and tells, file by file, how many pages gave their scanned image and how
  many were rendered, at what resolutions (`--dump <dir>` writes the pages as PNG files,
  `RUST_LOG=info` names the pages rendered and why).
- `cargo run --release -p scantailor-core --example archive_probe -- book.cbr ...` reads comic
  book archives as the programs do and tells, file by file, the format, the pages and their
  resolutions (`--names` lists the pages in order).
- `cargo run --release -p scantailor-core --example dewarp_probe -- page.png 600 out.png` traces
  the lines of text of a page as the automatic [dewarping](#dewarping) does, and draws over it
  the traced lines (red), the bounds of the text (blue) and the curves of the model (green), at
  200 DPI; `RUST_LOG=scantailor_core=debug` tells, page by page, the model the output stage
  found.

## License

GPL-3.0-or-later, like ScanTailor Universal, of which this is a derivative work: see
[LICENSE](LICENSE) and [NOTICE-ScanTailor.txt](NOTICE-ScanTailor.txt). ScanTailor was written by
Joseph Artsimovich; ScanTailor Universal is maintained by Alexander Trufanov and contributors.

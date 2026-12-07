# ScanTailor Universal — Rust port

A Rust port of [ScanTailor Universal](https://github.com/trufanov-nok/scantailor-universal), the
post-processing tool for scanned book pages: it splits two-page spreads, deskews, finds the
content, adds margins and writes clean black-and-white or color pages. This port adds:

- **`scantailor-cli`**, a batch processor with the upstream command-line options;
- **`scantailor-mcp`**, an [MCP](https://modelcontextprotocol.io) server, so that AI agents
  can run, inspect (with image previews) and correct the processing;
- **GPU acceleration** with [wgpu](https://wgpu.rs) compute shaders (Vulkan, DirectX 12,
  Metal), with a CPU fallback for every operation.

Status: first milestone, the processing core, the CLI and the MCP server. There is no GUI yet.

## Crates

| Crate | Contents |
|---|---|
| `crates/imageproc` | Image primitives ported from upstream's `imageproc/`: binary and gray images, morphology, seed fill, connected components, the threshold methods (upstream's nine, and 16 from scantailor-experimental with its Gaussian blur), despeckle, skew finder, polynomial background surfaces |
| `crates/gpu` | wgpu compute shaders: affine warps (gray and RGB), illumination normalization, local thresholds (Sauvola, Wolf, Bradley) |
| `crates/core` | The pipeline stages, the project model (JSON), image I/O with resolution, the CPU/GPU dispatcher, previews |
| `crates/cli` | The `scantailor-cli` binary |
| `crates/mcp` | The `scantailor-mcp` binary |

## Pipeline

The stages are the ones of ScanTailor:

1. **Fix orientation**: rotation by quarter turns.
2. **Split pages**: one page, one page with an offcut, or two pages, detected from the
   whitespace (`PageLayoutEstimator::cutAtWhitespace`), or set by hand.
3. **Deskew**: projection-based skew detection (`SkewFinder`), or a manual angle.
4. **Select content**: detection of the content box, or a manual box.
5. **Margins**: margins in millimeters around the content, alignment, and pages sized alike
   (`--match-layout`).
6. **Output**: black and white (25 [threshold methods](#threshold-methods): Otsu, Mean,
   BMTiled, Niblack, Gatos, Sauvola, Wolf, Window, Bradley, NICK, Grad, Singh, Fox, LAAB, LCaM,
   WAN, OBBPM, EdgePlus, BlurDiv, EdgeDiv, EdgeAdapt, Robust, Grain, GrainEM, MultiScale;
   despeckling) or color/grayscale (white margins, illumination normalization), written as TIFF
   (LZW, Deflate, PackBits or uncompressed; bilevel pages as 1 bit) or PNG, with the resolution
   recorded.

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

Requires Rust 1.88 or newer.

```sh
cargo build --release
cargo test --workspace
```

The binaries are `target/release/scantailor-cli` and `target/release/scantailor-mcp`.

On Windows this was developed with the GNU toolchain (`stable-x86_64-pc-windows-gnu`). rustc
needs a `dlltool` with its assembler for the `windows-*` crates; the one shipped with rustup
lacks `as.exe`, so install [WinLibs](https://winlibs.com) (`winget install
BrechtSanders.WinLibs.POSIX.MSVCRT`) and point rustc to it in `~/.cargo/config.toml`:

```toml
[target.x86_64-pc-windows-gnu]
rustflags = ["-C", "dlltool=C:/path/to/winlibs/mingw64/bin/dlltool.exe"]
```

The MSVC toolchain, Linux and macOS should work as well (there is no platform-specific code)
but have not been tested yet.

## Command line

```sh
scantailor-cli scans/ out/
scantailor-cli --layout=2 --margins=5 --output-dpi=600 scans/*.tif out/
scantailor-cli --color-mode=color_grayscale --normalize-illumination scans/ out/
scantailor-cli --analyze-only --json scans/ out/
scantailor-cli --project=book.json --output-project=book.json
```

The inputs are files or directories (scanned in natural order: `page2` before `page10`),
followed by the output directory. Output files are named like upstream's: `scan.tif` gives
`scan.tif` for a single page and `scan_1L.tif`, `scan_2R.tif` for split spreads. An output
never overwrites its input.

The options follow upstream's `scantailor-cli` (`--layout`, `--deskew`, `--rotate`,
`--content-box`, `--margins-*`, `--alignment-*`, `--dpi`, `--output-dpi`, `--color-mode`,
`--threshold`, `--despeckle`, `--tiff-compression`, ...); `scantailor-cli --help` lists them.
Additions:

| Option | |
|---|---|
| `--accel auto\|cpu\|gpu` | Where image processing runs (see [GPU](#gpu)) |
| `-j, --jobs <n>` | Images processed at the same time (each is also processed in parallel) |
| `--project <file>`, `--output-project <file>` | Load and save a project: images, options, per-image and per-page settings, analysis results |
| `--analyze-only` | Run stages 1 to 5 and print what was found |
| `--json` | Machine-readable results |
| `--overlay-dir <dir>` | Write the analysis drawn over each input: page outlines (blue), content boxes (red), pages with margins (green) |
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
    {
      "path": "scans/002.tif",
      "overrides": { "split": { "type": "two_pages", "split": { "top": 0.5, "bottom": 0.5 } } },
      "pages": { "left": { "rotation": 0.5, "color_mode": "color_grayscale" } }
    }
  ]
}
```

A resolution can also be written as one number (`"dpi": 600`), margins as one number for all
sides, and a split line as one number for a vertical line.

## MCP server

`scantailor-mcp` speaks MCP over stdio (protocol revisions 2024-11-05 to 2025-11-25). It keeps
one project open and offers these tools:

| Tool | |
|---|---|
| `server_info` | Version, GPU in use (or why none), operation counters, project state |
| `new_project`, `open_project`, `save_project`, `get_project` | Create a project from files and directories, or open, save and show one |
| `set_options` | Change project options with a partial object (`null` resets a field) |
| `analyze` | Orientation, split, deskew and content detection; per page: rotation, skew confidence, content box |
| `list_pages`, `get_page` | Pages with their geometry, layout, settings and output file |
| `set_page`, `set_image` | Per-page rotation, content box, margins, color mode, threshold; per-image resolution, orientation, layout, manual split |
| `preview_page` | The page as it will be written, as an image, optionally zoomed into a region |
| `preview_analysis` | The input with the split, content boxes and page rectangles drawn over it |
| `process` | Write the output files |

Long operations (`analyze`, `process`) report progress notifications when the client asks for
them and stop when the request is cancelled. Tool calls run one at a time; pings are answered
while they run. Errors are tool results with `isError`, so that the agent can correct itself.

Register it as a stdio server. In Claude Code:

```sh
claude mcp add scantailor -- C:/path/to/scantailor-mcp.exe --allow-dir D:/scans
```

In Claude Desktop (`claude_desktop_config.json`) or other clients:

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
`--allow-dir <dir>` (repeatable) and `-v`. Logs go to stderr.

**`--allow-dir` is recommended**: the tools read images and project files and write output
files and projects at paths chosen by the agent. With `--allow-dir`, only paths inside the
given directories are accepted. The check is on the path as written (`.` and `..` resolved),
not on where symbolic links point.

A typical session: `new_project` → `analyze` → `list_pages`, `preview_analysis` and
`preview_page` to check → `set_page` / `set_image` / `set_options` to correct → `process` →
`save_project`. Pages are named by the 0-based image index plus `L` or `R` for split spreads
(`0`, `3L`, `3R`).

## GPU

With `--accel auto` (the default) the GPU is used when one is available, and every GPU
operation falls back to the CPU if it fails (for instance on an image larger than the GPU's
buffer limit). `--accel gpu` fails when there is no GPU and runs every accelerated operation on
it; `--accel cpu` never touches it. `scantailor-cli --gpu-info` shows the adapter.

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

- the GUI;
- the detection of the folding line (`VertLineFinder`) in the split stage, so a spread is split
  at the whitespace;
- part of the content detection (`MaxWhitespaceFinder`-based trimming);
- dewarping, picture zones (so the mixed mode is rendered as color/grayscale) and fill zones;
- multi-page TIFF and PDF input (the first page of a TIFF is read) and CCITT G4 output;
- `--start-filter` / `--end-filter`.

Differences:

- 16 more [threshold methods](#threshold-methods), from scantailor-experimental.
- Deskew is measured on the analysis image at about 300 DPI instead of the full resolution.
- When several skew angles score the same, the middle one is taken.
- An off-by-one error of `removeAreasTouchingBorders` is fixed.
- Cutter lines that reach the edge of the image map exactly to the image edge.

## Debugging

- `SCANTAILOR_DEBUG_DIR=<dir>` makes the stages write their intermediate images there (like
  upstream's debug mode).
- `--overlay-dir` (CLI) and `preview_analysis` (MCP) show what the analysis found.
- `cargo run -p scantailor-core --example make_sample -- sample.png [dpi] [angle] [color]`
  writes a synthetic open book to try the pipeline on.

## License

GPL-3.0-or-later, like ScanTailor Universal, of which this is a derivative work: see
[LICENSE](LICENSE) and [NOTICE-ScanTailor.txt](NOTICE-ScanTailor.txt). ScanTailor was written by
Joseph Artsimovich; ScanTailor Universal is maintained by Alexander Trufanov and contributors.

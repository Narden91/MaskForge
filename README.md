<p align="center">
  <img src="logo.png" alt="MaskForge Logo" width="112" />
</p>

<h1 align="center">MaskForge — AutoCAD DXF to Binary BMP Converter</h1>

<p align="center">
  Pixel-accurate conversion of AutoCAD DXF drawings into uncompressed, strictly binary BMP exposure masks for UV synthesis and maskless lithography.
</p>

<p align="center">
  <img alt="Platform: Windows" src="https://img.shields.io/badge/platform-Windows%20x64-0078D6?style=flat-square" />
  <img alt="Rust GUI: Zero Crates" src="https://img.shields.io/badge/MaskForge%20GUI-Rust%20(0%20deps)-DEA584?style=flat-square" />
  <img alt="Python Toolkit: 3.10+" src="https://img.shields.io/badge/Python%20Toolkit-3.10%2B-3776AB?style=flat-square" />
  <img alt="Output: Uncompressed BI_RGB BMP" src="https://img.shields.io/badge/BMP-1%2F8%2F24--bit%20BI__RGB-2EA043?style=flat-square" />
</p>

---

## Why MaskForge Exists

Exporting bitmaps directly from AutoCAD routes vector shapes through display rasterizers that add anti-aliasing, intermediate gray edge halos, resampling, stroke thickness, or pixel-grid drift. For microscale square arrays on UV synthesis systems, those artifacts blur edges and round square corners inside the bitmap before exposure starts.

MaskForge bypasses display rendering and writes binary pixels directly from exact CAD coordinates:

```text
AutoCAD -> ASCII DXF -> MaskForge -> Uncompressed Binary BMP -> UV Synthesis Machine
```

Every exported BMP uses uncompressed Windows `BI_RGB` encoding (`1-bit`, `8-bit`, or `24-bit`), contains strictly two intensity values (`0` and `255`), and passes automatic on-disk read-back verification checking every pixel row for zero intermediate gray pixels.

---

## Key Capabilities

- **Exact integer square rasterization**: calculates integer `N × N` pixel boxes directly from absolute CAD coordinates (center-anchored, zero cumulative pitch drift across hundreds of thousands of squares).
- **Non-antialiased closed polygon fill**: fills rotated rectangles and arbitrary closed 2D polylines (such as exploded text labels) using exact pixel-center even-odd scanline evaluation, never bounding-box approximations.
- **Fast large-DXF loading**: streams `ENTITIES` directly and skips unreferenced anonymous `BLOCKS` left by un-purged AutoCAD `ARRAYRECT` edits — converting a 521 MB DXF (`639,620` squares) into a `7200 × 7200` BMP in **under 1 second** in Rust.
- **Two tools in one repository**:
  1. **MaskForge (`maskforge.exe`)** — standalone Windows desktop app (~736 KB, zero external Rust crates, no runtime install) with native drag-and-drop, Save As prompt, polarity inversion, bit-depth selector, on-disk binary verification, and a built-in **Nearest-Neighbor Pixel Inspector**.
  2. **Python Toolkit (`uv_mask_converter`)** — full CLI, `PySide6` side-by-side CAD/bitmap GUI, unit conversions (`nm`/`um`/`mm`/`cm`/`m`/`in`/`mil`), anisotropic pixel sizes, optical magnification, dimensional discretization reports, and connected-component BMP quality checks.

---

## 1. Quick Start — MaskForge (Windows Desktop App)

### Download Prebuilt Executable

Download `maskforge.exe` and `SHA256SUMS.txt` from the repository's **Releases** page and double-click `maskforge.exe` (no installation or runtime required).

### Desktop Usage

1. **Drag and drop** one or more `.dxf` files onto the MaskForge window (or click **Choose .dxf file...** / press `Ctrl+O`).
   - Valid `.dxf` drags show a blue **Release to convert** overlay and native copy cursor.
   - Non-`.dxf` drags show a red warning overlay and no-drop cursor.
   - Multiple dropped `.dxf` files queue sequentially (`[1/N]`).
2. Choose where to save the output `.bmp` in the native Windows **Save As** dialog.
3. Tune settings at any time:
   - **Polarity**: `White on Black` or `Black on White` (shortcut `I`).
   - **Bit depth**: `1-bit` monochrome, `8-bit` binary (`[0, 255]`), or `24-bit` RGB binary.
   - **More settings** (expandable): `CAD units / pixel`, `Border margin (px)`, and `Fill non-rectangular closed polygons`.
4. After export, MaskForge verifies every pixel row on disk (`Verified: 0 gray px [0, 255]`). Click **Inspect Pixels** (or click the preview / press `P`) to open the built-in **Nearest-Neighbor Pixel Inspector** (`0.05×`–`64×` zoom, pixel grid `G`, pan/drag, live `Pixel (x, y) = 0 / 255` readout).

### MaskForge CLI Mode

```powershell
# Convert a DXF headlessly with custom settings
.\maskforge.exe --cli drawing.dxf mask.bmp --bpp 8 --margin 3 --px 1.0

# Invert polarity (black shapes on white background) and export 1-bit monochrome
.\maskforge.exe --cli drawing.dxf mask_1bit.bmp --bpp 1 --invert

# Show all CLI flags
.\maskforge.exe --help
```

---

## 2. Quick Start — Python Toolkit & Quality Analysis

Use the Python package when you need multi-layer filtering, `ezdxf` binary/complex block resolution, explicit CAD unit conversion, optical magnification, dimensional discretization reports, or automated connected-component BMP comparisons.

### Installation

Requires Python 3.10–3.13 and [`uv`](https://docs.astral.sh/uv/) (or `pip`):

```powershell
uv venv --python 3.12 .venv
uv pip install --python .venv\Scripts\python.exe -e ".[dev]"
```

### Python CLI & PySide6 GUI

```powershell
# Launch the PySide6 desktop app (side-by-side CAD vector & nearest-neighbor bitmap views)
.venv\Scripts\python.exe -m uv_mask_converter.main gui

# Inspect DXF metadata, $INSUNITS, $UCSORG, layers, and entity counts
.venv\Scripts\python.exe -m uv_mask_converter.main inspect drawing.dxf

# Convert DXF to uncompressed BMP + save sidecar JSON config and QA report
.venv\Scripts\python.exe -m uv_mask_converter.main convert drawing.dxf `
  -o mask_8bit.bmp --width 7200 --height 7200 --pixel-size-x 1.0 --cad-unit um `
  --origin-mode bbox_min --margin-x 3 --margin-y 3 --bit-depth 8

# Run pixel-level connected-component QA on any BMP
.venv\Scripts\python.exe -m uv_mask_converter.main analyze mask_8bit.bmp

# Compare a prior AutoCAD BMP export against a MaskForge BMP
.venv\Scripts\python.exe -m uv_mask_converter.main compare autocad_export.bmp mask_8bit.bmp
```

---

## Why Windows Photos Makes Binary BMPs Look Blurry

When you zoom into small features (such as `3 × 3`-pixel squares) in **Windows Photos** or a web browser, the viewer applies bicubic interpolation on screen. That display filter creates gray edge ramps, center intensity dips, and faint ghost ripples even on a `1-bit` monochrome BMP that physically stores only `0` and `1`.

To inspect true pixel boundaries without viewer smoothing:

- Click **Inspect Pixels** inside MaskForge (uses exact integer nearest-neighbor lookup).
- Or open the BMP in **Microsoft Paint** (`View -> Gridlines` at 800% zoom) or **ImageJ / Fiji**.

---

## Verified Benchmarks & Accuracy

Measured on two large AutoCAD 2018+ ASCII DXF microscale square-array masks (`1 CAD unit = 1 pixel`, margins `3` and `5` px):

| Test Input | Input Size | Output BMP | Rust Time | Gray Pixels (On Disk) | Connected Components | Perfect Squares | Measured Pitch | Rust vs Python Pixel Diff |
|---|---:|---|---:|---:|---:|---:|---|---:|
| 800×800 array + digit `3` cutout | 521 MB | `7200×7200`, 8-bit (`51.8 MB`) | `0.92 s` | `0` (`[0, 255]`) | `639,621` | `639,620 / 639,620` (`3×3` px) | `9 × 9` px | `0 / 51,840,000` |
| 480×480 array + digit `5` cutout | 387 MB | `7200×7200`, 1-bit (`6.5 MB`) | `0.50 s` | `0` (`[0, 255]`) | `230,257` | `230,256 / 230,256` (`5×5` px) | `15 × 15` px | `0 / 51,840,000` |

Every square has exact area (`9` or `25` px), aspect ratio `1.0`, occupancy `1.0`, all 4 corners intact, and `0.0000` positional drift.

---

## AutoCAD Preparation (`EXPLODE` & `PURGE`)

Both converters support closed `LWPOLYLINE`, closed 2D `POLYLINE`, `INSERT`, `MINSERT`, and nested blocks. If an AutoCAD associative `ARRAYRECT` object exports as an empty proxy block, prepare a copy in AutoCAD:

1. Save a **copy** of your master `.dwg` file.
2. Run `EXPLODE` on the array until individual closed `LWPOLYLINE` entities remain.
3. Run `PURGE` -> **Purge All** to strip orphaned anonymous `*U` blocks (often shrinks DXF file size by 60–80%).
4. Save as **AutoCAD 2018 ASCII DXF (`.dxf`)**.

---

## Building From Source & Publishing Releases

### Build MaskForge (Rust, Windows x64)

Requires Rust (`x86_64-pc-windows-msvc`) and Windows SDK (`rc.exe`, included with Visual Studio Build Tools). No internet access or external crates are needed:

```powershell
cd rust_gui
cargo test --offline
cargo build --release --offline
# Output binary: rust_gui\target\release\maskforge.exe (~736 KB)
```

If you replace `logo.png` in the repository root, regenerate the embedded Windows icon and header texture before building:

```powershell
.venv\Scripts\python.exe rust_gui\assets\generate_assets.py
```

### Run Python Automated Tests

```powershell
.venv\Scripts\pytest.exe tests/ -q --tb=short -x
```

### Automated GitHub Releases

Pushing a version tag (for example `v0.1.0`) triggers [`.github/workflows/release.yml`](.github/workflows/release.yml) on `windows-latest`, which runs `cargo test --offline`, compiles `maskforge.exe`, generates `SHA256SUMS.txt`, and publishes both assets to the GitHub Release automatically.

---

## Repository Structure

```text
.
├── logo.png                          # Brand mark source asset
├── pyproject.toml                    # Python package configuration
├── requirements.txt                  # Pinned Python dependencies
├── .github/workflows/release.yml     # Automated Windows maskforge.exe release build
├── rust_gui/                         # MaskForge native Windows app (0 external crates)
│   ├── Cargo.toml
│   ├── build.rs                      # Compiles Windows .rc icon & PerMonitorV2 manifest
│   ├── assets/                       # maskforge.ico, logo_96.bgra, manifest, generator
│   ├── src/
│   │   ├── main.rs                   # Win32 window loop, CLI mode, worker coordination
│   │   ├── dxf_bmp.rs                # Streaming DXF reader, binary rasterizer, BMP writer
│   │   ├── drop_target.rs            # Native OLE IDropTarget + multi-file drop filter
│   │   ├── inspector.rs              # Exact nearest-neighbor Pixel Inspector window
│   │   ├── ui.rs                     # Double-buffered HiDPI dark GDI renderer
│   │   └── win32_ffi.rs              # Minimal Win32/OLE/DWM FFI declarations
│   └── tests/maskforge_tests.rs      # Rust integration tests
├── uv_mask_converter/                # Python conversion, QA, CLI, and PySide6 GUI
│   ├── cad_reader.py
│   ├── config.py
│   ├── geometry_validation.py
│   ├── rasterizer.py
│   ├── bmp_exporter.py
│   ├── image_analysis.py
│   ├── gui.py
│   └── main.py
└── tests/                            # Pytest suite
```

---

## Scientific & Technical Limitations

Keep three independent error sources separate when evaluating exposed UV samples:

1. **Digital rasterization error**: eliminated by direct integer-box and non-antialiased scanline rasterization (`0` gray pixels verified on disk).
2. **Hardware spatial-resolution limits**: physical feature sizes or pitches that are not integer multiples of the UV machine's effective projected pixel size incur unavoidable grid discretization error (reported explicitly by `geometry_validation.py`). Increasing pixel count beyond the machine's native resolution does not produce subpixel physical accuracy.
3. **Optical and photochemical effects**: diffraction, point spread function, defocus, optical aberrations, UV dose distribution, and resist kinetics can still round physical corners on the substrate even with a mathematically exact binary BMP. Optical proximity correction and corner compensation are intentionally excluded unless backed by experimental calibration data.

Current CAD entity scope:

- Open polylines, polyline arc bulges, `CIRCLE`, `ARC`, `SPLINE`, `HATCH`, `LINE`, and `TEXT`/`MTEXT` are skipped and counted explicitly rather than silently approximated.
- MaskForge (`rust_gui`) reads ASCII DXF files; use the Python converter (`ezdxf`) for binary DXF files or complex OCS extrusions.

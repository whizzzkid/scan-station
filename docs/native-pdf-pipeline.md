# Native PDF Pipeline (Design)

> **Status:** Phase 1 implemented as the opt-in `engine = "native"` (`SCAN_ENGINE=native`); the default is still
> `sane-scan-pdf`. Next: Phase 2 device validation on the ScanSnap S1500.

## 🎯 Goal

Shrink the runtime image from **~107MB compressed / ~465MB on disk** toward **<50MB compressed** by replacing the
shell PDF toolchain behind `sane-scan-pdf` with code in `scan-station`, while keeping scan output equivalent.

## 📦 Where the size goes today

Measured inside the arm64 image (`dpkg-query` installed sizes, `du`):

| Group | Used for | ≈ On disk |
|---|---|---|
| ImageMagick (+ `libxml2` → `libicu` 36MB, AVIF/HEIF/x265 codecs ~13MB, X11, glib) | blank-page %, optional brightness/contrast | ~85MB |
| Ghostscript (`libgs` 21.6MB, URW fonts 15.5MB) | `ps2pdf` | ~40MB |
| SANE + scanbd + udev | scanning, button daemon | ~36MB |
| netpbm (whole suite) | `pnmtops` only | 24MB |
| poppler + NSS/gnutls | `pdfunite` | ~15MB |
| Debian `bookworm-slim` base | libc, coreutils, bash, apt, perl-base | ~80MB (~28MB compressed) |
| `scan-station` + `discover-scanner` | | 4MB |

About 165MB of that exists only to turn PNM pages into one PDF.

## 🔁 Current vs proposed pipeline

```mermaid
flowchart LR
  subgraph Today
    A1["scanbd button"] --> B1["scan-station scan"]
    B1 --> C1["sane-scan-pdf (bash)"]
    C1 --> D1["scanadf → page-N.pnm"]
    D1 --> E1["scan_perpage:<br/>convert (blank %)<br/>pnmtops → ps2pdf"]
    E1 --> F1["pdfunite"]
    F1 --> G1["lopdf reorient"]
  end
  subgraph Proposed
    A2["scanbd button"] --> B2["scan-station scan"]
    B2 --> D2["scanimage --batch → page-N.pnm"]
    D2 --> E2["Rust: blank check,<br/>JPEG / Flate encode"]
    E2 --> F2["Rust: lopdf writer<br/>(order + rotation applied once)"]
  end
```

## 🧩 What `sane-scan-pdf` does for us (pinned `019e95c`)

With the flags `scan.rs` passes (`-v -d -x <vendor> -r <dpi> --mode <mode> --skip-empty-pages --crop`):

1. `scanadf` with `--source "ADF Duplex"`, `--resolution`, `--mode`, and for `--crop`: `--swcrop=yes --ald=yes
   -x 9999 -y 9999` (Fujitsu driver options), writing `scan-%04d` PNM pages.
2. Per page (`scan_perpage`):
   - **Blank detection:** `convert -fuzz 0% -negate -threshold 0 -negate -format %[fx:100*mean]` gives the
     percentage of pure-white pixels; pages above `WHITE_THRESHOLD` (99.8) are dropped.
   - **PDF conversion:** `pnmtops -imagewidth/-imageheight` (or `-equalpixels -dpi` when cropping) then `ps2pdf
     -dEPSCrop`.
   - Unpaper, OCR (`tesseract`), and brightness/contrast are off in our invocation.
3. `pdfunite` concatenates the pages in glob order.

Everything in step 2–3 is a pixel loop and a PDF writer: a good fit for Rust.

## 🛠️ Proposed design

### Scanning

- Call **`scanimage --batch=<dir>/page-%04d.pnm --format=pnm`** directly (already in `sane-utils`). This also drops
  the hack that extracts `scanadf` from the `sane` package.
- Driver options become config, defaulting to today's Fujitsu behavior:

  ```toml
  [scan]
  source = "ADF Duplex"
  driver_options = ["--swcrop=yes", "--ald=yes", "-x", "9999", "-y", "9999"]
  ```

- `scanimage` exits with status 7 (`SANE_STATUS_NO_DOCS`) when the feeder empties after ≥1 page. Treat that as
  success when pages exist and as "feeder empty" otherwise.

### Per-page processing (new `pipeline.rs`)

- **PNM reader:** hand-rolled P4/P5/P6 header parse (no crate). Streams rows; never needs more than one page.
- **Blank detection:** count pixels where every channel is at max value. That matches `-threshold 0` semantics:
  anything not pure white counts as ink. Skip the page when `white% > white_threshold` (default 99.8, configurable).
- **Encoding:**

  | Mode | Encoding | Crate |
  |---|---|---|
  | Color / Gray | JPEG (`DCTDecode`), quality configurable (default 85) | `jpeg-encoder` (pure Rust, no deps) |
  | Lineart (1-bit) | `FlateDecode` of packed bits | `flate2` (already pulled in by `lopdf`) |

- **Page geometry:** MediaBox = pixel size × 72 / DPI, which reproduces `-equalpixels -dpi` (crop mode).

### PDF assembly

- Build one `lopdf::Document` with an image XObject + content stream per page.
- Apply `page_order` while inserting and set `/Rotate` per page, so the current post-scan `pdf::reorient` rewrite
  disappears for native output (keep it for the legacy engine).

### Rollout

1. ✅ **Phase 1:** add `scan.engine = "native" | "sane-scan-pdf"` (default `sane-scan-pdf`). Native path with unit tests
   on synthetic PNMs (blank, near-blank, color, lineart), plus a CI smoke test using `scanimage`'s `test` backend
   (`-d test`) to exercise real `scanimage --batch` output in the image.
2. **Phase 2:** device validation on the ScanSnap S1500: duplex stack, blank back sides, crop, all three modes.
   Compare file size and visual quality against `ps2pdf` output for the same pages.
3. **Phase 3:** flip the default to `native`; drop `imagemagick`, `ghostscript`, `netpbm`, `poppler-utils`, `bc`,
   `units`, `time`, `git` (fetch) and `sane-scan-pdf` from the Dockerfile. Measure and record the image size.
4. **Phase 4 (optional):** evaluate an Alpine base (requires `sane-backends` and `scanbd`; check package
   availability first) and pruning unused `libsane` backends (~14MB) via a build arg.

## 📏 Expected size (estimate; to be measured in phase 3)

Remaining runtime: Debian slim base, `sane-utils` + `libsane1`, `scanbd`, `udev`, `usbutils`, `ca-certificates`,
`tzdata`, `util-linux`, plus a ~4.5MB `scan-station`. Rough estimate: **~40–45MB compressed / ~150MB on disk** on
Debian. Under 50MB *on disk* needs phase 4.

## 🧪 Phase 1 notes

- **Binary size:** `scan-station --features all-backends` release grew by ~65KB (3,019,792 → 3,086,752 bytes,
  macOS arm64) for `jpeg-encoder`; `flate2` was already linked through `lopdf`.
- **Memory:** blank detection and encoding each stream the page file row by row; `jpeg-encoder` pulls rows on
  demand (one 8- or 16-row MCU band buffered), so peak memory is about one band plus the compressed output.
- **CI:** SANE's `test` backend with `--source "Automatic Document Feeder"` emits 10 pages and then reports an empty
  feeder (`scanimage` exits 0), so the smoke test needs no `--batch-count`. Its `test` device has no Lineart mode;
  `--mode Gray --depth=1` produces the same P4 output.
- **Input formats:** P4, P5, and P6 with any maxval up to 65535 (16-bit samples are scaled to 8-bit for JPEG).

## ⚠️ Risks

- **Memory on SBCs:** a 600 DPI color letter page is ~5100×6600×3 ≈ 100MB raw. Encode streaming (row by row) and
  never hold more than one decoded page.
- **Quality / size parity:** `ps2pdf` picks DCT vs Flate per image; a fixed JPEG quality may produce larger or
  blurrier pages. Phase 2 compares both.
- **Driver differences:** `scanadf` and `scanimage --batch` differ slightly in end-of-feed handling; phase 1's
  `test`-backend smoke test plus phase 2 cover this.
- **Feature loss:** OCR (`--ocr`) and `unpaper` are not used today and are out of scope; document that they would need
  the legacy engine.

## ✅ Decisions

- **Legacy engine:** remove `sane-scan-pdf` in Phase 3, together with ImageMagick, Ghostscript, netpbm, and poppler.
  There is no "full" image variant. OCR and `unpaper` stay unsupported.
- **JPEG quality:** default 85, configurable via `[scan] jpeg_quality` / `SCAN_JPEG_QUALITY`.

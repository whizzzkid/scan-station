# Scan-Station Architecture

## Overview

`scan-station` is a headless document scanning server designed to run on resource-constrained single-board computers
(Raspberry Pi, DietPi). It detects a physical scanner button press, produces a PDF, and uploads it to one or more
configured backends in parallel.

## System Flow

```mermaid
flowchart TD
    Scanner["USB Scanner (ScanSnap)"] -->|"button press"| Scanbd["scanbd daemon"]
    Scanbd -->|"execle() trigger"| Trigger["/etc/scanbd/scripts/scan-station"]
    Trigger -->|"sources /run/scan-station.env"| CLI["scan-station scan"]
    CLI -->|"validates backends, runs scan engine"| Engine{"scan.engine"}
    Engine -->|"sane-scan-pdf (default):<br/>script, then lopdf reorient"| TempPDF["/tmp/scan-station/*.pdf"]
    Engine -->|"native: scanimage --batch,<br/>blank check, JPEG/Flate, lopdf"| TempPDF
    TempPDF -->|"Uploader::upload_all (JoinSet)"| FS["Filesystem (/scans/)"]
    TempPDF -->|"Uploader::upload_all (JoinSet)"| Papra["Papra API"]
    TempPDF -->|"Uploader::upload_all (JoinSet)"| Paperless["Paperless-NGX API"]
    TempPDF -->|"Uploader::upload_all (JoinSet)"| S3["S3 / MinIO"]
    TempPDF -->|"Uploader::upload_all (JoinSet)"| GDrive["Google Drive"]
```

## Container Startup

```mermaid
flowchart LR
    Start["/usr/local/bin/start-scanbd"] -->|"umask 077 export -p"| EnvFile["/run/scan-station.env"]
    Start -->|"runs once"| Discover["discover-scanner"]
    Discover -->|"writes <vendor>.conf"| Conf["/etc/sane.d/ & /etc/scanbd/"]
    Start -->|"exec foreground"| Scanbd["scanbd -d1 -f"]
    Scanbd -->|"polls buttons"| Scanner["USB Scanner"]
```

1. `start-scanbd` persists container environment variables to `/run/scan-station.env` (`0600`) because upstream
   `scanbd` invokes action scripts via `execle()` with a stripped environment (`PATH`, `PWD`, `USER`, `HOME`,
   `SCANBD_DEVICE`, `SCANBD_ACTION`).
2. `discover-scanner` runs once at container start:
   - Resolves vendor via `--vendor` -> `SCAN_VENDOR` -> `[scan] vendor` in `/etc/scan-station/config.toml` -> `fujitsu`
   - Calls `lsusb` to find the matching scanner's 4-digit hex `VID:PID`
   - Writes `usb 0x<vid> 0x<pid>` to `/etc/sane.d/<vendor>.conf` and `/etc/scanbd/<vendor>.conf`
3. `scanbd` runs in the foreground (`-d1 -f`):
   - Polls the scanner for button presses
   - On button press, executes `/etc/scanbd/scripts/scan-station`, which sources `/run/scan-station.env` and `exec`s
     `scan-station scan`

## Binaries

The project produces two binaries from a Cargo workspace:

### `discover-scanner` (~500KB)

Standalone, synchronous binary. No async runtime, no HTTP, no TLS. Dependencies: `clap` only.

```text
discover-scanner [--vendor NAME] [--config PATH] [--sane-conf-dir PATH] [--scanbd-conf-dir PATH]
```

### `scan-station` (~1-4MB depending on features)

Async (`tokio`) binary with compile-time feature-gated upload backends.

```text
scan-station [--config PATH] [-v...] <COMMAND>
  scan       Validate backends, scan document, upload to all backends
  upload     Upload an existing file to all configured backends
  validate   Test config and backend connectivity
```

If a primary backend fails during `scan` and no `[[fallback_backends]]` entry accepts the file, `scan-station`
preserves the temporary PDF in `tmp_dir` and logs a retry command (`scan-station upload <path>`) instead of deleting
the scanned document.

## Workspace Layout

```text
scan-station/
  Cargo.toml                    # [workspace] root
  crates/
    discover-scanner/           # Standalone tiny binary
      Cargo.toml                #   deps: clap only
      src/main.rs
    scan-station/               # Main binary with feature-gated backends
      Cargo.toml                #   deps: core + optional per-backend
      src/
        main.rs                 # CLI entry point + lifecycle
        cli.rs                  # clap subcommand definitions
        lib.rs                  # Library root
        config.rs               # TOML config + ${ENV_VAR} substitution + validation
        error.rs                # ScanStationError enum
        scan.rs                 # Engine dispatch; legacy engine shells out to sane-scan-pdf
        pdf.rs                  # Lossless rotate / page-order fix-up for the legacy engine (lopdf)
        pipeline.rs             # Native engine: scanimage --batch, PNM parse, blank check, PDF build
        backends/
          mod.rs                # Backend trait + Uploader orchestrator + factory
          filesystem.rs         # Atomic temp copy + rename
          papra.rs              # HTTP POST multipart (feature: papra)
          paperless.rs          # HTTP POST multipart (feature: paperless)
          s3.rs                 # HTTP PUT + SigV4 (feature: s3)
          gdrive.rs             # HTTP POST + JWT auth (feature: gdrive)
```

## Backend Trait

Every upload backend implements the same trait:

```rust
#[async_trait]
pub trait Backend: Send + Sync {
    fn name(&self) -> &str;
    async fn upload(&self, path: &Path) -> Result<()>;
    async fn validate(&self) -> Result<()> { Ok(()) }
}
```

The `Uploader` orchestrator:

- Instantiates and validates backend configurations before starting a physical scan
- Dispatches uploads to all backends in parallel via `tokio::task::JoinSet`
- Isolates errors so one backend failure does not block others
- Supports per-backend retry with configurable attempts and delay (default: 2 retries, 2s apart)
- Runs `[[fallback_backends]]` only when a primary backend still fails after its retries

## Feature Flags

Backends are compile-time feature flags on the `scan-station` crate:

| Feature | Backends | Extra deps |
|---------|----------|------------|
| `filesystem` (default) | Filesystem | none |
| `papra` | Papra | `reqwest` |
| `paperless` | Paperless-NGX | `reqwest` |
| `s3` | S3 / MinIO | `reqwest`, `hmac`, `sha2`, `hex` |
| `gdrive` | Google Drive | `reqwest`, `jsonwebtoken`, `serde_json` |
| `http-backends` | `papra` + `paperless` | |
| `cloud-backends` | `s3` + `gdrive` | |
| `all-backends` | everything | |

No cloud SDKs are used. Every backend is a raw HTTP request with connect and request timeouts. S3 uses hand-rolled
`SigV4` signing supporting both virtual-hosted AWS S3 and path-style custom endpoints (MinIO). Google Drive uses RS256
JWT service-account token exchange with in-memory token caching.

## Configuration

Configuration resolves across four layers (later layers win):

1. **Built-in defaults** — Fujitsu, 300 DPI, Color, `/scans`
2. **TOML file** (`/etc/scan-station/config.toml`) with `${ENV_VAR}` resolved on parsed `toml::Value::String` nodes
3. **`SCAN_*` environment overrides** — `SCAN_VENDOR`, `SCAN_DPI`, `SCAN_MODE`, `SCAN_FILE_PREFIX`, `SCAN_DATE_FORMAT`,
   `SCAN_PROGRAM`, `SCAN_TMP_DIR`, `SCAN_ROTATE`, `SCAN_PAGE_ORDER`, `SCAN_OUTPUT_DIR`, and for the native engine
   `SCAN_ENGINE`, `SCAN_SOURCE`, `SCAN_DRIVER_OPTIONS`, `SCAN_WHITE_THRESHOLD`, `SCAN_JPEG_QUALITY`,
   `SCAN_SCANIMAGE_PROGRAM`
4. **CLI flags** — `--vendor`, `--dpi`, `--mode`

```toml
[scan]
vendor = "fujitsu"
dpi = 300
mode = "Color"
file_prefix = "scan"

[[backends]]
type = "filesystem"
path = "/scans"

[[backends]]
type = "papra"
api_url = "https://papra.example.com"
api_key = "${PAPRA_API_KEY}"          # resolved from environment
organization_id = "org-123"
```

Backends use `[[backends]]` (TOML array of tables) so multiple instances of the same backend type can run side by side.

## Scan Engines

`[scan] engine` picks how the PDF is produced. Both write to the same temp path, so upload and fallback logic is shared.

| Engine | Pipeline | Orientation |
|---|---|---|
| `sane-scan-pdf` (default) | `scanadf` → ImageMagick blank check → `pnmtops` → `ps2pdf` → `pdfunite` | `pdf::reorient` rewrites the PDF |
| `native` (preview) | `scanimage --batch` → `pipeline.rs` (PNM parse, blank check, JPEG/Flate, `lopdf`) | applied at assembly |

The native engine streams each page twice from disk (blank check, then encode) and never holds a decoded page in
memory. `scanimage` exit status 7 (`SANE_STATUS_NO_DOCS`) ends the batch; with no pages written it means the feeder
was empty. See [native-pdf-pipeline.md](native-pdf-pipeline.md) for the design and rollout phases.

## Docker Deployment

Zero-config (filesystem only, env vars):

```yaml
services:
  scanner:
    image: ghcr.io/whizzzkid/scan-station:latest
    privileged: true
    environment:
      - TZ=America/Edmonton
      - SCAN_DPI=300
    volumes:
      - /ingest:/scans
      - /var/run/dbus:/var/run/dbus
```

Multi-backend (mount a TOML config):

```yaml
services:
  scanner:
    image: ghcr.io/whizzzkid/scan-station:latest
    privileged: true
    environment:
      - TZ=America/Edmonton
      - PAPRA_API_KEY=${PAPRA_API_KEY}
    volumes:
      - /ingest:/scans
      - ./config.toml:/etc/scan-station/config.toml:ro
      - /var/run/dbus:/var/run/dbus
```

See the [example/](../example/) folder for a complete ready-to-copy setup.

The image is a multi-stage build:

- **Builder stage**: `rust:1.94.0-slim-bookworm` compiles both release binaries
- **Runtime stage**: `debian:bookworm-slim` with only scanning runtime packages (`bc`, `ca-certificates`, `ghostscript`,
  `imagemagick`, `netpbm`, `poppler-utils`, `sane-utils`, `scanadf`, `scanbd`, `time`, `tzdata`, `units`, `usbutils`,
  `util-linux`)

## Adding a New Backend

See [docs/adding-backends.md](adding-backends.md) for the full guide.

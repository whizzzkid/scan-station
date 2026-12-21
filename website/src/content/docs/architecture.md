---
title: Architecture
description: System architecture of scan-station including SANE, scanbd, DBus socket forwarding, detached background upload lifecycle, and building from source.
---

`scan-station` is a headless document scanning server designed for resource-constrained single-board computers (Raspberry Pi, DietPi). It detects a physical scanner button press, produces a PDF, and uploads it to one or more configured backends in parallel.

## System Flow & Detached Upload Lifecycle

1. **Container Startup (`/usr/local/bin/start-scanbd`)**:
   - Persists container environment variables to `/run/scan-station.env` (`umask 077`, `export -p`) because upstream `scanbd` invokes action scripts via `execle()` with a stripped environment (`PATH`, `PWD`, `USER`, `HOME`, `SCANBD_DEVICE`, `SCANBD_ACTION`).
   - Runs `discover-scanner --watch -- stdbuf -oL scanbd -d1 -f`, which monitors `lsusb` for the configured scanner's USB bus/device address and `VID:PID`, writes `usb 0x<vid> 0x<pid>` to `/etc/sane.d/<vendor>.conf` and `/etc/scanbd/<vendor>.conf`, restricts `dll.conf` in both directories to `<vendor>`, ensures `/dev/bus/usb/<bus>/<dev>` exists, verifies SANE can open the device, and supervises `scanbd`.
   - Because `scanbd`'s `libudev` hotplug monitor does not receive host `udevd` netlink events inside a container, `discover-scanner --watch` automatically stops `scanbd` when the scanner sleeps/disconnects and restarts it once the scanner wakes up and passes the SANE readiness probe.
2. **Button Press**:
   - `scanbd` detects the physical button press and executes `/etc/scanbd/scripts/scan-station`.
   - The trigger script sources `/run/scan-station.env` and `exec`s `scan-station scan --background-upload`.
3. **Foreground Scan**:
   - `scan-station` validates all backends before starting the physical scan.
   - It shells out to `sane-scan-pdf`, writes the PDF to `/tmp/scan-station/`, and applies lossless page rotation (`180°`) and reordering (`reverse`) via `lopdf` without re-encoding image data.
4. **Detached Background Upload**:
   - `scanbd` waits for the trigger script to exit before polling the button again.
   - To free the button immediately, `--background-upload` spawns a detached `scan-station upload --remove <pdf>` child process and exits.
   - The child is reparented to PID 1, which is why running the container with `init: true` (`docker run --init`) is required to reap finished upload processes.
5. **Parallel Delivery & Fallbacks**:
   - `Uploader` dispatches uploads to all primary `[[backends]]` in parallel via `tokio::task::JoinSet`.
   - Each backend retries independently (`[backends.retry]`).
   - If any primary backend fails after its retries, `[[fallback_backends]]` are invoked. If no fallback accepts the file, the PDF is preserved in `tmp_dir` and a `scan-station upload <path>` retry command is logged.

## Workspace Layout

```text
scan-station/
  Cargo.toml                    # [workspace] root
  crates/
    discover-scanner/           # Standalone tiny binary (~500 KB, clap only)
      src/main.rs
    scan-station/               # Main binary with feature-gated backends (~1-4 MB)
      src/
        main.rs                 # CLI entry point + lifecycle
        cli.rs                  # clap subcommand definitions
        lib.rs                  # Library root
        config.rs               # TOML config + ${ENV_VAR} substitution + validation
        error.rs                # ScanStationError enum (thiserror)
        scan.rs                 # Shell out to sane-scan-pdf + reorient
        pdf.rs                  # Lossless /Rotate + page-order rewrite (lopdf)
        backends/
          mod.rs                # Backend trait + Uploader orchestrator + factory
          filesystem.rs         # Atomic temp copy + rename
          papra.rs              # HTTP POST multipart (feature: papra)
          paperless.rs          # HTTP POST multipart (feature: paperless)
          s3.rs                 # HTTP PUT + hand-rolled SigV4 (feature: s3)
          gdrive.rs             # HTTP POST + RS256 JWT auth (feature: gdrive)
```

## Feature Flags & Zero-SDK Design

No cloud SDKs are used. Every HTTP backend is a raw `reqwest` call with connect and request timeouts. S3 uses hand-rolled `SigV4` signing, and Google Drive uses RS256 JWT service-account token exchange with in-memory token caching.

| Feature Flag | Backends | Extra Dependencies |
|---|---|---|
| `filesystem` *(default)* | Filesystem | none |
| `papra` | Papra | `reqwest` |
| `paperless` | Paperless-NGX | `reqwest` |
| `s3` | S3 / MinIO | `reqwest`, `hmac`, `sha2`, `hex` |
| `gdrive` | Google Drive | `reqwest`, `jsonwebtoken`, `serde_json` |
| `http-backends` | `papra` + `paperless` | — |
| `cloud-backends` | `s3` + `gdrive` | — |
| `all-backends` | everything | — |

## Building from Source

```sh
# Default (filesystem backend only, ~1-2 MB)
cargo build --release -p scan-station

# All backends (~3-4 MB)
cargo build --release -p scan-station --features all-backends

# Only the backends you need
cargo build --release -p scan-station --features "filesystem,papra,s3"

# Discovery binary (~500 KB)
cargo build --release -p discover-scanner
```

The official multi-stage `Dockerfile` compiles both release binaries in `rust:1.94.0-slim-bookworm` and copies them into `debian:bookworm-slim` with only the required SANE and PDF runtime tools.

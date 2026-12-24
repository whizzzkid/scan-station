---
title: CLI Reference
description: Command-line reference for scan-station (scan, upload, validate) and discover-scanner binaries.
---

`scan-station` ships two Rust binaries that can be used inside Docker or standalone on any Linux host with SANE installed.

## `scan-station`

```text
scan-station [--config PATH] [-v...] <COMMAND>
```

### Global Flags

| Flag | Default | Description |
|---|---|---|
| `-c, --config <PATH>` | `/etc/scan-station/config.toml` | Path to TOML configuration file |
| `-v, --verbose` | `0` | Increase log verbosity (`-v`, `-vv`, `-vvv`) |
| `-V, --version` | — | Print version |
| `-h, --help` | — | Print help |

### `scan-station scan`

Validates backends, invokes `sane-scan-pdf`, applies lossless page rotation/reordering, and uploads to all configured backends.

```sh
# Scan and upload synchronously
scan-station --config config.toml scan

# Scan with per-invocation overrides
scan-station --config config.toml scan --dpi 600 --mode Gray --vendor fujitsu

# Scan to temp PDF without uploading
scan-station --config config.toml scan --no-upload

# Return as soon as the PDF exists; upload in a detached `upload --remove` process
# (used by /etc/scanbd/scripts/scan-station on button press)
scan-station --config config.toml scan --background-upload
```

| Flag | Description |
|---|---|
| `--vendor <NAME>` | Override SANE backend vendor |
| `--dpi <DPI>` | Override scan resolution (DPI) |
| `--mode <MODE>` | Override color mode (`Color`, `Gray`, `Lineart`) |
| `--no-upload` | Skip upload after scanning (keep PDF only) |
| `--background-upload` | Return immediately once the PDF is produced and upload from a detached `upload --remove` child process (conflicts with `--no-upload`) |

### `scan-station upload`

Uploads an existing PDF file to all configured backends (useful for retrying preserved scans in `/tmp/scan-station/`).

```sh
# Upload an existing PDF
scan-station --config config.toml upload /tmp/scan-station/scan-2026-12-08-001200-123.pdf

# Upload and delete the local file once safely stored
scan-station --config config.toml upload --remove /tmp/scan-station/scan-2026-12-08-001200-123.pdf
```

> **Note:** `scan-station upload` re-sends to **every** configured backend, including ones that already succeeded. Papra treats duplicates as success and Paperless rejects duplicates, whereas S3 overwrites and Google Drive stores a second copy.

### `scan-station validate`

Validates configuration syntax, resolves `${ENV_VAR}` placeholders, and tests connectivity/permissions for all primary `[[backends]]` and `[[fallback_backends]]`.

```sh
scan-station --config config.toml validate
```

---

## `discover-scanner`

Tiny (~500 KB) synchronous binary that detects USB scanners via `lsusb` and writes SANE and `scanbd` device configuration files.

```text
discover-scanner [--vendor NAME] [--usb-match MATCH] [--config PATH] [--sane-conf-dir PATH] [--scanbd-conf-dir PATH] [--watch [--poll-interval SECS] [--settle-delay SECS] -- COMMAND...]
```

| Flag | Default | Description |
|---|---|---|
| `--vendor <NAME>` | `SCAN_VENDOR` → `[scan] vendor` → `fujitsu` | SANE backend name (`<vendor>.conf`) |
| `--usb-match <MATCH>` | `SCAN_USB_MATCH` → `[scan] usb_match` → `vendor` | `lsusb` matcher: description substring or `vvvv[:pppp]` |
| `--config <PATH>` | `/etc/scan-station/config.toml` | Optional TOML config file to read `[scan]` values |
| `--sane-conf-dir <PATH>` | `/etc/sane.d` | Target directory for SANE config |
| `--scanbd-conf-dir <PATH>` | `/etc/scanbd` | Target directory for `scanbd` config |
| `--watch` | `false` | Continuously watch for scanner sleep/wake/reconnect events and supervise the command given after `--` |
| `--poll-interval <SECS>` | `2` | USB polling interval in seconds when `--watch` is enabled |
| `--settle-delay <SECS>` | `1` | Seconds to wait after a scanner wakes/reconnects before starting the supervised command |

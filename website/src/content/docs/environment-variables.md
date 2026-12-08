---
title: Environment Variables
description: Complete reference for all SCAN_* environment variables supported by scan-station and discover-scanner.
---

Customize `scan-station` and `discover-scanner` without editing a `config.toml` file, or override specific `[scan]` settings in an existing `config.toml`.

> **Upgrading from v1?** Lowercase environment variables (`vendor`, `dpi`, `mode`, `file_prefix`, `date_format`) are ignored in v2. Use the uppercase `SCAN_*` names below.

## Reference Table

| Variable | Default | TOML Equivalent | Description |
|---|---|---|---|
| `SCAN_VENDOR` | `fujitsu` | `[scan] vendor` | SANE backend name used by both `discover-scanner` and `sane-scan-pdf` (e.g., `fujitsu`, `canon_dr`, `epsonds`, `epjitsu`). |
| `SCAN_USB_MATCH` | *(value of `vendor`)* | `[scan] usb_match` | `discover-scanner` `lsusb` matcher: case-insensitive description substring (e.g., `"Canon Electronics"`) or USB ID (`vvvv` or `vvvv:pppp`). |
| `SCAN_DPI` | `300` | `[scan] dpi` | Scan resolution in DPI (positive integer, e.g., `150`, `300`, `600`). |
| `SCAN_MODE` | `Color` | `[scan] mode` | Color mode: `Color`, `Gray`, or `Lineart`. |
| `SCAN_FILE_PREFIX` | `scan` | `[scan] file_prefix` | Filename prefix for generated PDFs. |
| `SCAN_DATE_FORMAT` | `%Y-%m-%d-%H%M%S-%3f` | `[scan] date_format` | Chrono `strftime` timestamp format appended after `file_prefix`. |
| `SCAN_OUTPUT_DIR` | `/scans` | `[[backends]] path` | Output directory for the single-directory filesystem backend. |
| `SCAN_PROGRAM` | `/app/sane-scan-pdf/scan` | `[scan] scan_program` | Path to the scan engine executable. |
| `SCAN_TMP_DIR` | `/tmp/scan-station` | `[scan] tmp_dir` | Temporary directory for in-flight scans and preserved failed uploads. |
| `SCAN_ROTATE` | `180` | `[scan] rotate` | Clockwise lossless page rotation in degrees: `0`, `90`, `180`, or `270`. |
| `SCAN_PAGE_ORDER` | `reverse` | `[scan] page_order` | Page ordering applied to the finished PDF: `normal` (feed order) or `reverse`. |

## Example Docker Compose Configuration

```yaml
services:
  scanner:
    image: ghcr.io/whizzzkid/scan-station:latest
    init: true
    privileged: true
    environment:
      - TZ=America/Edmonton
      - SCAN_VENDOR=fujitsu
      - SCAN_DPI=600
      - SCAN_MODE=Gray
      - SCAN_FILE_PREFIX=invoice
      - SCAN_DATE_FORMAT=%Y-%m-%d-%H%M%S-%3f
      - SCAN_OUTPUT_DIR=/scans
      - SCAN_ROTATE=180
      - SCAN_PAGE_ORDER=reverse
    volumes:
      - /ingest:/scans
      - /var/run/dbus:/var/run/dbus
```

## Notes on Page Orientation (`SCAN_ROTATE` & `SCAN_PAGE_ORDER`)

ADF duplex scanners like the Fujitsu ScanSnap S1500 typically feed sheets face/top-flipped, producing pages that are upside down with the last sheet's back side first. `scan-station` v2 defaults to `SCAN_ROTATE=180` and `SCAN_PAGE_ORDER=reverse` and applies both losslessly via `lopdf` (`/Rotate` dictionary + page tree reordering) without re-encoding image data.

Set `SCAN_ROTATE=0` and `SCAN_PAGE_ORDER=normal` to preserve the raw scanner feed order.

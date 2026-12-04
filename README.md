# scan-station

[![Build](https://github.com/whizzzkid/scan-station/actions/workflows/release.yml/badge.svg?branch=main)](https://github.com/whizzzkid/scan-station/actions/workflows/release.yml)

Headless scanning server for Fujitsu ScanSnap and similar USB document scanners. Press the hardware button and get a
PDF delivered to all of your document management systems in parallel.

## How It Works

1. Press the scan button on the scanner
2. `scanbd` detects the button press and invokes `/etc/scanbd/scripts/scan-station` (`scan-station scan`)
3. The document is scanned to PDF via [sane-scan-pdf](https://github.com/rocketraman/sane-scan-pdf)
4. The PDF is uploaded to all configured backends in parallel (filesystem, Papra, Paperless-NGX, S3, Google Drive)

## Quick Start (Docker)

**No config file needed.** The image works out of the box — just mount a volume for your scans:

```yaml
# docker-compose.yaml
services:
  scanner:
    image: ghcr.io/whizzzkid/scan-station:latest
    container_name: scanner
    hostname: scanner
    restart: always
    privileged: true
    environment:
      - TZ=America/Edmonton
    volumes:
      - /ingest:/scans
      - /var/run/dbus:/var/run/dbus
```

```sh
docker compose up -d
```

Scanned PDFs land in `/ingest` on your host. That's it.

See the [example/](example/) folder for a complete setup with `docker-compose.yml`, `.env.example`, and `config.toml`
ready to copy to your server.

## Configuration

`scan-station` resolves configuration in layers (later layers override earlier ones):

1. **Built-in defaults** — works with zero config (Fujitsu, 300 DPI, Color, saves to `/scans/`)
2. **TOML config file** — mount at `/etc/scan-station/config.toml` for multi-backend setups (`${ENV_VAR}` resolved)
3. **Environment variables** — `SCAN_*` env vars override scan settings (`SCAN_OUTPUT_DIR` overrides single-dir output)
4. **CLI flags** — `--vendor`, `--dpi`, `--mode` override all of the above

### Environment Variables (simplest)

Customize scan settings without any config file:

```yaml
environment:
  - TZ=America/Edmonton
  - SCAN_VENDOR=fujitsu        # default: fujitsu (used by both discover-scanner and scan-station)
  - SCAN_DPI=600               # default: 300
  - SCAN_MODE=Gray             # default: Color
  - SCAN_FILE_PREFIX=invoice   # default: scan
  - SCAN_OUTPUT_DIR=/scans     # default: /scans
```

| Env Var | Default | Description |
|---------|---------|-------------|
| `SCAN_VENDOR` | `fujitsu` | Scanner vendor for `discover-scanner` and `sane-scan-pdf` |
| `SCAN_DPI` | `300` | Scan resolution (positive integer) |
| `SCAN_MODE` | `Color` | `Color`, `Gray`, or `Lineart` |
| `SCAN_FILE_PREFIX` | `scan` | Filename prefix |
| `SCAN_DATE_FORMAT` | `%Y-%m-%d-%H%M%S-%3f` | Chrono `strftime` timestamp format |
| `SCAN_OUTPUT_DIR` | `/scans` | Filesystem backend output path |
| `SCAN_PROGRAM` | `/app/sane-scan-pdf/scan` | Path to scan engine |
| `SCAN_TMP_DIR` | `/tmp/scan-station` | Temp directory |
| `SCAN_ROTATE` | `180` | Clockwise page rotation: `0`, `90`, `180`, or `270` (`[scan] rotate`) |
| `SCAN_PAGE_ORDER` | `reverse` | `normal` (feed order) or `reverse` (`[scan] page_order`) |

### TOML Config File (for multi-backend setups)

For advanced setups (uploading to Papra, Paperless-NGX, S3, Google Drive), mount a TOML config file:

```yaml
volumes:
  - ./config.toml:/etc/scan-station/config.toml:ro
```

Secrets in the TOML use `${ENV_VAR}` syntax — resolved on parsed TOML string values at runtime, so the config file is
safe to commit.

```toml
[scan]
vendor = "fujitsu"
dpi = 300
mode = "Color"

[[backends]]
type = "filesystem"
path = "/scans"
```

Explicit `SCAN_*` environment variables still override `[scan]` values from the TOML file when set.

## Backends

Each `[[backends]]` section defines an upload target. You can configure multiple backends — they all receive the
scanned PDF in parallel. You can also configure multiple instances of the same backend type.

Every backend supports optional retry configuration:

```toml
[backends.retry]
max_retries = 3          # default: 2 (set 0 to disable retries)
retry_delay_ms = 2000    # default: 2000
```

### Error handling and fallback backends

1. Each backend retries failed uploads (`max_retries` extra attempts, `retry_delay_ms` apart).
2. Backends are independent: one backend failing never blocks the others.
3. Backends listed under `[[fallback_backends]]` (same syntax as `[[backends]]`) receive the PDF **only when at
   least one primary backend still failed after its retries**. If a fallback accepts the file, the scan is
   treated as saved (a warning is logged) and the temporary PDF is removed.
4. If no fallback accepted the file (or none is configured), the PDF is kept in `tmp_dir` and the log prints the
   `scan-station upload <path>` command to re-send it.

```toml
[[backends]]
type = "papra"
api_url = "https://papra.example.com"
api_key = "${PAPRA_API_KEY}"
organization_id = "org-12345"

# Only used when Papra fails. The directory is created on demand.
[[fallback_backends]]
type = "filesystem"
path = "/scans/failed"
```

`scan-station validate` checks both primary and fallback backends.

<details>
<summary><strong>Filesystem</strong> — local directory (default)</summary>

Writes atomically via a temporary file + rename in the destination directory so folder watchers never observe partial
PDFs.

```toml
[[backends]]
type = "filesystem"
path = "/scans"
```

| Field | Required | Description |
|-------|----------|-------------|
| `path` | yes | Target directory |

</details>

<details>
<summary><strong>Papra</strong> — document management API</summary>

Uploads to [Papra](https://papra.app) via its REST API.

```toml
[[backends]]
type = "papra"
api_url = "https://papra.example.com"
api_key = "${PAPRA_API_KEY}"
organization_id = "org-12345"
ocr_language = "eng"

[backends.retry]
max_retries = 3
retry_delay_ms = 2000
```

| Field | Required | Description |
|-------|----------|-------------|
| `api_url` | yes | Papra instance URL |
| `api_key` | yes | API key (use `${ENV_VAR}` for secrets) |
| `organization_id` | yes | Organization to upload into |
| `ocr_language` | no | **Ignored** — Papra's upload API has no per-upload OCR option. Set `DOCUMENTS_OCR_LANGUAGES` on the Papra server |

Papra de-duplicates by SHA-256: if the identical file already exists (HTTP 409 `document.already_exists`), the
upload is treated as successful.

Docker Compose environment:

```yaml
environment:
  - PAPRA_API_KEY=your-api-key-here
```

</details>

<details>
<summary><strong>Paperless-NGX</strong> — OCR and document management</summary>

Uploads to [Paperless-NGX](https://docs.paperless-ngx.com) for automatic OCR, tagging, and document management. Note
that Paperless-NGX's `post_document` endpoint expects numeric primary key IDs for `correspondent`, `document_type`, and
`tags`.

```toml
[[backends]]
type = "paperless"
api_url = "https://paperless.example.com"
token = "${PAPERLESS_TOKEN}"
title = "Scanned Document"
correspondent = 1
document_type = 2
tags = [1, 4]

[backends.retry]
max_retries = 3
retry_delay_ms = 2000
```

| Field | Required | Description |
|-------|----------|-------------|
| `api_url` | yes | Paperless-NGX instance URL |
| `token` | yes | API auth token (use `${ENV_VAR}`) |
| `title` | no | Default document title |
| `correspondent` | no | Numeric correspondent ID |
| `document_type` | no | Numeric document type ID |
| `tags` | no | List of numeric tag IDs |

Docker Compose environment:

```yaml
environment:
  - PAPERLESS_TOKEN=your-token-here
```

</details>

<details>
<summary><strong>S3 / MinIO</strong> — object storage</summary>

Uploads to any S3-compatible object storage (AWS S3, MinIO, Backblaze B2, etc.).

```toml
[[backends]]
type = "s3"
bucket = "my-scans"
region = "us-east-1"
prefix = "scans/2026/"
access_key_id = "${AWS_ACCESS_KEY_ID}"
secret_access_key = "${AWS_SECRET_ACCESS_KEY}"

[backends.retry]
max_retries = 3
retry_delay_ms = 5000
```

For **MinIO** or self-hosted path-style S3, add the `endpoint` field:

```toml
[[backends]]
type = "s3"
bucket = "scans"
region = "us-east-1"
endpoint = "https://minio.local:9000"
access_key_id = "${MINIO_ACCESS_KEY}"
secret_access_key = "${MINIO_SECRET_KEY}"
```

| Field | Required | Description |
|-------|----------|-------------|
| `bucket` | yes | S3 bucket name |
| `region` | no | AWS region (default: `us-east-1`) |
| `endpoint` | no | Custom endpoint URL (uses path-style requests for MinIO, etc.) |
| `prefix` | no | Object key prefix (e.g., `scans/`) |
| `access_key_id` | yes | AWS access key or MinIO user |
| `secret_access_key` | yes | AWS secret key or MinIO password |

Docker Compose environment:

```yaml
environment:
  - AWS_ACCESS_KEY_ID=AKIA...
  - AWS_SECRET_ACCESS_KEY=...
```

</details>

<details>
<summary><strong>Google Drive</strong> — service account upload</summary>

Uploads to a Google Drive folder using a service account.

```toml
[[backends]]
type = "google_drive"
credentials_file = "/etc/scan-station/gcloud-sa.json"
folder_id = "1ABCdef_ghijklmnop"

[backends.retry]
max_retries = 3
retry_delay_ms = 5000
```

| Field | Required | Description |
|-------|----------|-------------|
| `credentials_file` | yes | Path to service account JSON key file |
| `folder_id` | yes | Google Drive folder ID to upload into |

**Setup:**

1. Create a service account in [Google Cloud Console](https://console.cloud.google.com/iam-admin/serviceaccounts)
2. Enable the Google Drive API
3. Download the JSON key file
4. Share the target Drive folder with the service account email
5. Mount the key file into Docker:

```yaml
volumes:
  - ./gcloud-sa.json:/etc/scan-station/gcloud-sa.json:ro
```

</details>

## Full Example: Multiple Backends

This config saves locally AND uploads to Papra and S3:

```toml
[scan]
vendor = "fujitsu"
dpi = 300
mode = "Color"
file_prefix = "scan"

# Save locally
[[backends]]
type = "filesystem"
path = "/scans"

# Upload to Papra
[[backends]]
type = "papra"
api_url = "https://papra.example.com"
api_key = "${PAPRA_API_KEY}"
organization_id = "org-12345"

[backends.retry]
max_retries = 3
retry_delay_ms = 2000

# Archive to S3
[[backends]]
type = "s3"
bucket = "document-archive"
region = "us-west-2"
prefix = "scans/"
access_key_id = "${AWS_ACCESS_KEY_ID}"
secret_access_key = "${AWS_SECRET_ACCESS_KEY}"

[backends.retry]
max_retries = 3
retry_delay_ms = 5000
```

```yaml
# docker-compose.yaml
services:
  scanner:
    image: ghcr.io/whizzzkid/scan-station:latest
    privileged: true
    environment:
      - TZ=America/Edmonton
      - PAPRA_API_KEY=${PAPRA_API_KEY}
      - AWS_ACCESS_KEY_ID=${AWS_ACCESS_KEY_ID}
      - AWS_SECRET_ACCESS_KEY=${AWS_SECRET_ACCESS_KEY}
    volumes:
      - /nfs/scans:/scans
      - ./config.toml:/etc/scan-station/config.toml:ro
      - /var/run/dbus:/var/run/dbus
```

## CLI Usage

The `scan-station` binary can also be used standalone (without Docker):

```sh
# Scan and upload
scan-station --config config.toml scan

# Scan with overrides
scan-station --config config.toml scan --dpi 600 --mode Gray

# Scan without uploading
scan-station --config config.toml scan --no-upload

# Upload an existing file (e.g. retrying a preserved scan from /tmp/scan-station/)
scan-station --config config.toml upload /path/to/document.pdf

# Validate config and test backend connectivity
scan-station --config config.toml validate
```

The `discover-scanner` binary detects USB scanners (`--vendor` -> `SCAN_VENDOR` -> `[scan] vendor` -> `fujitsu`):

```sh
# Auto-detect scanner
discover-scanner

# Specify vendor explicitly
discover-scanner --vendor canon
```

## Building from Source

```sh
# Default (filesystem backend only, ~1-2MB)
cargo build --release -p scan-station

# All backends (~3-4MB)
cargo build --release -p scan-station --features all-backends

# Only the backends you need
cargo build --release -p scan-station --features "filesystem,papra,s3"

# Discovery binary (~500KB)
cargo build --release -p discover-scanner
```

## The Device

These are inexpensive to find used. I got mine for CA\$5 from a [local electronics recycler](https://retail.era.ca).

| | |
| --- | --- |
| [Wikipedia Entry](https://en.wikipedia.org/wiki/List_of_Fujitsu_image_scanners) | [![Fujitsu ScanSnap S1500](https://upload.wikimedia.org/wikipedia/commons/c/c7/Scansnap_S1500_001_%285460070526%29.jpg)](https://upload.wikimedia.org/wikipedia/commons/c/c7/Scansnap_S1500_001_%285460070526%29.jpg)|
| [Fujitsu ScanSnap S1500 Front](./assets/ScanSnap_S1500_Front.jpg) | [![Fujitsu ScanSnap S1500](./assets/ScanSnap_S1500_Front.jpg)](./assets/ScanSnap_S1500_Front.jpg) |
| [Fujitsu ScanSnap S1500 Rear](./assets/ScanSnap_S1500_Rear.jpg) | [![Fujitsu ScanSnap S1500 Back](./assets/ScanSnap_S1500_Back.jpg)](./assets/ScanSnap_S1500_Rear.jpg) |

This is a duplex scanner (scans both sides at once) with a gravity-fed tray and a scan button on the device.

### Non-Fujitsu Scanners

Set `SCAN_VENDOR=canon` in Docker environment, set `vendor` in `[scan]`, or pass `--vendor` to `discover-scanner`:

```toml
[scan]
vendor = "canon"
```

## CI/CD

| Workflow | Trigger | What it does |
|----------|---------|------------|
| `ci.yml` | Every PR + push to `main` | `cargo test`, `cargo fmt --check`, `cargo clippy -D clippy::pedantic`, Docker pipeline smoke tests |
| `test-image.yml` | Push to non-`main` branches | Builds multi-arch Docker image tagged with branch name for device testing |
| `cleanup-test-image.yml` | PR close + branch delete | Deletes branch-tagged test image from `ghcr.io` |
| `release.yml` | Push to `main` | Auto-semver via `release-please`, Docker image (`:latest` + `:version`), binary artifacts |

To test a branch on your device:

```sh
docker pull ghcr.io/whizzzkid/scan-station:feat-my-branch
```

## Architecture

See [docs/architecture.md](docs/architecture.md) for the full system design.

## Adding Backends

See [docs/adding-backends.md](docs/adding-backends.md) for how to contribute new backends.

## Acknowledgements

- [ep1cman/fujitsu-ix1300-scan-on-button](https://github.com/ep1cman/fujitsu-ix1300-scan-on-button) — inspiration for this project
- [rocketraman/sane-scan-pdf](https://github.com/rocketraman/sane-scan-pdf) — the scan engine

## License

MIT

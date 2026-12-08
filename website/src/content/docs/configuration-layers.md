---
title: Configuration Layers
description: How scan-station resolves settings across built-in defaults, config.toml with environment variable substitution, SCAN_* env vars, and CLI flags.
---

`scan-station` resolves configuration across four layers. Later layers override earlier ones:

1. **Built-in defaults** — Works with zero configuration (`fujitsu`, `300` DPI, `Color`, `180°` rotation, `reverse` page order, saves to `/scans`).
2. **TOML config file** (`/etc/scan-station/config.toml`) — Optional file for multi-backend setups and retries. Supports `${ENV_VAR}` secret substitution.
3. **Environment variables** (`SCAN_*`) — Override `[scan]` settings from the TOML file (and `SCAN_OUTPUT_DIR` overrides single-directory filesystem output).
4. **CLI flags** — `--vendor`, `--dpi`, `--mode`, and `--usb-match` override all of the above.

## Layer 1: Built-in Defaults

If `/etc/scan-station/config.toml` does not exist and no `SCAN_*` environment variables are set, `scan-station` runs with:

- `vendor = "fujitsu"`
- `dpi = 300`
- `mode = "Color"`
- `file_prefix = "scan"`
- `date_format = "%Y-%m-%d-%H%M%S-%3f"`
- `rotate = 180`
- `page_order = "reverse"`
- Single `filesystem` backend writing to `/scans`

## Layer 2: TOML Config File & `${ENV_VAR}` Substitution

Mount a TOML file into the container at `/etc/scan-station/config.toml` (read-only):

```yaml
volumes:
  - ./config.toml:/etc/scan-station/config.toml:ro
```

Any `${ENV_VAR}` placeholder inside a parsed `toml::Value::String` node is resolved from the process environment at config load time. This keeps API keys and tokens out of your `config.toml` so it is safe to commit to version control.

```toml
[scan]
vendor = "fujitsu"
dpi = 300
mode = "Color"
file_prefix = "scan"
date_format = "%Y-%m-%d-%H%M%S-%3f"
scan_program = "/app/sane-scan-pdf/scan"
tmp_dir = "/tmp/scan-station"
rotate = 180
page_order = "reverse"

[[backends]]
type = "filesystem"
path = "/scans"

[[backends]]
type = "papra"
api_url = "https://papra.example.com"
api_key = "${PAPRA_API_KEY}"
organization_id = "org-123"
```

## Layer 3: `SCAN_*` Environment Overrides

Explicit `SCAN_*` environment variables override `[scan]` values in `config.toml` when set. In Docker Compose, forward them without default values so unset variables do not shadow `config.toml`:

```yaml
environment:
  - SCAN_VENDOR
  - SCAN_DPI
  - SCAN_MODE
```

See [Environment Variables](../environment-variables/) for the complete list of supported variables.

## Layer 4: CLI Flags

Flags passed directly to `scan-station` or `discover-scanner` take highest precedence:

```sh
scan-station --config /etc/scan-station/config.toml scan --dpi 600 --mode Gray
discover-scanner --vendor canon_dr --usb-match "Canon Electronics"
```

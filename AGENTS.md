# AGENTS.md — scan-station

## Project Overview

Headless document scanning server for resource-constrained SBCs.
Cargo workspace with two crates:

- `crates/discover-scanner` — tiny sync binary (~500KB), USB scanner detection
- `crates/scan-station` — async binary with feature-gated upload backends

A physical button press on the scanner triggers `scanbd`, which calls
`/etc/scanbd/scripts/scan-station` to restore container env vars and run
`scan-station scan`, producing a PDF and uploading it to all configured backends.

## Build Commands

```sh
cargo build                                                                          # debug, filesystem only
cargo build --release -p discover-scanner                                            # release ~500KB
cargo build --release -p scan-station                                                # release ~1-2MB (filesystem)
cargo build --release -p scan-station --features all-backends                        # release ~3-4MB
cargo test --workspace                                                               # default features
cargo test --workspace --features all-backends                                       # test all backends
cargo clippy --workspace --all-targets -- -D clippy::pedantic -D warnings            # lint (default)
cargo clippy --workspace --features all-backends --all-targets -- -D clippy::pedantic -D warnings
cargo fmt --all                                                                      # format
```

## Feature Flags (`scan-station` crate)

| Flag | Backends | Extra deps |
|------|----------|------------|
| `filesystem` (default) | local atomic file copy | none |
| `papra` | Papra API | `reqwest` |
| `paperless` | Paperless-NGX API | `reqwest` |
| `s3` | S3 / MinIO | `reqwest`, `hmac`, `sha2`, `hex` |
| `gdrive` | Google Drive | `reqwest`, `jsonwebtoken`, `serde_json` |
| `http-backends` | `papra` + `paperless` | |
| `cloud-backends` | `s3` + `gdrive` | |
| `all-backends` | everything | |

## Key File Map

```text
Cargo.toml                              # workspace root (version = 1.0.0)
crates/discover-scanner/src/main.rs     # standalone USB discovery binary
crates/scan-station/src/
  main.rs                               # CLI entry point + scan/upload lifecycle
  cli.rs                                # clap subcommand definitions
  lib.rs                                # library root
  error.rs                              # ScanStationError enum
  config.rs                             # TOML + ${ENV_VAR} + SCAN_* env overrides
  scan.rs                               # shell out to sane-scan-pdf, then reorient
  pdf.rs                                # lossless /Rotate + page-order rewrite (lopdf)
  backends/
    mod.rs                              # Backend trait + Uploader orchestrator + factory
    filesystem.rs                       # atomic temp copy + rename
    papra.rs                            # HTTP POST multipart (feature: papra)
    paperless.rs                        # HTTP POST multipart (feature: paperless)
    s3.rs                               # HTTP PUT + SigV4 (feature: s3)
    gdrive.rs                           # HTTP POST + JWT auth (feature: gdrive)
config.example.toml                     # annotated example config (root)
example/                                # copy-to-server Docker setup
  docker-compose.yml                    # mounts, log rotation, env passthrough
  config.toml                           # all backends commented, ready to enable
  .env.example                          # secrets template
  README.md                             # quick-start instructions
conf/
  scanbd.conf                           # scanbd daemon config
  start-scanbd                          # persists container env -> discover-scanner -> scanbd
  scanbd-trigger                        # restores /run/scan-station.env -> scan-station scan --background-upload
Dockerfile                              # multi-stage build, no baked config
.github/workflows/
  ci.yml                                # tests, pedantic clippy, Docker pipeline smoke tests
  test-image.yml                        # branch Docker image for device testing + sticky PR comment
  cleanup-test-image.yml                # delete branch tag + prune orphaned manifests (PR close / delete / weekly)
  release.yml                           # auto-semver, Docker, binary artifacts
```

## Adding a New Backend

See [docs/adding-backends.md](docs/adding-backends.md) for the full guide with copy-paste templates.

Quick checklist:
1. Create `src/backends/my_backend.rs` and gate `pub mod my_backend` with `#[cfg(feature = "my_backend")]`
2. Add feature + optional deps to `crates/scan-station/Cargo.toml`
3. Add config variant to `BackendConfig` enum in `config.rs` (redact secrets in `Debug`)
4. Add match arm in factory function in `backends/mod.rs`
5. Add match arm in `extract_retry_configs` in `backends/mod.rs`
6. Add tests in the same file (`#[cfg(test)]` module)
7. Add example config section to `config.example.toml` and `example/config.toml`
8. Document in `README.md` under "Backends"

## Key Patterns

- **No SDKs.** Every backend is a raw HTTP request with timeouts. S3 uses hand-rolled `SigV4`.
- **Zero-config Docker:** Works with just env vars (`SCAN_DPI`, `SCAN_VENDOR`, etc.). TOML optional for multi-backend.
- **Config 3-tier:** TOML file (`${ENV_VAR}` resolved on `toml::Value::String`) -> `SCAN_*` env overrides -> CLI flags.
- **Secrets:** `${ENV_VAR}` in TOML, resolved at config load time; redacted in `Debug`. Never hardcoded.
- **Errors:** `thiserror` for `ScanStationError`. Never `unwrap()` or `expect()` in library/production code.
- **Async:** All backend uploads dispatched in parallel via `tokio::task::JoinSet`.
- **Fallback:** `[[fallback_backends]]` run only after a primary backend fails its retries (`Uploader::upload_with_fallback`).
- **Tests:** `wiremock` for HTTP backends, `tempfile` for filesystem.
- **Size:** `default-features = false` on deps where practical. Every KB matters on SBCs.
- **CI:** All GitHub Actions use only verified publishers (GitHub, Docker, Google). No third-party actions.

## Runtime & Hardware Invariants

- **Restrict `dll.conf` to `<vendor>`:** `discover-scanner` must write `<vendor>` to both `/etc/sane.d/dll.conf` and `/etc/scanbd/dll.conf` (replacing any symlink). Leaving Debian's stock backends enabled (e.g. `escl`) causes `scanbd` to fail opening the device and abandon polling.
- **Probe SANE readiness before starting `scanbd`:** USB enumeration (`lsusb`) happens seconds before scanner firmware finishes waking up. Always verify SANE discovery + `sane_open()` (isolated `SANE_CONFIG_DIR` with `scanimage`) before starting `scanbd`.
- **Keep `scanbd` line-buffered:** Run `scanbd` under `stdbuf -oL` in `conf/start-scanbd` because `scanbd` logs via `printf()` without flushing, which otherwise hides errors in non-TTY Docker logs until exit.
- **Verify runtime changes in CI:** Changes touching `discover-scanner`, `conf/start-scanbd`, `conf/scanbd.conf`, or SANE/scanbd setup must be covered by the Docker smoke tests in `.github/workflows/ci.yml`.

## Conventions

- Commits: conventional commits with emoji (`feat: ✨`, `fix: 🐛`, etc.)
- PRs: always open a draft PR automatically after completing changes
- Config: TOML with `[[backends]]` array-of-tables
- Feature gates: `#[cfg(feature = "...")]` on backend modules and config enum variants
- No unnecessary dependencies — raw HTTP over SDKs

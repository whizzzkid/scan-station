# scan-station example setup

Copy this folder to your server, configure, and run.

## Quick start (filesystem only, zero config)

```sh
cp -r example/ ~/scanner
cd ~/scanner
docker compose up -d
```

Scanned PDFs appear in `./scans/`.

## With multiple backends

1. Copy the env template: `cp .env.example .env`
2. Edit `.env` with your API keys
3. Edit `config.toml` — uncomment the backends you want (and optionally a `[[fallback_backends]]` entry, used only when
   a backend fails after its retries)
4. Run:

```sh
docker compose up -d
```

## Files

| File | Purpose |
|------|---------|
| `docker-compose.yml` | Container config with all mount points and env vars |
| `.env.example` | Secrets template (copy to `.env` and fill in) |
| `config.toml` | Backend configuration (safe to commit — secrets use `${ENV_VAR}`) |
| `gcloud-sa.json` | Google Drive service account key (create if using gdrive backend) |

## Required mounts

| Container path | Host path | Purpose |
|---------------|-----------|---------|
| `/scans` | `./scans` or NFS share | Scanned PDF output |
| `/dev/bus/usb` | `/dev/bus/usb` | Live USB scanner hotplug / sleep-wake device nodes |
| `/var/run/dbus` | `/var/run/dbus` | USB/DBus communication |

## Optional mounts

| Container path | Host path | Purpose |
|---------------|-----------|---------|
| `/etc/scan-station/config.toml` | `./config.toml` | Multi-backend config (read-only) |
| `/etc/scan-station/gcloud-sa.json` | `./gcloud-sa.json` | Google Drive credentials (read-only) |

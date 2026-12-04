use clap::Parser;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Debug, Parser)]
#[command(name = "discover-scanner")]
#[command(about = "Detect USB scanner and write SANE/scanbd device config")]
struct Cli {
    /// Scanner vendor name to search for in `lsusb` output (overrides `SCAN_VENDOR` and config file)
    #[arg(long)]
    vendor: Option<String>,

    /// Optional `scan-station` TOML config file used to read `[scan] vendor`
    #[arg(long, default_value = "/etc/scan-station/config.toml")]
    config: PathBuf,

    /// Directory for SANE config files
    #[arg(long, default_value = "/etc/sane.d")]
    sane_conf_dir: PathBuf,

    /// Directory for scanbd config files
    #[arg(long, default_value = "/etc/scanbd")]
    scanbd_conf_dir: PathBuf,
}

/// A discovered USB device with 4-digit hex vendor and product IDs.
#[derive(Debug, PartialEq, Eq)]
struct UsbDevice {
    vid: String,
    pid: String,
}

/// Validate and normalize a scanner vendor identifier to lowercase.
///
/// Only ASCII alphanumeric characters, `-`, and `_` are permitted so the
/// normalized value is safe to embed in `<vendor>.conf` filenames and cannot
/// match arbitrary `lsusb` lines via an empty string.
fn validate_vendor(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("scanner vendor must not be empty".into());
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(format!(
            "invalid scanner vendor '{trimmed}': only ASCII letters, digits, '-', and '_' are allowed"
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Extract `[scan] vendor = "..."` from a TOML file without pulling heavy dependencies.
fn read_vendor_from_toml(contents: &str) -> Option<String> {
    let mut in_scan_section = false;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let header = line.split('#').next().unwrap_or(line).trim();
            in_scan_section = header == "[scan]";
            continue;
        }
        if !in_scan_section {
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "vendor" {
            continue;
        }
        let val = rest.trim();
        let unquoted = if let Some(stripped) = val.strip_prefix('"') {
            stripped.split('"').next()?
        } else if let Some(stripped) = val.strip_prefix('\'') {
            stripped.split('\'').next()?
        } else {
            val.split('#').next()?.trim()
        };
        return Some(unquoted.to_owned());
    }
    None
}

/// Resolve scanner vendor using the same precedence as `scan-station`:
/// `--vendor` CLI flag -> `SCAN_VENDOR` env var -> `[scan] vendor` in TOML -> `"fujitsu"`.
fn resolve_vendor(
    cli_vendor: Option<&str>,
    env_vendor: Option<&str>,
    config_path: &Path,
) -> Result<String, String> {
    if let Some(v) = cli_vendor {
        return validate_vendor(v);
    }
    if let Some(v) = env_vendor {
        return validate_vendor(v);
    }
    if config_path.exists() {
        let contents = std::fs::read_to_string(config_path)
            .map_err(|e| format!("failed to read {}: {e}", config_path.display()))?;
        if let Some(v) = read_vendor_from_toml(&contents) {
            return validate_vendor(&v);
        }
    }
    validate_vendor("fujitsu")
}

fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Parse `lsusb` output to find a device whose description matches `vendor`.
///
/// Expected line format: `Bus 001 Device 004: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500`
fn find_device(lsusb_output: &str, vendor: &str) -> Option<UsbDevice> {
    let vendor_lower = validate_vendor(vendor).ok()?;

    lsusb_output.lines().find_map(|line| {
        let after_id = line.split_once("ID ")?.1.trim_start();
        let mut parts = after_id.splitn(2, char::is_whitespace);
        let id = parts.next()?;
        let description = parts.next().unwrap_or("").trim();
        if !description.to_ascii_lowercase().contains(&vendor_lower) {
            return None;
        }
        let (vid, pid) = id.split_once(':')?;
        if !is_hex4(vid) || !is_hex4(pid) {
            return None;
        }
        Some(UsbDevice {
            vid: vid.to_ascii_lowercase(),
            pid: pid.to_ascii_lowercase(),
        })
    })
}

/// Write `usb 0x<vid> 0x<pid>` to both `<sane_conf_dir>/<vendor>.conf` and
/// `<scanbd_conf_dir>/<vendor>.conf`, replacing any symlink at the `scanbd`
/// target so the two directories remain independent.
fn write_device_configs(
    vendor_lower: &str,
    device: &UsbDevice,
    sane_conf_dir: &Path,
    scanbd_conf_dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let filename = format!("{vendor_lower}.conf");
    let device_line = format!("usb 0x{} 0x{}\n", device.vid, device.pid);

    let sane_path = sane_conf_dir.join(&filename);
    std::fs::write(&sane_path, &device_line)
        .map_err(|e| format!("failed to write {}: {e}", sane_path.display()))?;

    let scanbd_path = scanbd_conf_dir.join(&filename);
    if scanbd_path != sane_path
        && std::fs::symlink_metadata(&scanbd_path).is_ok_and(|m| m.file_type().is_symlink())
    {
        std::fs::remove_file(&scanbd_path)
            .map_err(|e| format!("failed to replace symlink {}: {e}", scanbd_path.display()))?;
    }
    std::fs::write(&scanbd_path, &device_line)
        .map_err(|e| format!("failed to write {}: {e}", scanbd_path.display()))?;

    Ok((sane_path, scanbd_path))
}

fn run(cli: &Cli) -> Result<(), String> {
    let env_vendor = std::env::var("SCAN_VENDOR").ok();
    let vendor = resolve_vendor(cli.vendor.as_deref(), env_vendor.as_deref(), &cli.config)?;

    let output = Command::new("lsusb")
        .output()
        .map_err(|e| format!("failed to run lsusb: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("lsusb failed: {stderr}"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let device = find_device(&stdout, &vendor)
        .ok_or_else(|| format!("{vendor} scanner not found in lsusb output"))?;

    eprintln!(
        "{vendor} scanner found: usb 0x{} 0x{}",
        device.vid, device.pid
    );

    let (sane_path, scanbd_path) =
        write_device_configs(&vendor, &device, &cli.sane_conf_dir, &cli.scanbd_conf_dir)?;

    eprintln!(
        "wrote config to {} and {}",
        sane_path.display(),
        scanbd_path.display()
    );
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("error: {msg}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_LSUSB: &str = "\
Bus 001 Device 001: ID 1d6b:0002 Linux Foundation 2.0 root hub
Bus 001 Device 004: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500
Bus 002 Device 001: ID 1d6b:0003 Linux Foundation 3.0 root hub
Bus 002 Device 002: ID 0bda:8153 Realtek RTL8153 Gigabit Ethernet";

    #[test]
    fn finds_fujitsu_scanner() {
        let device = find_device(SAMPLE_LSUSB, "fujitsu").unwrap();
        assert_eq!(
            device,
            UsbDevice {
                vid: "04c5".into(),
                pid: "1156".into()
            }
        );
    }

    #[test]
    fn finds_case_insensitive() {
        let device = find_device(SAMPLE_LSUSB, "FUJITSU").unwrap();
        assert_eq!(
            device,
            UsbDevice {
                vid: "04c5".into(),
                pid: "1156".into()
            }
        );
    }

    #[test]
    fn does_not_match_bus_or_device_prefix() {
        assert!(find_device(SAMPLE_LSUSB, "bus").is_none());
        assert!(find_device(SAMPLE_LSUSB, "device").is_none());
    }

    #[test]
    fn returns_none_for_missing_or_empty_vendor() {
        assert!(find_device(SAMPLE_LSUSB, "canon").is_none());
        assert!(find_device(SAMPLE_LSUSB, "").is_none());
        assert!(find_device(SAMPLE_LSUSB, "   ").is_none());
    }

    #[test]
    fn returns_none_for_empty_output() {
        assert!(find_device("", "fujitsu").is_none());
    }

    #[test]
    fn returns_none_for_malformed_line() {
        let bad = "Bus 001 Device 004: Fujitsu without ID field";
        assert!(find_device(bad, "fujitsu").is_none());
        let bad_hex = "Bus 001 Device 004: ID zzzz:1156 Fujitsu BadHex";
        assert!(find_device(bad_hex, "fujitsu").is_none());
    }

    #[test]
    fn uses_first_match() {
        let multi = "\
Bus 001 Device 002: ID aaaa:bbbb Fujitsu First
Bus 001 Device 003: ID cccc:dddd Fujitsu Second";
        let device = find_device(multi, "fujitsu").unwrap();
        assert_eq!(
            device,
            UsbDevice {
                vid: "aaaa".into(),
                pid: "bbbb".into()
            }
        );
    }

    #[test]
    fn rejects_invalid_vendor_names() {
        assert!(validate_vendor("").is_err());
        assert!(validate_vendor("   ").is_err());
        assert!(validate_vendor("../etc/passwd").is_err());
        assert!(validate_vendor("foo/bar").is_err());
        assert_eq!(validate_vendor("Canon_DR").unwrap(), "canon_dr");
    }

    #[test]
    fn resolves_vendor_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(
            &cfg,
            "# comment\n[other]\nvendor = \"wrong\"\n[scan]\nvendor = \"Epson\" # inline\n",
        )
        .unwrap();

        assert_eq!(
            resolve_vendor(Some("Canon"), Some("Brother"), &cfg).unwrap(),
            "canon"
        );
        assert_eq!(
            resolve_vendor(None, Some("Brother"), &cfg).unwrap(),
            "brother"
        );
        assert_eq!(resolve_vendor(None, None, &cfg).unwrap(), "epson");
        assert_eq!(
            resolve_vendor(None, None, &tmp.path().join("missing.toml")).unwrap(),
            "fujitsu"
        );
    }

    #[test]
    fn writes_config_files_and_replaces_scanbd_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let original_sane = sane_dir.join("fujitsu.conf");
        std::fs::write(&original_sane, "# default sane config\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&original_sane, scanbd_dir.join("fujitsu.conf")).unwrap();

        let device = UsbDevice {
            vid: "04c5".into(),
            pid: "1156".into(),
        };

        let (sane_path, scanbd_path) =
            write_device_configs("fujitsu", &device, &sane_dir, &scanbd_dir).unwrap();

        assert_eq!(
            std::fs::read_to_string(&sane_path).unwrap(),
            "usb 0x04c5 0x1156\n"
        );
        assert_eq!(
            std::fs::read_to_string(&scanbd_path).unwrap(),
            "usb 0x04c5 0x1156\n"
        );
        assert!(
            !std::fs::symlink_metadata(&scanbd_path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
}

use clap::Parser;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const SHUTDOWN_GRACE_TIMEOUT: Duration = Duration::from_secs(5);
const SANE_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const SLEEP_SLICE: Duration = Duration::from_millis(100);
const CHILD_STOP_POLL: Duration = Duration::from_millis(50);

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

#[cfg(unix)]
fn install_signal_handlers() {
    // SAFETY: `handle_shutdown_signal` only performs an async-signal-safe atomic store.
    unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_shutdown_signal as *const () as libc::sighandler_t;
        libc::sigemptyset(&raw mut sa.sa_mask);
        libc::sigaction(libc::SIGTERM, &raw const sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGINT, &raw const sa, std::ptr::null_mut());
    }
}

#[cfg(not(unix))]
fn install_signal_handlers() {}

#[derive(Debug, Parser)]
#[command(name = "discover-scanner")]
#[command(about = "Detect USB scanner and write SANE/scanbd device config")]
struct Cli {
    /// SANE backend name, e.g. `fujitsu`, `canon_dr`, `epsonds` (overrides `SCAN_VENDOR`
    /// and config file). Names the `<vendor>.conf` files and, unless `--usb-match` is
    /// set, is also searched for in `lsusb` descriptions.
    #[arg(long)]
    vendor: Option<String>,

    /// How to find the scanner in `lsusb` when the SANE backend name does not appear in
    /// its description: a description substring (`"Canon Electronics"`) or a USB ID
    /// (`1083` or `1083:1660`). Overrides `SCAN_USB_MATCH` and `[scan] usb_match`.
    #[arg(long)]
    usb_match: Option<String>,

    /// Optional `scan-station` TOML config file used to read `[scan] vendor`
    #[arg(long, default_value = "/etc/scan-station/config.toml")]
    config: PathBuf,

    /// Directory for SANE config files
    #[arg(long, default_value = "/etc/sane.d")]
    sane_conf_dir: PathBuf,

    /// Directory for scanbd config files
    #[arg(long, default_value = "/etc/scanbd")]
    scanbd_conf_dir: PathBuf,

    /// Watch for scanner sleep/wake/reconnect events and supervise the command given after `--`.
    #[arg(long)]
    watch: bool,

    /// Polling interval in seconds when `--watch` is enabled.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u64).range(1..))]
    poll_interval: u64,

    /// Seconds to wait after a scanner wakes/reconnects before starting the supervised command.
    #[arg(long, default_value_t = 1)]
    settle_delay: u64,

    /// Command to supervise in `--watch` mode (passed after `--`).
    #[arg(last = true)]
    command: Vec<String>,
}

/// A discovered USB device with bus/device address and 4-digit hex vendor/product IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct UsbDevice {
    bus: String,
    dev: String,
    vid: String,
    pid: String,
}

impl fmt::Display for UsbDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.bus.is_empty() || self.dev.is_empty() {
            write!(f, "usb 0x{} 0x{}", self.vid, self.pid)
        } else {
            write!(
                f,
                "usb 0x{} 0x{} (bus {} device {})",
                self.vid, self.pid, self.bus, self.dev
            )
        }
    }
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

/// Extract `[scan] <key> = "..."` from a TOML file without pulling heavy dependencies.
fn read_scan_key_from_toml(contents: &str, wanted: &str) -> Option<String> {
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
        if key.trim() != wanted {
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
        if let Some(v) = read_scan_key_from_toml(&contents, "vendor") {
            return validate_vendor(&v);
        }
    }
    validate_vendor("fujitsu")
}

/// How a scanner is located in `lsusb` output.
#[derive(Debug, PartialEq, Eq)]
enum UsbMatch {
    /// Case-insensitive substring of the device description.
    Description(String),
    /// Exact vendor ID, optionally with product ID (lowercase hex).
    Id { vid: String, pid: Option<String> },
}

/// Parse a `--usb-match` value: `vvvv`, `vvvv:pppp`, or a description substring.
fn parse_usb_match(raw: &str) -> Result<UsbMatch, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("usb match must not be empty".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let (vid, pid) = match lower.split_once(':') {
        Some((v, p)) => (v, Some(p)),
        None => (lower.as_str(), None),
    };
    if is_hex4(vid) && pid.is_none_or(is_hex4) {
        return Ok(UsbMatch::Id {
            vid: vid.to_owned(),
            pid: pid.map(str::to_owned),
        });
    }
    if lower.contains(':') {
        return Err(format!(
            "invalid usb match '{trimmed}': expected vvvv, vvvv:pppp, or a description substring"
        ));
    }
    Ok(UsbMatch::Description(lower))
}

/// Resolve the `lsusb` matcher: `--usb-match` -> `SCAN_USB_MATCH` ->
/// `[scan] usb_match` in TOML -> the SANE backend name as a description substring.
fn resolve_usb_match(
    cli_match: Option<&str>,
    env_match: Option<&str>,
    config_path: &Path,
    vendor: &str,
) -> Result<UsbMatch, String> {
    if let Some(v) = cli_match.or(env_match) {
        return parse_usb_match(v);
    }
    if config_path.exists() {
        let contents = std::fs::read_to_string(config_path)
            .map_err(|e| format!("failed to read {}: {e}", config_path.display()))?;
        if let Some(v) = read_scan_key_from_toml(&contents, "usb_match") {
            return parse_usb_match(&v);
        }
    }
    Ok(UsbMatch::Description(vendor.to_owned()))
}

fn is_hex4(s: &str) -> bool {
    s.len() == 4 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Extract `(bus, dev)` from an `lsusb` prefix such as `"Bus 001 Device 004: "`.
fn parse_bus_dev(prefix: &str) -> (String, String) {
    let mut tokens = prefix.split_whitespace();
    let mut bus = None;
    let mut dev = None;
    while let Some(tok) = tokens.next() {
        if tok == "Bus" {
            bus = tokens.next().map(|s| s.trim_end_matches(':').to_owned());
        } else if tok == "Device" {
            dev = tokens.next().map(|s| s.trim_end_matches(':').to_owned());
        }
    }
    (bus.unwrap_or_default(), dev.unwrap_or_default())
}

/// Parse `lsusb` output to find a device whose description matches `vendor`.
///
/// Expected line format: `Bus 001 Device 004: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500`
#[cfg(test)]
fn find_device(lsusb_output: &str, vendor: &str) -> Option<UsbDevice> {
    let vendor_lower = validate_vendor(vendor).ok()?;
    find_matching_device(lsusb_output, &UsbMatch::Description(vendor_lower))
}

/// Parse `lsusb` output to find the first device satisfying `matcher`.
fn find_matching_device(lsusb_output: &str, matcher: &UsbMatch) -> Option<UsbDevice> {
    lsusb_output.lines().find_map(|line| {
        let (prefix, rest) = line.split_once("ID ")?;
        let after_id = rest.trim_start();
        let mut parts = after_id.splitn(2, char::is_whitespace);
        let id = parts.next()?;
        let description = parts.next().unwrap_or("").trim();
        let (vid, pid) = id.split_once(':')?;
        if !is_hex4(vid) || !is_hex4(pid) {
            return None;
        }
        let (bus, dev) = parse_bus_dev(prefix);
        let device = UsbDevice {
            bus,
            dev,
            vid: vid.to_ascii_lowercase(),
            pid: pid.to_ascii_lowercase(),
        };
        let is_match = match matcher {
            UsbMatch::Description(needle) => description.to_ascii_lowercase().contains(needle),
            UsbMatch::Id { vid, pid } => {
                device.vid == *vid && pid.as_ref().is_none_or(|p| device.pid == *p)
            }
        };
        is_match.then_some(device)
    })
}

fn write_independent_file(
    sane_dir: &Path,
    scanbd_dir: &Path,
    filename: &str,
    contents: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let sane_path = sane_dir.join(filename);
    std::fs::write(&sane_path, contents)
        .map_err(|e| format!("failed to write {}: {e}", sane_path.display()))?;

    let scanbd_path = scanbd_dir.join(filename);
    if scanbd_path != sane_path
        && std::fs::symlink_metadata(&scanbd_path).is_ok_and(|m| m.file_type().is_symlink())
    {
        std::fs::remove_file(&scanbd_path)
            .map_err(|e| format!("failed to replace symlink {}: {e}", scanbd_path.display()))?;
    }
    std::fs::write(&scanbd_path, contents)
        .map_err(|e| format!("failed to write {}: {e}", scanbd_path.display()))?;

    Ok((sane_path, scanbd_path))
}

/// Write `usb 0x<vid> 0x<pid>` to both `<sane_conf_dir>/<vendor>.conf` and
/// `<scanbd_conf_dir>/<vendor>.conf`, and restrict `dll.conf` in both
/// directories to `<vendor>` so unrelated backends (e.g. `escl`) do not
/// interfere with device discovery or opening. Any symlinks in `scanbd_conf_dir`
/// are replaced so the two directories remain independent.
fn write_device_configs(
    vendor_lower: &str,
    device: &UsbDevice,
    sane_conf_dir: &Path,
    scanbd_conf_dir: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let filename = format!("{vendor_lower}.conf");
    let device_line = format!("usb 0x{} 0x{}\n", device.vid, device.pid);
    let paths = write_independent_file(sane_conf_dir, scanbd_conf_dir, &filename, &device_line)?;

    let dll_contents = format!("{vendor_lower}\n");
    write_independent_file(sane_conf_dir, scanbd_conf_dir, "dll.conf", &dll_contents)?;

    Ok(paths)
}

/// Resolve Linux USB character device `(major, minor)` numbers from sysfs
/// (`<sysfs_root>/*/busnum`, `devnum`, `dev`), falling back to the standard
/// Linux USB device formula (`189`, `(bus - 1) * 128 + (dev - 1)`).
#[cfg(any(target_os = "linux", test))]
fn resolve_usb_dev_numbers(sysfs_root: &Path, bus: u32, dev: u32) -> Option<(u32, u32)> {
    if let Ok(entries) = std::fs::read_dir(sysfs_root) {
        for entry in entries.flatten() {
            let dir = entry.path();
            let Ok(b) = std::fs::read_to_string(dir.join("busnum")) else {
                continue;
            };
            let Ok(d) = std::fs::read_to_string(dir.join("devnum")) else {
                continue;
            };
            if b.trim().parse::<u32>().ok() != Some(bus)
                || d.trim().parse::<u32>().ok() != Some(dev)
            {
                continue;
            }
            if let Ok(dev_str) = std::fs::read_to_string(dir.join("dev"))
                && let Some((maj, min)) = dev_str.trim().split_once(':')
                && let (Ok(maj), Ok(min)) = (maj.parse::<u32>(), min.parse::<u32>())
            {
                return Some((maj, min));
            }
        }
    }
    if bus >= 1 && (1..=128).contains(&dev) {
        return Some((189, (bus - 1) * 128 + (dev - 1)));
    }
    None
}

/// Ensure `/dev/bus/usb/<bus>/<dev>` exists inside the container.
///
/// Docker containers running with `privileged: true` but without an explicit
/// `/dev/bus/usb:/dev/bus/usb` bind mount get a static `/dev` snapshot at
/// container creation time. When a USB scanner sleeps and wakes up, Linux
/// assigns a new USB device number (e.g. `006/002` -> `006/003`). `lsusb` sees
/// it via live sysfs, but `libusb`/SANE cannot open it until the character
/// device node exists in `/dev/bus/usb/`.
#[cfg(target_os = "linux")]
fn ensure_usb_device_node(device: &UsbDevice) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let (Ok(bus), Ok(dev)) = (device.bus.parse::<u32>(), device.dev.parse::<u32>()) else {
        return;
    };
    let Some((major, minor)) = resolve_usb_dev_numbers(Path::new("/sys/bus/usb/devices"), bus, dev)
    else {
        return;
    };

    let bus_dir = PathBuf::from(format!("/dev/bus/usb/{bus:03}"));
    let node_path = bus_dir.join(format!("{dev:03}"));
    let target_rdev = libc::makedev(major, minor);

    if let Ok(meta) = std::fs::symlink_metadata(&node_path) {
        if meta.file_type().is_char_device() && meta.rdev() == target_rdev {
            return;
        }
        let _ = std::fs::remove_file(&node_path);
    }

    if let Err(e) = std::fs::create_dir_all(&bus_dir) {
        eprintln!(
            "warning: failed to create {} for USB device node: {e}",
            bus_dir.display()
        );
        return;
    }

    let Ok(c_path) = CString::new(node_path.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: `c_path` is a valid NUL-terminated path and `mknod` creates a char device node.
    let rc = unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFCHR | 0o664, target_rdev) };
    if rc == 0 {
        eprintln!(
            "created USB device node {} ({major}:{minor})",
            node_path.display()
        );
    } else {
        let err = std::io::Error::last_os_error();
        eprintln!(
            "warning: {} missing and mknod failed ({err}); mount /dev/bus/usb:/dev/bus/usb or run privileged",
            node_path.display()
        );
    }
}

#[cfg(not(target_os = "linux"))]
fn ensure_usb_device_node(_device: &UsbDevice) {}

fn run_lsusb() -> Result<String, String> {
    let output = Command::new("lsusb")
        .output()
        .map_err(|e| format!("failed to run lsusb: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("lsusb failed: {stderr}"));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Sleep for `duration`, waking early if `shutdown` becomes `true`.
/// Returns `true` if interrupted by shutdown.
fn sleep_interruptible(duration: Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let remaining = deadline.saturating_duration_since(now);
        std::thread::sleep(remaining.min(SLEEP_SLICE));
    }
    true
}

/// Gracefully stop a supervised child process (`SIGTERM`, then `SIGKILL` after `grace_timeout`).
fn stop_child(child: &mut Child, grace_timeout: Duration) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: Sending SIGTERM to our own live child PID is safe.
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }

    let deadline = Instant::now() + grace_timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {
                if Instant::now() >= deadline {
                    eprintln!(
                        "warning: supervised process did not exit after SIGTERM; sending SIGKILL"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
                std::thread::sleep(CHILD_STOP_POLL);
            }
            Err(e) => {
                eprintln!("warning: failed to wait on supervised process: {e}");
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

enum SaneProbeResult {
    Ready(String),
    NotReady(String),
    Unavailable,
    Interrupted,
}

enum TimedCommand {
    Exited { success: bool, stdout: String },
    TimedOut,
    NotFound,
    Failed(String),
    Interrupted,
}

fn run_command_with_timeout(
    cmd: &mut Command,
    capture_stdout: bool,
    timeout: Duration,
    shutdown: &AtomicBool,
) -> TimedCommand {
    cmd.stdin(Stdio::null());
    cmd.stderr(Stdio::null());
    if capture_stdout {
        cmd.stdout(Stdio::piped());
    } else {
        cmd.stdout(Stdio::null());
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TimedCommand::NotFound,
        Err(e) => return TimedCommand::Failed(e.to_string()),
    };

    let deadline = Instant::now() + timeout;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            stop_child(&mut child, Duration::from_secs(1));
            return TimedCommand::Interrupted;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                return TimedCommand::Exited {
                    success: status.success(),
                    stdout,
                };
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    stop_child(&mut child, Duration::from_secs(1));
                    return TimedCommand::TimedOut;
                }
                std::thread::sleep(CHILD_STOP_POLL);
            }
            Err(e) => {
                stop_child(&mut child, Duration::from_secs(1));
                return TimedCommand::Failed(e.to_string());
            }
        }
    }
}

/// Verify that SANE's `<vendor>` backend can discover and open the scanner before starting `scanbd`.
///
/// Scanners such as the Fujitsu `ScanSnap` S1500 enumerate on USB as soon as the lid opens,
/// several seconds before their firmware finishes initializing and responds to SANE/SCSI
/// commands. Starting `scanbd` during that window causes `scanbd` to fail `sane_open()` and
/// abandon polling permanently. Using an isolated `SANE_CONFIG_DIR` with only `<vendor>` in
/// `dll.conf` keeps the probe fast (no slow `escl`/network backend discovery).
fn probe_sane_ready(vendor: &str, device: &UsbDevice, shutdown: &AtomicBool) -> SaneProbeResult {
    let probe_dir = std::env::temp_dir().join("discover-scanner-sane-probe");
    if let Err(e) = std::fs::create_dir_all(&probe_dir) {
        return SaneProbeResult::NotReady(format!("failed to create probe dir: {e}"));
    }
    if let Err(e) = std::fs::write(probe_dir.join("dll.conf"), format!("{vendor}\n")) {
        return SaneProbeResult::NotReady(format!("failed to write probe dll.conf: {e}"));
    }
    let device_line = format!("usb 0x{} 0x{}\n", device.vid, device.pid);
    if let Err(e) = std::fs::write(probe_dir.join(format!("{vendor}.conf")), device_line) {
        return SaneProbeResult::NotReady(format!("failed to write probe backend conf: {e}"));
    }

    let mut list_cmd = Command::new("scanimage");
    list_cmd
        .args(["-f", "%d%n"])
        .env("SANE_CONFIG_DIR", &probe_dir);
    let sane_device =
        match run_command_with_timeout(&mut list_cmd, true, SANE_PROBE_TIMEOUT, shutdown) {
            TimedCommand::Exited {
                success: true,
                stdout,
            } => {
                let Some(dev) = stdout.lines().map(str::trim).find(|l| !l.is_empty()) else {
                    return SaneProbeResult::NotReady(
                        "SANE backend has not detected scanner yet".into(),
                    );
                };
                dev.to_owned()
            }
            TimedCommand::Exited { success: false, .. } => {
                return SaneProbeResult::NotReady("scanimage device listing failed".into());
            }
            TimedCommand::TimedOut => {
                return SaneProbeResult::NotReady("scanimage device listing timed out".into());
            }
            TimedCommand::NotFound => return SaneProbeResult::Unavailable,
            TimedCommand::Failed(e) => return SaneProbeResult::NotReady(e),
            TimedCommand::Interrupted => return SaneProbeResult::Interrupted,
        };

    let mut open_cmd = Command::new("scanimage");
    open_cmd
        .args(["-d", &sane_device, "-A"])
        .env("SANE_CONFIG_DIR", &probe_dir);
    match run_command_with_timeout(&mut open_cmd, false, SANE_PROBE_TIMEOUT, shutdown) {
        TimedCommand::Exited { success: true, .. } => SaneProbeResult::Ready(sane_device),
        TimedCommand::Exited { success: false, .. } => {
            SaneProbeResult::NotReady(format!("sane_open failed for {sane_device}"))
        }
        TimedCommand::TimedOut => {
            SaneProbeResult::NotReady(format!("sane_open timed out for {sane_device}"))
        }
        TimedCommand::NotFound => SaneProbeResult::Unavailable,
        TimedCommand::Failed(e) => SaneProbeResult::NotReady(e),
        TimedCommand::Interrupted => SaneProbeResult::Interrupted,
    }
}

struct WatchOptions<'a> {
    vendor: &'a str,
    matcher: &'a UsbMatch,
    sane_conf_dir: &'a Path,
    scanbd_conf_dir: &'a Path,
    command: &'a [String],
    poll_interval: Duration,
    settle_delay: Duration,
    grace_timeout: Duration,
}

fn spawn_supervised(opts: &WatchOptions<'_>) -> Result<Child, String> {
    let (program, args) = opts
        .command
        .split_first()
        .ok_or_else(|| "supervised command must not be empty".to_owned())?;
    eprintln!("starting {}", opts.command.join(" "));
    Command::new(program)
        .args(args)
        .spawn()
        .map_err(|e| format!("failed to start {program}: {e}"))
}

#[derive(PartialEq, Eq)]
enum WaitNotice {
    None,
    Offline,
    SaneNotReady,
}

struct WatchState {
    child: Option<Child>,
    current_device: Option<UsbDevice>,
    configured_device: Option<UsbDevice>,
    has_seen_device: bool,
    wait_notice: WaitNotice,
    probe_unavailable_logged: bool,
}

impl WatchState {
    fn new() -> Self {
        Self {
            child: None,
            current_device: None,
            configured_device: None,
            has_seen_device: false,
            wait_notice: WaitNotice::None,
            probe_unavailable_logged: false,
        }
    }

    fn reap_if_exited(&mut self, cmd_name: &str) {
        let Some(ref mut proc) = self.child else {
            return;
        };
        match proc.try_wait() {
            Ok(Some(status)) => {
                eprintln!(
                    "{cmd_name} exited unexpectedly ({status}); will restart while scanner is online"
                );
                self.child = None;
                self.current_device = None;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("warning: failed to check {cmd_name} status: {e}");
                self.child = None;
                self.current_device = None;
            }
        }
    }

    fn ensure_configs_written(&mut self, opts: &WatchOptions<'_>, device: &UsbDevice) -> bool {
        if self.configured_device.as_ref() == Some(device) {
            return true;
        }
        match write_device_configs(
            opts.vendor,
            device,
            opts.sane_conf_dir,
            opts.scanbd_conf_dir,
        ) {
            Ok((sane_path, scanbd_path)) => {
                eprintln!(
                    "wrote config to {} and {}",
                    sane_path.display(),
                    scanbd_path.display()
                );
                self.configured_device = Some(device.clone());
                true
            }
            Err(e) => {
                eprintln!("error: {e}");
                false
            }
        }
    }

    fn prepare_and_start<S>(
        &mut self,
        opts: &WatchOptions<'_>,
        device: UsbDevice,
        sane_probe: &mut S,
        shutdown: &AtomicBool,
    ) -> bool
    where
        S: FnMut(&UsbDevice, &AtomicBool) -> SaneProbeResult,
    {
        if !self.ensure_configs_written(opts, &device) {
            return false;
        }

        match sane_probe(&device, shutdown) {
            SaneProbeResult::Ready(sane_name) => {
                eprintln!("{} scanner ready ({sane_name})", opts.vendor);
                self.wait_notice = WaitNotice::None;
            }
            SaneProbeResult::Unavailable => {
                if !self.probe_unavailable_logged {
                    eprintln!(
                        "warning: scanimage not found; skipping SANE readiness probe and using settle delay"
                    );
                    self.probe_unavailable_logged = true;
                }
            }
            SaneProbeResult::NotReady(reason) => {
                if self.wait_notice != WaitNotice::SaneNotReady {
                    eprintln!(
                        "waiting for {} scanner to become ready for SANE ({reason})...",
                        opts.vendor
                    );
                    self.wait_notice = WaitNotice::SaneNotReady;
                }
                return false;
            }
            SaneProbeResult::Interrupted => return true,
        }

        if sleep_interruptible(opts.settle_delay, shutdown) {
            return true;
        }

        match spawn_supervised(opts) {
            Ok(proc) => {
                self.child = Some(proc);
                self.current_device = Some(device);
                self.has_seen_device = true;
                self.wait_notice = WaitNotice::None;
            }
            Err(e) => {
                eprintln!("error: {e}");
            }
        }
        false
    }

    /// Reconcile the running child process with the newly detected USB device.
    /// Returns `true` if interrupted by `shutdown`.
    fn reconcile<S>(
        &mut self,
        opts: &WatchOptions<'_>,
        cmd_name: &str,
        detected: Option<UsbDevice>,
        sane_probe: &mut S,
        shutdown: &AtomicBool,
    ) -> bool
    where
        S: FnMut(&UsbDevice, &AtomicBool) -> SaneProbeResult,
    {
        match (&self.current_device, detected) {
            (Some(cur), Some(det)) if *cur == det => false,
            (Some(cur), Some(det)) => {
                eprintln!(
                    "{} scanner re-enumerated ({cur} -> {det}); restarting {cmd_name}",
                    opts.vendor
                );
                if let Some(mut proc) = self.child.take() {
                    stop_child(&mut proc, opts.grace_timeout);
                }
                self.current_device = None;
                self.wait_notice = WaitNotice::None;
                self.prepare_and_start(opts, det, sane_probe, shutdown)
            }
            (Some(cur), None) => {
                eprintln!(
                    "{} scanner offline ({cur}); stopping {cmd_name} and waiting for wake",
                    opts.vendor
                );
                if let Some(mut proc) = self.child.take() {
                    stop_child(&mut proc, opts.grace_timeout);
                }
                self.current_device = None;
                self.configured_device = None;
                self.wait_notice = WaitNotice::Offline;
                false
            }
            (None, Some(det)) => {
                if self.configured_device.as_ref() != Some(&det) {
                    if self.has_seen_device || self.wait_notice == WaitNotice::Offline {
                        eprintln!("{} scanner came online: {det}", opts.vendor);
                    } else {
                        eprintln!("{} scanner found: {det}", opts.vendor);
                    }
                    self.wait_notice = WaitNotice::None;
                }
                self.prepare_and_start(opts, det, sane_probe, shutdown)
            }
            (None, None) => {
                self.configured_device = None;
                if self.wait_notice != WaitNotice::Offline {
                    eprintln!(
                        "waiting for {} scanner to come online (matcher: {:?})...",
                        opts.vendor, opts.matcher
                    );
                    self.wait_notice = WaitNotice::Offline;
                }
                false
            }
        }
    }
}

fn watch_loop<F, S>(opts: &WatchOptions<'_>, mut probe: F, mut sane_probe: S, shutdown: &AtomicBool)
where
    F: FnMut() -> Result<String, String>,
    S: FnMut(&UsbDevice, &AtomicBool) -> SaneProbeResult,
{
    let cmd_name = opts
        .command
        .first()
        .map_or("supervised command", String::as_str);

    let mut state = WatchState::new();

    while !shutdown.load(Ordering::SeqCst) {
        state.reap_if_exited(cmd_name);

        match probe() {
            Ok(stdout) => {
                let detected = find_matching_device(&stdout, opts.matcher);
                if state.reconcile(opts, cmd_name, detected, &mut sane_probe, shutdown) {
                    break;
                }
            }
            Err(e) => {
                eprintln!("warning: {e}; keeping current state");
            }
        }

        if sleep_interruptible(opts.poll_interval, shutdown) {
            break;
        }
    }

    if let Some(mut proc) = state.child {
        eprintln!("shutting down {cmd_name}");
        stop_child(&mut proc, opts.grace_timeout);
    }
}

fn run(cli: &Cli) -> Result<(), String> {
    if cli.watch && cli.command.is_empty() {
        return Err(
            "--watch requires a command to supervise after '--' (e.g. discover-scanner --watch -- scanbd -d1 -f)"
                .into(),
        );
    }
    if !cli.watch && !cli.command.is_empty() {
        return Err("trailing command is only valid with --watch".into());
    }

    let env_vendor = std::env::var("SCAN_VENDOR").ok();
    let vendor = resolve_vendor(cli.vendor.as_deref(), env_vendor.as_deref(), &cli.config)?;
    let env_match = std::env::var("SCAN_USB_MATCH").ok();
    let matcher = resolve_usb_match(
        cli.usb_match.as_deref(),
        env_match.as_deref(),
        &cli.config,
        &vendor,
    )?;

    if cli.watch {
        install_signal_handlers();
        let opts = WatchOptions {
            vendor: &vendor,
            matcher: &matcher,
            sane_conf_dir: &cli.sane_conf_dir,
            scanbd_conf_dir: &cli.scanbd_conf_dir,
            command: &cli.command,
            poll_interval: Duration::from_secs(cli.poll_interval),
            settle_delay: Duration::from_secs(cli.settle_delay),
            grace_timeout: SHUTDOWN_GRACE_TIMEOUT,
        };
        watch_loop(
            &opts,
            run_lsusb,
            |dev, stop| {
                ensure_usb_device_node(dev);
                probe_sane_ready(&vendor, dev, stop)
            },
            &SHUTDOWN,
        );
        return Ok(());
    }

    let stdout = run_lsusb()?;
    let device = find_matching_device(&stdout, &matcher).ok_or_else(|| {
        format!(
            "{vendor} scanner not found in lsusb output (matcher: {matcher:?}); if the SANE \
             backend name is not in the device description, set SCAN_USB_MATCH"
        )
    })?;

    eprintln!("{vendor} scanner found: {device}");
    ensure_usb_device_node(&device);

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
                bus: "001".into(),
                dev: "004".into(),
                vid: "04c5".into(),
                pid: "1156".into(),
            }
        );
    }

    #[test]
    fn finds_case_insensitive() {
        let device = find_device(SAMPLE_LSUSB, "FUJITSU").unwrap();
        assert_eq!(
            device,
            UsbDevice {
                bus: "001".into(),
                dev: "004".into(),
                vid: "04c5".into(),
                pid: "1156".into(),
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
                bus: "001".into(),
                dev: "002".into(),
                vid: "aaaa".into(),
                pid: "bbbb".into(),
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
        let original_dll = sane_dir.join("dll.conf");
        std::fs::write(&original_dll, "fujitsu\nescl\n").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&original_sane, scanbd_dir.join("fujitsu.conf")).unwrap();
            std::os::unix::fs::symlink(&original_dll, scanbd_dir.join("dll.conf")).unwrap();
        }

        let device = UsbDevice {
            bus: "001".into(),
            dev: "004".into(),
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
        assert_eq!(
            std::fs::read_to_string(sane_dir.join("dll.conf")).unwrap(),
            "fujitsu\n"
        );
        assert_eq!(
            std::fs::read_to_string(scanbd_dir.join("dll.conf")).unwrap(),
            "fujitsu\n"
        );
        assert!(
            !std::fs::symlink_metadata(scanbd_dir.join("dll.conf"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    const NON_FUJITSU_LSUSB: &str = "\
Bus 001 Device 001: ID 1d6b:0002 Linux Foundation 2.0 root hub
Bus 001 Device 005: ID 1083:1660 Canon Electronics, Inc. DR-C225
Bus 001 Device 006: ID 04b8:0150 Seiko Epson Corp. ES-400";

    #[test]
    fn sane_backend_name_alone_misses_differently_described_scanner() {
        assert_eq!(find_device(NON_FUJITSU_LSUSB, "canon_dr"), None);
    }

    #[test]
    fn usb_match_by_description_finds_scanner() {
        let matcher = parse_usb_match("Canon Electronics").unwrap();
        let device = find_matching_device(NON_FUJITSU_LSUSB, &matcher).unwrap();
        assert_eq!(
            device,
            UsbDevice {
                bus: "001".into(),
                dev: "005".into(),
                vid: "1083".into(),
                pid: "1660".into(),
            }
        );
    }

    #[test]
    fn usb_match_by_vid_and_pid_finds_scanner() {
        let by_vid = parse_usb_match("04B8").unwrap();
        assert_eq!(
            by_vid,
            UsbMatch::Id {
                vid: "04b8".into(),
                pid: None
            }
        );
        assert_eq!(
            find_matching_device(NON_FUJITSU_LSUSB, &by_vid)
                .unwrap()
                .pid,
            "0150"
        );

        let by_vid_pid = parse_usb_match("1083:1660").unwrap();
        assert_eq!(
            find_matching_device(NON_FUJITSU_LSUSB, &by_vid_pid)
                .unwrap()
                .vid,
            "1083"
        );

        let wrong_pid = parse_usb_match("1083:ffff").unwrap();
        assert_eq!(find_matching_device(NON_FUJITSU_LSUSB, &wrong_pid), None);
    }

    #[test]
    fn usb_match_rejects_malformed_ids_and_empty() {
        assert!(parse_usb_match("").is_err());
        assert!(parse_usb_match("1083:16").is_err());
        assert!(parse_usb_match("zz:zz").is_err());
    }

    #[test]
    fn resolve_usb_match_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "[scan]\nvendor = \"canon_dr\"\nusb_match = \"1083\"\n",
        )
        .unwrap();

        assert_eq!(
            resolve_usb_match(Some("04b8"), Some("abcd"), &cfg, "canon_dr").unwrap(),
            UsbMatch::Id {
                vid: "04b8".into(),
                pid: None
            }
        );
        assert_eq!(
            resolve_usb_match(None, Some("abcd"), &cfg, "canon_dr").unwrap(),
            UsbMatch::Id {
                vid: "abcd".into(),
                pid: None
            }
        );
        assert_eq!(
            resolve_usb_match(None, None, &cfg, "canon_dr").unwrap(),
            UsbMatch::Id {
                vid: "1083".into(),
                pid: None
            }
        );
        assert_eq!(
            resolve_usb_match(None, None, &dir.path().join("missing.toml"), "fujitsu").unwrap(),
            UsbMatch::Description("fujitsu".into())
        );
    }

    #[test]
    fn watch_rejects_missing_or_unexpected_command() {
        let cli_watch_no_cmd = Cli::try_parse_from(["discover-scanner", "--watch"]).unwrap();
        assert!(run(&cli_watch_no_cmd).is_err());

        let cli_cmd_no_watch =
            Cli::try_parse_from(["discover-scanner", "--", "scanbd", "-f"]).unwrap();
        assert!(run(&cli_cmd_no_watch).is_err());
    }

    #[cfg(unix)]
    fn make_mock_daemon(dir: &Path) -> (Vec<String>, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let log_path = dir.join("daemon.log");
        let script_path = dir.join("mock-daemon.sh");
        let script = format!(
            "#!/bin/sh\n\
             trap 'echo stop >> {log}; exit 0' TERM INT\n\
             echo start >> {log}\n\
             while true; do sleep 0.05; done\n",
            log = log_path.display()
        );
        std::fs::write(&script_path, script).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        (vec![script_path.to_string_lossy().into_owned()], log_path)
    }

    #[cfg(unix)]
    #[test]
    fn watch_restarts_daemon_across_sleep_and_wake() {
        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let (cmd, log_path) = make_mock_daemon(tmp.path());
        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(20),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let wake_lsusb = "\
Bus 001 Device 001: ID 1d6b:0002 Linux Foundation 2.0 root hub
Bus 001 Device 005: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500";
        let asleep_lsusb = "Bus 001 Device 001: ID 1d6b:0002 Linux Foundation 2.0 root hub";

        let sequence: Vec<Result<String, String>> = vec![
            Ok(SAMPLE_LSUSB.into()), // online at 001:004 -> start #1
            Ok(SAMPLE_LSUSB.into()), // still 001:004 -> no-op
            Ok(asleep_lsusb.into()), // sleep -> stop #1
            Ok(asleep_lsusb.into()), // still asleep -> no-op
            Ok(wake_lsusb.into()),   // wake at 001:005 -> start #2
            Ok(wake_lsusb.into()),   // still 001:005 -> no-op
        ];

        let shutdown = AtomicBool::new(false);
        let mut idx = 0usize;
        watch_loop(
            &opts,
            || {
                let res = sequence[idx].clone();
                idx += 1;
                if idx >= sequence.len() {
                    // Let the final tick finish its transition, then shut down on sleep.
                    shutdown.store(true, Ordering::SeqCst);
                }
                res
            },
            |_, _| SaneProbeResult::Ready("fujitsu:ScanSnap S1500:1".into()),
            &shutdown,
        );

        let events: Vec<String> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(events, vec!["start", "stop", "start", "stop"]);
        assert_eq!(
            std::fs::read_to_string(sane_dir.join("fujitsu.conf")).unwrap(),
            "usb 0x04c5 0x1156\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn watch_restarts_daemon_on_fast_reenumeration_and_ignores_transient_lsusb_error() {
        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let (cmd, log_path) = make_mock_daemon(tmp.path());
        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(20),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let reenum_lsusb = "Bus 001 Device 006: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500";
        let sequence: Vec<Result<String, String>> = vec![
            Ok(SAMPLE_LSUSB.into()),           // start #1 (001:004)
            Err("transient lsusb err".into()), // must NOT stop daemon
            Ok(reenum_lsusb.into()),           // 001:004 -> 001:006 -> stop #1, start #2
            Ok(reenum_lsusb.into()),           // steady state at 001:006 -> no-op
        ];

        let shutdown = AtomicBool::new(false);
        let mut idx = 0usize;
        watch_loop(
            &opts,
            || {
                let res = sequence[idx].clone();
                idx += 1;
                if idx >= sequence.len() {
                    shutdown.store(true, Ordering::SeqCst);
                }
                res
            },
            |_, _| SaneProbeResult::Ready("fujitsu:ScanSnap S1500:1".into()),
            &shutdown,
        );

        let events: Vec<String> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(events, vec!["start", "stop", "start", "stop"]);
    }

    #[cfg(unix)]
    #[test]
    fn watch_waits_when_scanner_asleep_at_startup() {
        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let (cmd, log_path) = make_mock_daemon(tmp.path());
        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(20),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let sequence: Vec<Result<String, String>> = vec![
            Ok(String::new()),       // asleep at startup -> wait
            Ok(String::new()),       // still asleep
            Ok(SAMPLE_LSUSB.into()), // wakes up -> start #1
            Ok(SAMPLE_LSUSB.into()), // steady state -> no-op
        ];

        let shutdown = AtomicBool::new(false);
        let mut idx = 0usize;
        watch_loop(
            &opts,
            || {
                let res = sequence[idx].clone();
                idx += 1;
                if idx >= sequence.len() {
                    shutdown.store(true, Ordering::SeqCst);
                }
                res
            },
            |_, _| SaneProbeResult::Ready("fujitsu:ScanSnap S1500:1".into()),
            &shutdown,
        );

        let events: Vec<String> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(events, vec!["start", "stop"]);
    }

    #[cfg(unix)]
    #[test]
    fn watch_waits_for_sane_readiness_before_starting_daemon() {
        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let (cmd, log_path) = make_mock_daemon(tmp.path());
        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(20),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let shutdown = AtomicBool::new(false);
        let mut usb_ticks = 0usize;
        let mut probe_calls = 0usize;
        watch_loop(
            &opts,
            || {
                usb_ticks += 1;
                if usb_ticks >= 4 {
                    shutdown.store(true, Ordering::SeqCst);
                }
                Ok(SAMPLE_LSUSB.into())
            },
            |_, _| {
                probe_calls += 1;
                if probe_calls < 3 {
                    // Simulate scanner still warming up on first two polls after USB enum.
                    SaneProbeResult::NotReady("firmware warming up".into())
                } else {
                    SaneProbeResult::Ready("fujitsu:ScanSnap S1500:32941".into())
                }
            },
            &shutdown,
        );

        assert_eq!(probe_calls, 3);
        let events: Vec<String> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(events, vec!["start", "stop"]);
    }

    #[cfg(unix)]
    #[test]
    fn watch_restarts_daemon_after_unexpected_exit() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let sane_dir = tmp.path().join("sane.d");
        let scanbd_dir = tmp.path().join("scanbd");
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let log_path = tmp.path().join("crash.log");
        let script_path = tmp.path().join("exiting-daemon.sh");
        let script = format!("#!/bin/sh\necho run >> {}\nexit 1\n", log_path.display());
        std::fs::write(&script_path, script).unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cmd = vec![script_path.to_string_lossy().into_owned()];

        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(40),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let shutdown = AtomicBool::new(false);
        let mut ticks = 0usize;
        watch_loop(
            &opts,
            || {
                ticks += 1;
                if ticks >= 3 {
                    shutdown.store(true, Ordering::SeqCst);
                }
                Ok(SAMPLE_LSUSB.into())
            },
            |_, _| SaneProbeResult::Ready("fujitsu:ScanSnap S1500:1".into()),
            &shutdown,
        );

        let runs = std::fs::read_to_string(&log_path).unwrap().lines().count();
        assert!(
            runs >= 2,
            "expected daemon to be restarted, got {runs} runs"
        );
    }

    #[test]
    fn resolves_usb_dev_numbers_from_sysfs_and_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let dev_dir = tmp.path().join("6-1");
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(dev_dir.join("busnum"), "6\n").unwrap();
        std::fs::write(dev_dir.join("devnum"), "3\n").unwrap();
        std::fs::write(dev_dir.join("dev"), "189:642\n").unwrap();

        assert_eq!(resolve_usb_dev_numbers(tmp.path(), 6, 3), Some((189, 642)));
        // Fallback formula when sysfs entry is absent: (bus - 1) * 128 + (dev - 1)
        assert_eq!(resolve_usb_dev_numbers(tmp.path(), 1, 4), Some((189, 3)));
        assert_eq!(resolve_usb_dev_numbers(tmp.path(), 0, 1), None);
    }
}

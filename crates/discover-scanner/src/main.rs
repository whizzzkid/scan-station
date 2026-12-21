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

/// Resolve Linux USB character device `(major, minor)` from sysfs, falling back
/// to the standard Linux USB formula (`189`, `(bus - 1) * 128 + (dev - 1)`).
#[cfg(any(target_os = "linux", test))]
fn resolve_usb_dev_numbers(sysfs_root: &Path, bus: u32, dev: u32) -> Option<(u32, u32)> {
    let read_u32 = |p: PathBuf| std::fs::read_to_string(p).ok()?.trim().parse::<u32>().ok();
    if let Ok(entries) = std::fs::read_dir(sysfs_root) {
        for dir in entries.flatten().map(|e| e.path()) {
            if read_u32(dir.join("busnum")) == Some(bus)
                && read_u32(dir.join("devnum")) == Some(dev)
                && let Ok(s) = std::fs::read_to_string(dir.join("dev"))
                && let Some((maj, min)) = s.trim().split_once(':')
                && let (Ok(maj), Ok(min)) = (maj.parse(), min.parse())
            {
                return Some((maj, min));
            }
        }
    }
    (bus >= 1 && (1..=128).contains(&dev)).then(|| (189, (bus - 1) * 128 + (dev - 1)))
}

/// Ensure `/dev/bus/usb/<bus>/<dev>` exists in the container (privileged containers
/// without a `/dev/bus/usb` bind mount have a static `/dev` snapshot from startup).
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
    let node = bus_dir.join(format!("{dev:03}"));
    let rdev = libc::makedev(major, minor);

    if let Ok(meta) = std::fs::symlink_metadata(&node) {
        if meta.file_type().is_char_device() && meta.rdev() == rdev {
            return;
        }
        let _ = std::fs::remove_file(&node);
    }
    if std::fs::create_dir_all(&bus_dir).is_err() {
        return;
    }
    let Ok(c_path) = CString::new(node.as_os_str().as_bytes()) else {
        return;
    };
    // SAFETY: `c_path` is a NUL-terminated path and `mknod` creates a char device node.
    if unsafe { libc::mknod(c_path.as_ptr(), libc::S_IFCHR | 0o664, rdev) } == 0 {
        eprintln!(
            "created USB device node {} ({major}:{minor})",
            node.display()
        );
    } else {
        let err = std::io::Error::last_os_error();
        eprintln!(
            "warning: {} missing and mknod failed ({err}); mount /dev/bus/usb:/dev/bus/usb or run privileged",
            node.display()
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
        return Err(format!(
            "lsusb failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn sleep_interruptible(duration: Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now() + duration;
    while !shutdown.load(Ordering::SeqCst) {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep(deadline.saturating_duration_since(now).min(SLEEP_SLICE));
    }
    true
}

fn stop_child(child: &mut Child, grace_timeout: Duration) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: Sending SIGTERM to our own live child PID is safe.
        unsafe { libc::kill(pid, libc::SIGTERM) };
    }
    let deadline = Instant::now() + grace_timeout;
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() >= deadline {
            eprintln!("warning: supervised process did not exit after SIGTERM; sending SIGKILL");
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        std::thread::sleep(CHILD_STOP_POLL);
    }
}

enum SaneProbe {
    Ready(String),
    NotReady(&'static str),
    Unavailable,
}

fn run_timed(
    cmd: &mut Command,
    capture: bool,
    shutdown: &AtomicBool,
) -> Result<Option<String>, std::io::ErrorKind> {
    cmd.stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    let mut child = cmd.spawn().map_err(|e| e.kind())?;
    let deadline = Instant::now() + SANE_PROBE_TIMEOUT;
    loop {
        if shutdown.load(Ordering::SeqCst) || Instant::now() >= deadline {
            stop_child(&mut child, Duration::from_secs(1));
            return Ok(None);
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut out = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                return Ok(Some(out));
            }
            Ok(Some(_)) | Err(_) => return Ok(None),
            Ok(None) => std::thread::sleep(CHILD_STOP_POLL),
        }
    }
}

/// Verify SANE's `<vendor>` backend can discover and open the scanner before starting `scanbd`.
fn probe_sane_ready(vendor: &str, device: &UsbDevice, shutdown: &AtomicBool) -> SaneProbe {
    let dir = std::env::temp_dir().join("discover-scanner-sane-probe");
    if std::fs::create_dir_all(&dir).is_err()
        || std::fs::write(dir.join("dll.conf"), format!("{vendor}\n")).is_err()
        || std::fs::write(
            dir.join(format!("{vendor}.conf")),
            format!("usb 0x{} 0x{}\n", device.vid, device.pid),
        )
        .is_err()
    {
        return SaneProbe::NotReady("failed to write SANE probe config");
    }

    let mut list = Command::new("scanimage");
    list.args(["-f", "%d%n"]).env("SANE_CONFIG_DIR", &dir);
    let dev = match run_timed(&mut list, true, shutdown) {
        Ok(Some(out)) => match out.lines().map(str::trim).find(|l| !l.is_empty()) {
            Some(d) => d.to_owned(),
            None => return SaneProbe::NotReady("SANE backend has not detected scanner yet"),
        },
        Ok(None) => return SaneProbe::NotReady("scanimage listing failed or timed out"),
        Err(std::io::ErrorKind::NotFound) => return SaneProbe::Unavailable,
        Err(_) => return SaneProbe::NotReady("failed to execute scanimage"),
    };

    let mut open = Command::new("scanimage");
    open.args(["-d", &dev, "-A"]).env("SANE_CONFIG_DIR", &dir);
    match run_timed(&mut open, false, shutdown) {
        Ok(Some(_)) => SaneProbe::Ready(dev),
        Ok(None) | Err(_) => SaneProbe::NotReady("sane_open failed or timed out"),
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

fn try_start_daemon(
    opts: &WatchOptions<'_>,
    program: &str,
    args: &[String],
    device: &UsbDevice,
    sane_probe: &mut impl FnMut(&UsbDevice, &AtomicBool) -> SaneProbe,
    last_notice: &mut u8,
    shutdown: &AtomicBool,
) -> Option<Child> {
    match sane_probe(device, shutdown) {
        SaneProbe::Ready(name) => eprintln!("{} scanner ready ({name})", opts.vendor),
        SaneProbe::Unavailable => {}
        SaneProbe::NotReady(reason) => {
            if *last_notice != 2 {
                eprintln!(
                    "waiting for {} scanner to become ready for SANE ({reason})...",
                    opts.vendor
                );
                *last_notice = 2;
            }
            return None;
        }
    }
    if sleep_interruptible(opts.settle_delay, shutdown) {
        return None;
    }
    eprintln!("starting {}", opts.command.join(" "));
    match Command::new(program).args(args).spawn() {
        Ok(proc) => {
            *last_notice = 0;
            Some(proc)
        }
        Err(e) => {
            eprintln!("error: failed to start {program}: {e}");
            None
        }
    }
}

fn watch_loop<F, S>(opts: &WatchOptions<'_>, mut probe: F, mut sane_probe: S, shutdown: &AtomicBool)
where
    F: FnMut() -> Result<String, String>,
    S: FnMut(&UsbDevice, &AtomicBool) -> SaneProbe,
{
    let Some((program, args)) = opts.command.split_first() else {
        return;
    };
    let mut child: Option<Child> = None;
    let mut active: Option<UsbDevice> = None;
    let mut configured: Option<UsbDevice> = None;
    let mut last_notice: u8 = 0; // 0 = none, 1 = offline, 2 = sane not ready

    while !shutdown.load(Ordering::SeqCst) {
        if let Some(ref mut proc) = child
            && !matches!(proc.try_wait(), Ok(None))
        {
            eprintln!("{program} exited unexpectedly; will restart while scanner is online");
            child = None;
            active = None;
        }

        match probe() {
            Ok(stdout) => match (&active, find_matching_device(&stdout, opts.matcher)) {
                (Some(cur), Some(det)) if *cur == det => {}
                (cur, Some(det)) => {
                    if let Some(prev) = cur {
                        eprintln!(
                            "{} scanner re-enumerated ({prev} -> {det}); restarting {program}",
                            opts.vendor
                        );
                        if let Some(mut proc) = child.take() {
                            stop_child(&mut proc, opts.grace_timeout);
                        }
                        active = None;
                    }
                    if configured.as_ref() != Some(&det) {
                        eprintln!("{} scanner online: {det}", opts.vendor);
                        match write_device_configs(
                            opts.vendor,
                            &det,
                            opts.sane_conf_dir,
                            opts.scanbd_conf_dir,
                        ) {
                            Ok((a, b)) => {
                                eprintln!("wrote config to {} and {}", a.display(), b.display());
                                configured = Some(det.clone());
                                last_notice = 0;
                            }
                            Err(e) => eprintln!("error: {e}"),
                        }
                    }
                    if configured.as_ref() == Some(&det)
                        && let Some(proc) = try_start_daemon(
                            opts,
                            program,
                            args,
                            &det,
                            &mut sane_probe,
                            &mut last_notice,
                            shutdown,
                        )
                    {
                        child = Some(proc);
                        active = Some(det);
                    }
                }
                (Some(cur), None) => {
                    eprintln!(
                        "{} scanner offline ({cur}); stopping {program} and waiting for wake",
                        opts.vendor
                    );
                    if let Some(mut proc) = child.take() {
                        stop_child(&mut proc, opts.grace_timeout);
                    }
                    active = None;
                    configured = None;
                    last_notice = 1;
                }
                (None, None) => {
                    configured = None;
                    if last_notice != 1 {
                        eprintln!(
                            "waiting for {} scanner to come online (matcher: {:?})...",
                            opts.vendor, opts.matcher
                        );
                        last_notice = 1;
                    }
                }
            },
            Err(e) => eprintln!("warning: {e}; keeping current state"),
        }

        if sleep_interruptible(opts.poll_interval, shutdown) {
            break;
        }
    }

    if let Some(mut proc) = child {
        eprintln!("shutting down {program}");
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
    fn run_watch_scenario(
        script_body: &str,
        sequence: &[Result<&str, &str>],
        mut sane_probe: impl FnMut(&UsbDevice, &AtomicBool) -> SaneProbe,
    ) -> (Vec<String>, tempfile::TempDir) {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let (sane_dir, scanbd_dir) = (tmp.path().join("sane.d"), tmp.path().join("scanbd"));
        std::fs::create_dir_all(&sane_dir).unwrap();
        std::fs::create_dir_all(&scanbd_dir).unwrap();

        let log_path = tmp.path().join("daemon.log");
        let script_path = tmp.path().join("mock-daemon.sh");
        std::fs::write(
            &script_path,
            script_body.replace("{log}", &log_path.display().to_string()),
        )
        .unwrap();
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cmd = vec![script_path.to_string_lossy().into_owned()];
        let matcher = UsbMatch::Description("fujitsu".into());
        let opts = WatchOptions {
            vendor: "fujitsu",
            matcher: &matcher,
            sane_conf_dir: &sane_dir,
            scanbd_conf_dir: &scanbd_dir,
            command: &cmd,
            poll_interval: Duration::from_millis(30),
            settle_delay: Duration::ZERO,
            grace_timeout: Duration::from_secs(2),
        };

        let shutdown = AtomicBool::new(false);
        let mut idx = 0usize;
        watch_loop(
            &opts,
            || {
                let res = sequence[idx].map(str::to_owned).map_err(str::to_owned);
                idx += 1;
                if idx >= sequence.len() {
                    shutdown.store(true, Ordering::SeqCst);
                }
                res
            },
            &mut sane_probe,
            &shutdown,
        );

        let events = std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        (events, tmp)
    }

    #[cfg(unix)]
    const MOCK_DAEMON: &str = "#!/bin/sh\ntrap 'echo stop >> {log}; exit 0' TERM INT\necho start >> {log}\nwhile true; do sleep 0.05; done\n";

    #[cfg(unix)]
    #[test]
    fn watch_handles_sleep_wake_reenumeration_startup_and_errors() {
        let wake = "Bus 001 Device 005: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500";
        let reenum = "Bus 001 Device 006: ID 04c5:1156 Fujitsu, Ltd ScanSnap S1500";
        let ready = |_: &UsbDevice, _: &AtomicBool| SaneProbe::Ready("fujitsu:S1500:1".into());

        // Online -> sleep -> wake on new USB devnum
        let (events, tmp) = run_watch_scenario(
            MOCK_DAEMON,
            &[
                Ok(SAMPLE_LSUSB),
                Ok(SAMPLE_LSUSB),
                Ok(""),
                Ok(""),
                Ok(wake),
                Ok(wake),
            ],
            ready,
        );
        assert_eq!(events, vec!["start", "stop", "start", "stop"]);
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("sane.d/fujitsu.conf")).unwrap(),
            "usb 0x04c5 0x1156\n"
        );

        // Transient lsusb error keeps daemon alive; fast re-enumeration restarts it
        let (events, _) = run_watch_scenario(
            MOCK_DAEMON,
            &[Ok(SAMPLE_LSUSB), Err("transient"), Ok(reenum), Ok(reenum)],
            ready,
        );
        assert_eq!(events, vec!["start", "stop", "start", "stop"]);

        // Asleep at startup -> waits until scanner appears
        let (events, _) = run_watch_scenario(
            MOCK_DAEMON,
            &[Ok(""), Ok(""), Ok(SAMPLE_LSUSB), Ok(SAMPLE_LSUSB)],
            ready,
        );
        assert_eq!(events, vec!["start", "stop"]);

        // Waits for SANE readiness probe before starting daemon
        let mut calls = 0usize;
        let (events, _) = run_watch_scenario(MOCK_DAEMON, &[Ok(SAMPLE_LSUSB); 4], |_, _| {
            calls += 1;
            if calls < 3 {
                SaneProbe::NotReady("warming up")
            } else {
                SaneProbe::Ready("fujitsu:S1500:1".into())
            }
        });
        assert_eq!(calls, 3);
        assert_eq!(events, vec!["start", "stop"]);

        // Restarts daemon after unexpected exit
        let (runs, _) = run_watch_scenario(
            "#!/bin/sh\necho run >> {log}\nexit 1\n",
            &[Ok(SAMPLE_LSUSB); 3],
            ready,
        );
        assert!(runs.len() >= 2, "expected restart, got {} runs", runs.len());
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

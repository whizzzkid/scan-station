mod cli;

use clap::Parser;
use cli::{Cli, Command};
use scan_station::backends::{self, Uploader};
use scan_station::config::{self, AppConfig};
use scan_station::error::ScanStationError;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};

fn setup_tracing(verbosity: u8) {
    let level = match verbosity {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };

    let filter = format!("scan_station={level},discover_scanner={level}");

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(filter)),
        )
        .with_target(false)
        .init();
}

fn ensure_backends_configured(backends: &[config::BackendConfig]) -> Result<(), ScanStationError> {
    if backends.is_empty() {
        return Err(ScanStationError::Config(
            "no upload backends configured".into(),
        ));
    }
    Ok(())
}

/// How `scan` hands the finished PDF to the uploader.
enum UploadMode {
    /// Skip uploading (`--no-upload`).
    Skip,
    /// Upload in this process before exiting.
    Inline,
    /// Re-exec `scan-station upload --remove` detached and exit right away.
    Background(BackgroundUpload),
}

/// What the detached upload process needs to load the same config.
struct BackgroundUpload {
    config: PathBuf,
    verbose: u8,
}

impl BackgroundUpload {
    fn command(&self, exe: &Path, pdf: &Path) -> std::process::Command {
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--config").arg(&self.config);
        if self.verbose > 0 {
            cmd.arg(format!("-{}", "v".repeat(usize::from(self.verbose))));
        }
        cmd.arg("upload").arg("--remove").arg(pdf);
        cmd.stdin(Stdio::null());
        cmd
    }

    /// Start the upload without waiting for it. The child outlives this
    /// process and is reaped by the container's init.
    #[allow(
        clippy::zombie_processes,
        reason = "the upload must outlive scan-station so scanbd can return"
    )]
    fn spawn(&self, pdf: &Path) -> std::io::Result<u32> {
        let exe = std::env::current_exe()?;
        Ok(self.command(&exe, pdf).spawn()?.id())
    }
}

/// Delete a PDF that is safely stored; failure only leaves a temp file behind.
async fn remove_stored(path: &Path) {
    if let Err(e) = tokio::fs::remove_file(path).await {
        tracing::warn!(path = %path.display(), "failed to remove temp file: {e}");
    }
}

async fn run_scan(
    app_config: &mut AppConfig,
    vendor: Option<String>,
    dpi: Option<u32>,
    mode: Option<String>,
    upload_mode: UploadMode,
) -> Result<(), ScanStationError> {
    if let Some(v) = vendor {
        app_config.scan.vendor = v;
    }
    if let Some(d) = dpi {
        app_config.scan.dpi = d;
    }
    if let Some(m) = mode {
        app_config.scan.mode = m;
    }
    config::validate(app_config)?;

    // Validate and construct upload backends before starting the physical scan
    let uploader = if matches!(upload_mode, UploadMode::Skip) {
        None
    } else {
        ensure_backends_configured(&app_config.backends)?;
        Some(Uploader::from_configs(
            &app_config.backends,
            &app_config.fallback_backends,
        )?)
    };

    let pdf_path = scan_station::scan::run(&app_config.scan).await?;
    let file_size = tokio::fs::metadata(&pdf_path).await.map_or(0, |m| m.len());
    tracing::info!(
        path = %pdf_path.display(),
        size_bytes = file_size,
        "scan produced"
    );

    let Some(uploader) = uploader else {
        tracing::info!("--no-upload: skipping backend uploads");
        return Ok(());
    };

    if let UploadMode::Background(background) = &upload_mode {
        match background.spawn(&pdf_path) {
            Ok(pid) => {
                tracing::info!(pid, path = %pdf_path.display(), "upload continues in background");
                return Ok(());
            }
            Err(e) => tracing::warn!("cannot start background upload, uploading inline: {e}"),
        }
    }

    tracing::info!(
        backends = uploader.backends().len(),
        names = %uploader.backends().iter().map(|b| b.name()).collect::<Vec<_>>().join(", "),
        "uploading to backends"
    );
    let report = upload_report(&uploader, app_config, &pdf_path).await;

    match check_results(&report) {
        Ok(()) => {
            remove_stored(&pdf_path).await;
            Ok(())
        }
        Err(err) => {
            tracing::warn!(
                path = %pdf_path.display(),
                "preserving scanned PDF after upload failure; retry with `scan-station upload {}`",
                pdf_path.display()
            );
            Err(err)
        }
    }
}

async fn run_upload(
    app_config: &AppConfig,
    file: &Path,
    remove: bool,
) -> Result<(), ScanStationError> {
    if !file.exists() {
        return Err(ScanStationError::FileNotFound(file.to_path_buf()));
    }
    ensure_backends_configured(&app_config.backends)?;

    tracing::info!(path = %file.display(), "uploading existing file");
    let uploader = Uploader::from_configs(&app_config.backends, &app_config.fallback_backends)?;
    tracing::info!(
        backends = uploader.backends().len(),
        names = %uploader.backends().iter().map(|b| b.name()).collect::<Vec<_>>().join(", "),
        "uploading to backends"
    );
    let report = upload_report(&uploader, app_config, file).await;
    if let Err(err) = check_results(&report) {
        if remove {
            tracing::warn!(
                path = %file.display(),
                "keeping file after upload failure; retry with `scan-station upload --remove {}`",
                file.display()
            );
        }
        return Err(err);
    }
    if remove {
        remove_stored(file).await;
    }
    Ok(())
}

async fn upload_report(
    uploader: &Uploader,
    app_config: &AppConfig,
    path: &Path,
) -> backends::UploadReport {
    let retries = backends::extract_retry_configs(&app_config.backends);
    let fallback_retries = backends::extract_retry_configs(&app_config.fallback_backends);
    uploader
        .upload_with_fallback(path, &retries, &fallback_retries)
        .await
}

async fn run_validate(app_config: &AppConfig) -> Result<(), ScanStationError> {
    ensure_backends_configured(&app_config.backends)?;
    let uploader = Uploader::from_configs(&app_config.backends, &app_config.fallback_backends)?;
    let mut all_ok = true;

    for (role, list) in [
        ("primary", uploader.backends()),
        ("fallback", uploader.fallbacks()),
    ] {
        for backend in list {
            match backend.validate().await {
                Ok(()) => tracing::info!(backend = backend.name(), role, "ok"),
                Err(e) => {
                    tracing::error!(backend = backend.name(), role, "failed: {e}");
                    all_ok = false;
                }
            }
        }
    }

    if !all_ok {
        return Err(ScanStationError::Config(
            "one or more backends failed validation".into(),
        ));
    }
    Ok(())
}

async fn run(cli: Cli) -> Result<(), ScanStationError> {
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        config = %cli.config.display(),
        "scan-station starting"
    );

    let mut app_config = config::load(&cli.config)?;

    match cli.command {
        Command::Scan {
            vendor,
            dpi,
            mode,
            no_upload,
            background_upload,
        } => {
            let upload_mode = if no_upload {
                UploadMode::Skip
            } else if background_upload {
                UploadMode::Background(BackgroundUpload {
                    config: cli.config,
                    verbose: cli.verbose,
                })
            } else {
                UploadMode::Inline
            };
            run_scan(&mut app_config, vendor, dpi, mode, upload_mode).await
        }
        Command::Upload { file, remove } => run_upload(&app_config, &file, remove).await,
        Command::Validate => run_validate(&app_config).await,
    }
}

fn log_results(results: &[backends::UploadResult], role: &str) {
    for r in results {
        if r.success {
            tracing::info!(
                backend = %r.backend_name,
                role,
                duration_ms = r.duration.as_millis(),
                "upload ok"
            );
        } else {
            tracing::error!(
                backend = %r.backend_name,
                role,
                duration_ms = r.duration.as_millis(),
                error = %r.message,
                "upload failed"
            );
        }
    }
}

/// Log upload results and return an error unless the scan is safely stored.
///
/// A primary failure is tolerated only when a fallback backend accepted the file.
fn check_results(report: &backends::UploadReport) -> Result<(), ScanStationError> {
    log_results(&report.primary, "primary");
    log_results(&report.fallback, "fallback");

    let failed = report.primary.iter().filter(|r| !r.success).count();
    tracing::info!(
        succeeded = report.primary.len() - failed,
        failed,
        total = report.primary.len(),
        "upload complete"
    );

    if report.primary_ok() {
        return Ok(());
    }
    if report.is_stored() {
        tracing::warn!(
            failed,
            "{failed} primary backend(s) failed but the scan was saved to a fallback backend"
        );
        return Ok(());
    }
    Err(ScanStationError::Upload {
        backend: "multiple".into(),
        source: format!(
            "{failed} of {} backends failed and no fallback backend accepted the file",
            report.primary.len()
        )
        .into(),
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    setup_tracing(cli.verbose);

    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scan_station::config::{
        BackendConfig, FilesystemConfig, PageOrder, RetryConfig, ScanConfig,
    };
    use std::path::PathBuf;

    #[tokio::test]
    async fn scan_rejects_empty_backends_before_touching_scanner() {
        let mut cfg = AppConfig {
            scan: ScanConfig {
                scan_program: "/definitely/does/not/exist/scan".into(),
                ..ScanConfig::default()
            },
            backends: vec![],
            fallback_backends: vec![],
        };

        let err = run_scan(&mut cfg, None, None, None, UploadMode::Inline)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no upload backends configured"),
            "got: {err}"
        );
    }

    fn no_retry() -> RetryConfig {
        RetryConfig {
            max_retries: 0,
            retry_delay_ms: 1,
        }
    }

    /// A directory path that can never be created (its parent is a regular file).
    fn unwritable_dir(base: &Path) -> PathBuf {
        let blocker = base.join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        blocker.join("sub")
    }

    #[cfg(unix)]
    async fn write_mock_scanner(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;

        let script = dir.join("mock-scan.sh");
        tokio::fs::write(
            &script,
            "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else shift; fi\ndone\nprintf '%%PDF-1.4\\n' > \"$out\"\n",
        )
        .await
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(mock_scanner_exec)]
    async fn scan_falls_back_when_primary_backend_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let script = write_mock_scanner(tmp.path()).await;
        let tmp_scans = tmp.path().join("tmp-scans");
        let fallback_dir = tmp.path().join("fallback");

        let mut cfg = AppConfig {
            scan: ScanConfig {
                scan_program: script.to_string_lossy().into_owned(),
                tmp_dir: tmp_scans.clone(),
                // The mock emits a stub PDF; orientation is covered in scan.rs.
                rotate: 0,
                page_order: PageOrder::Normal,
                ..ScanConfig::default()
            },
            backends: vec![BackendConfig::Filesystem(FilesystemConfig {
                path: unwritable_dir(tmp.path()),
                retry: no_retry(),
            })],
            fallback_backends: vec![BackendConfig::Filesystem(FilesystemConfig {
                path: fallback_dir.clone(),
                retry: no_retry(),
            })],
        };

        run_scan(&mut cfg, None, None, None, UploadMode::Inline)
            .await
            .expect("fallback backend should keep the scan");

        let saved: Vec<_> = std::fs::read_dir(&fallback_dir)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(saved.len(), 1, "PDF must land in the fallback backend");
        let left: Vec<_> = std::fs::read_dir(&tmp_scans)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert!(left.is_empty(), "temp PDF is cleaned once safely stored");
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(mock_scanner_exec)]
    async fn scan_preserves_temp_pdf_when_upload_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let script = write_mock_scanner(tmp.path()).await;

        let tmp_scans = tmp.path().join("tmp-scans");
        let mut cfg = AppConfig {
            scan: ScanConfig {
                scan_program: script.to_string_lossy().into_owned(),
                tmp_dir: tmp_scans.clone(),
                // The mock emits a stub PDF; orientation is covered in scan.rs.
                rotate: 0,
                page_order: PageOrder::Normal,
                ..ScanConfig::default()
            },
            backends: vec![BackendConfig::Filesystem(FilesystemConfig {
                path: unwritable_dir(tmp.path()),
                retry: no_retry(),
            })],
            fallback_backends: vec![],
        };

        let err = run_scan(&mut cfg, None, None, None, UploadMode::Inline)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("backends failed"), "got: {err}");

        let preserved: Vec<_> = std::fs::read_dir(&tmp_scans)
            .unwrap()
            .filter_map(Result::ok)
            .collect();
        assert_eq!(
            preserved.len(),
            1,
            "scanned PDF must be preserved on upload failure"
        );
    }

    #[test]
    fn background_upload_command_reuses_config_and_verbosity() {
        let background = BackgroundUpload {
            config: PathBuf::from("/etc/scan-station/config.toml"),
            verbose: 2,
        };
        let cmd = background.command(Path::new("/bin/scan-station"), Path::new("/tmp/a.pdf"));
        assert_eq!(cmd.get_program(), "/bin/scan-station");
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            [
                "--config",
                "/etc/scan-station/config.toml",
                "-vv",
                "upload",
                "--remove",
                "/tmp/a.pdf"
            ]
        );
    }

    #[test]
    fn background_upload_command_omits_verbosity_by_default() {
        let background = BackgroundUpload {
            config: PathBuf::from("c.toml"),
            verbose: 0,
        };
        let cmd = background.command(Path::new("scan-station"), Path::new("a.pdf"));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, ["--config", "c.toml", "upload", "--remove", "a.pdf"]);
    }

    #[test]
    fn background_upload_conflicts_with_no_upload() {
        let parsed =
            Cli::try_parse_from(["scan-station", "scan", "--no-upload", "--background-upload"]);
        assert!(parsed.is_err());
    }

    fn upload_config(dest: PathBuf) -> AppConfig {
        AppConfig {
            scan: ScanConfig::default(),
            backends: vec![BackendConfig::Filesystem(FilesystemConfig {
                path: dest,
                retry: no_retry(),
            })],
            fallback_backends: vec![],
        }
    }

    #[tokio::test]
    async fn upload_remove_deletes_file_once_stored() {
        let tmp = tempfile::tempdir().unwrap();
        let pdf = tmp.path().join("scan.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
        let dest = tmp.path().join("dest");

        run_upload(&upload_config(dest.clone()), &pdf, true)
            .await
            .expect("upload should succeed");

        assert!(!pdf.exists(), "--remove deletes the stored source file");
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn upload_without_remove_keeps_file() {
        let tmp = tempfile::tempdir().unwrap();
        let pdf = tmp.path().join("scan.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();

        run_upload(&upload_config(tmp.path().join("dest")), &pdf, false)
            .await
            .expect("upload should succeed");

        assert!(pdf.exists(), "files are kept unless --remove is passed");
    }

    #[tokio::test]
    async fn upload_remove_keeps_file_when_upload_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let pdf = tmp.path().join("scan.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();

        let err = run_upload(&upload_config(unwritable_dir(tmp.path())), &pdf, true)
            .await
            .unwrap_err();

        assert!(err.to_string().contains("backends failed"), "got: {err}");
        assert!(pdf.exists(), "a failed upload must keep the PDF for retry");
    }
}

mod cli;

use clap::Parser;
use cli::{Cli, Command};
use scan_station::backends::{self, Uploader};
use scan_station::config::{self, AppConfig};
use scan_station::error::ScanStationError;
use std::path::Path;
use std::process::ExitCode;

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

async fn run_scan(
    app_config: &mut AppConfig,
    vendor: Option<String>,
    dpi: Option<u32>,
    mode: Option<String>,
    no_upload: bool,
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
    let uploader = if no_upload {
        None
    } else {
        ensure_backends_configured(&app_config.backends)?;
        Some(Uploader::from_config(&app_config.backends)?)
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

    tracing::info!(
        backends = uploader.backends().len(),
        names = %uploader.backends().iter().map(|b| b.name()).collect::<Vec<_>>().join(", "),
        "uploading to backends"
    );
    let retries = backends::extract_retry_configs(&app_config.backends);
    let results = uploader.upload_all(&pdf_path, &retries).await;

    match check_results(&results) {
        Ok(()) => {
            if let Err(e) = tokio::fs::remove_file(&pdf_path).await {
                tracing::warn!(
                    path = %pdf_path.display(),
                    "failed to remove temp file: {e}"
                );
            }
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

async fn run_upload(app_config: &AppConfig, file: &Path) -> Result<(), ScanStationError> {
    if !file.exists() {
        return Err(ScanStationError::FileNotFound(file.to_path_buf()));
    }
    ensure_backends_configured(&app_config.backends)?;

    tracing::info!(path = %file.display(), "uploading existing file");
    let uploader = Uploader::from_config(&app_config.backends)?;
    tracing::info!(
        backends = uploader.backends().len(),
        names = %uploader.backends().iter().map(|b| b.name()).collect::<Vec<_>>().join(", "),
        "uploading to backends"
    );
    let retries = backends::extract_retry_configs(&app_config.backends);
    let results = uploader.upload_all(file, &retries).await;
    check_results(&results)
}

async fn run_validate(app_config: &AppConfig) -> Result<(), ScanStationError> {
    ensure_backends_configured(&app_config.backends)?;
    let uploader = Uploader::from_config(&app_config.backends)?;
    let mut all_ok = true;

    for backend in uploader.backends() {
        match backend.validate().await {
            Ok(()) => tracing::info!(backend = backend.name(), "ok"),
            Err(e) => {
                tracing::error!(backend = backend.name(), "failed: {e}");
                all_ok = false;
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
        } => run_scan(&mut app_config, vendor, dpi, mode, no_upload).await,
        Command::Upload { file } => run_upload(&app_config, &file).await,
        Command::Validate => run_validate(&app_config).await,
    }
}

/// Log upload results and return error if any backend failed.
fn check_results(results: &[backends::UploadResult]) -> Result<(), ScanStationError> {
    let mut succeeded = 0u32;
    let mut failed = 0u32;

    for r in results {
        if r.success {
            succeeded += 1;
            tracing::info!(
                backend = %r.backend_name,
                duration_ms = r.duration.as_millis(),
                "upload ok"
            );
        } else {
            failed += 1;
            tracing::error!(
                backend = %r.backend_name,
                duration_ms = r.duration.as_millis(),
                error = %r.message,
                "upload failed"
            );
        }
    }

    tracing::info!(succeeded, failed, total = results.len(), "upload complete");

    if failed > 0 {
        Err(ScanStationError::Upload {
            backend: "multiple".into(),
            source: format!("{failed} of {} backends failed", results.len()).into(),
        })
    } else {
        Ok(())
    }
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
    use scan_station::config::{BackendConfig, FilesystemConfig, RetryConfig, ScanConfig};
    use std::path::PathBuf;

    #[tokio::test]
    async fn scan_rejects_empty_backends_before_touching_scanner() {
        let mut cfg = AppConfig {
            scan: ScanConfig {
                scan_program: "/definitely/does/not/exist/scan".into(),
                ..ScanConfig::default()
            },
            backends: vec![],
        };

        let err = run_scan(&mut cfg, None, None, None, false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no upload backends configured"),
            "got: {err}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_preserves_temp_pdf_when_upload_fails() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("mock-scan.sh");
        tokio::fs::write(
            &script,
            "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"-o\" ]; then out=\"$2\"; shift 2; else shift; fi\ndone\nprintf '%%PDF-1.4\\n' > \"$out\"\n",
        )
        .await
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let tmp_scans = tmp.path().join("tmp-scans");
        let mut cfg = AppConfig {
            scan: ScanConfig {
                scan_program: script.to_string_lossy().into_owned(),
                tmp_dir: tmp_scans.clone(),
                ..ScanConfig::default()
            },
            backends: vec![BackendConfig::Filesystem(FilesystemConfig {
                path: PathBuf::from("/nonexistent/scan-station-fail-dir"),
                retry: RetryConfig::default(),
            })],
        };

        let err = run_scan(&mut cfg, None, None, None, false)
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
}

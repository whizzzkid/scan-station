use crate::config::ScanConfig;
use crate::error::{Result, ScanStationError};
use std::path::PathBuf;
use tokio::process::Command;

/// Generate a timestamped filename for a scan without panicking on invalid `strftime` specifiers.
#[must_use]
pub fn generate_filename(config: &ScanConfig) -> String {
    let now = chrono::Local::now();
    let mut ts = String::new();
    if std::fmt::write(&mut ts, format_args!("{}", now.format(&config.date_format))).is_err() {
        ts.clear();
        let _ = std::fmt::write(
            &mut ts,
            format_args!("{}", now.format("%Y-%m-%d-%H%M%S-%3f")),
        );
    }
    format!("{}-{ts}.pdf", config.file_prefix)
}

/// Run a scan using `sane-scan-pdf` and return the path to the produced PDF.
///
/// The PDF is saved to `config.tmp_dir/{filename}`. It is the caller's
/// responsibility to upload/move the file via configured backends.
///
/// # Errors
///
/// Returns [`ScanStationError::Io`] if `tmp_dir` cannot be created,
/// [`ScanStationError::Scan`] if spawning fails or no non-empty PDF is produced,
/// or [`ScanStationError::Command`] if the scan program exits non-zero.
pub async fn run(config: &ScanConfig) -> Result<PathBuf> {
    let filename = generate_filename(config);

    tokio::fs::create_dir_all(&config.tmp_dir).await?;
    let tmp_file = config.tmp_dir.join(&filename);

    tracing::info!(
        program = %config.scan_program,
        vendor = %config.vendor,
        dpi = config.dpi,
        mode = %config.mode,
        output = %tmp_file.display(),
        "starting scan"
    );

    let output = Command::new(&config.scan_program)
        .args([
            "-v",
            "-d",
            "-x",
            &config.vendor,
            "-r",
            &config.dpi.to_string(),
            "--mode",
            &config.mode,
            "--skip-empty-pages",
            "--crop",
            "-o",
            &tmp_file.to_string_lossy(),
        ])
        .output()
        .await
        .map_err(|e| {
            ScanStationError::Scan(format!("failed to execute {}: {e}", config.scan_program))
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        tracing::debug!(stdout = %stdout.trim(), "scan program stdout");
    }
    if !stderr.trim().is_empty() {
        tracing::debug!(stderr = %stderr.trim(), "scan program stderr");
    }

    if !output.status.success() {
        let detail = if stderr.trim().is_empty() {
            stdout.into_owned()
        } else {
            stderr.into_owned()
        };
        return Err(ScanStationError::Command {
            code: output.status.code(),
            stderr: detail,
        });
    }

    match tokio::fs::metadata(&tmp_file).await {
        Ok(meta) if meta.len() > 0 => {
            tracing::info!(
                output = %tmp_file.display(),
                size_bytes = meta.len(),
                "scan completed"
            );
            Ok(tmp_file)
        }
        Ok(_) => {
            let _ = tokio::fs::remove_file(&tmp_file).await;
            Err(ScanStationError::Scan(format!(
                "scan produced an empty PDF at {} (feeder empty or all pages blank)",
                tmp_file.display()
            )))
        }
        Err(_) => Err(ScanStationError::Scan(format!(
            "scan command exited 0 but produced no PDF at {} (feeder empty or all pages blank)",
            tmp_file.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn has_pdf_extension(name: &str) -> bool {
        Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    }

    #[test]
    fn filename_has_prefix_and_extension() {
        let config = ScanConfig {
            file_prefix: "doc".into(),
            ..ScanConfig::default()
        };
        let name = generate_filename(&config);
        assert!(name.starts_with("doc-"), "got: {name}");
        assert!(has_pdf_extension(&name), "got: {name}");
    }

    #[test]
    fn filename_changes_with_prefix() {
        let config_a = ScanConfig {
            file_prefix: "invoice".into(),
            ..ScanConfig::default()
        };
        let config_b = ScanConfig {
            file_prefix: "receipt".into(),
            ..ScanConfig::default()
        };
        let name_a = generate_filename(&config_a);
        let name_b = generate_filename(&config_b);
        assert!(name_a.starts_with("invoice-"));
        assert!(name_b.starts_with("receipt-"));
    }

    #[test]
    fn default_config_produces_valid_filename() {
        let config = ScanConfig::default();
        let name = generate_filename(&config);
        assert!(name.starts_with("scan-"));
        assert!(has_pdf_extension(&name));
        assert!(name.len() > "scan-.pdf".len());
    }

    #[test]
    fn invalid_date_format_falls_back_without_panicking() {
        let config = ScanConfig {
            date_format: "%Q".into(),
            ..ScanConfig::default()
        };
        let name = generate_filename(&config);
        assert!(name.starts_with("scan-"));
        assert!(has_pdf_extension(&name));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_errors_when_scan_program_produces_no_pdf() {
        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("noop-scan.sh");
        tokio::fs::write(&script, "#!/bin/sh\nexit 0\n")
            .await
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let config = ScanConfig {
            scan_program: script.to_string_lossy().into_owned(),
            tmp_dir: tmp.path().join("out"),
            ..ScanConfig::default()
        };

        let err = run(&config).await.unwrap_err();
        assert!(err.to_string().contains("produced no PDF"), "got: {err}");
    }
}

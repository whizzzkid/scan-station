use crate::config::{Engine, PageOrder, ScanConfig};
use crate::error::{Result, ScanStationError};
use std::path::{Path, PathBuf};
use std::process::Output;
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

/// Run a scan with the configured [`Engine`] and return the path to the PDF.
///
/// The PDF is saved to `config.tmp_dir/{filename}`. It is the caller's
/// responsibility to upload/move the file via configured backends.
///
/// # Errors
///
/// Returns [`ScanStationError::Io`] if `tmp_dir` cannot be created,
/// [`ScanStationError::Scan`] if spawning fails or no non-empty PDF is produced,
/// or [`ScanStationError::Command`] if the scan program exits with a failure.
pub async fn run(config: &ScanConfig) -> Result<PathBuf> {
    let filename = generate_filename(config);

    tokio::fs::create_dir_all(&config.tmp_dir).await?;
    let tmp_file = config.tmp_dir.join(&filename);

    match config.engine {
        Engine::SaneScanPdf => run_sane_scan_pdf(config, &tmp_file).await?,
        // Native output is already ordered and rotated; no reorient pass. It
        // only creates tmp_file by a final rename, so on error there is
        // nothing of its own to remove (a file there predates this run).
        Engine::Native => crate::pipeline::run(config, &tmp_file).await?,
    }

    let size_bytes = tokio::fs::metadata(&tmp_file).await.map_or(0, |m| m.len());
    tracing::info!(
        output = %tmp_file.display(),
        size_bytes,
        engine = ?config.engine,
        "scan completed"
    );
    Ok(tmp_file)
}

/// Legacy engine: shell out to `sane-scan-pdf`, then reorient its PDF.
async fn run_sane_scan_pdf(config: &ScanConfig, tmp_file: &Path) -> Result<()> {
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

    log_program_output(&output);
    if !output.status.success() {
        return Err(command_error(&output));
    }

    match tokio::fs::metadata(tmp_file).await {
        Ok(meta) if meta.len() > 0 => reorient(config, tmp_file).await,
        Ok(_) => {
            let _ = tokio::fs::remove_file(tmp_file).await;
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

/// Log a scan program's stdout and stderr at debug level.
pub(crate) fn log_program_output(output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.trim().is_empty() {
        tracing::debug!(stdout = %stdout.trim(), "scan program stdout");
    }
    if !stderr.trim().is_empty() {
        tracing::debug!(stderr = %stderr.trim(), "scan program stderr");
    }
}

/// [`ScanStationError::Command`] carrying stderr, or stdout when stderr is empty.
pub(crate) fn command_error(output: &Output) -> ScanStationError {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = if stderr.trim().is_empty() {
        String::from_utf8_lossy(&output.stdout).into_owned()
    } else {
        stderr.into_owned()
    };
    ScanStationError::Command {
        code: output.status.code(),
        stderr: detail,
    }
}

/// Apply the configured rotation and page order; on failure the PDF is
/// removed so a half-processed scan is never uploaded.
async fn reorient(config: &ScanConfig, pdf: &Path) -> Result<()> {
    let path = pdf.to_path_buf();
    let rotate = config.rotate;
    let reverse = config.page_order == PageOrder::Reverse;
    let outcome = tokio::task::spawn_blocking(move || crate::pdf::reorient(&path, rotate, reverse))
        .await
        .map_err(|e| ScanStationError::Scan(format!("reorient task failed: {e}")))
        .and_then(|r| r);
    if outcome.is_err() {
        let _ = tokio::fs::remove_file(pdf).await;
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// Write a mock scan program that copies `fixture` to the `-o` path.
    #[cfg(unix)]
    fn mock_scanner(dir: &Path, fixture: &Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("mock-scan.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = -o ]; then cp '{}' \"$2\"; shift 2; else shift; fi\ndone\n",
                fixture.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script.to_string_lossy().into_owned()
    }

    #[cfg(unix)]
    fn two_page_pdf(path: &Path) {
        use lopdf::{Document, Object, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let kids: Vec<Object> = ["first", "second"]
            .iter()
            .map(|label| {
                doc.add_object(dictionary! {
                    "Type" => "Page",
                    "Parent" => pages_id,
                    "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
                    "Label" => Object::string_literal(*label),
                })
                .into()
            })
            .collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => 2 }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_applies_default_orientation() {
        let tmp = tempfile::tempdir().unwrap();
        let fixture = tmp.path().join("fixture.pdf");
        two_page_pdf(&fixture);
        let config = ScanConfig {
            scan_program: mock_scanner(tmp.path(), &fixture),
            tmp_dir: tmp.path().join("out"),
            ..ScanConfig::default()
        };

        let pdf = run(&config).await.unwrap();

        let doc = lopdf::Document::load(&pdf).unwrap();
        let pages: Vec<(Vec<u8>, i64)> = doc
            .get_pages()
            .into_values()
            .map(|id| {
                let page = doc.get_dictionary(id).unwrap();
                (
                    page.get(b"Label").unwrap().as_str().unwrap().to_vec(),
                    page.get(b"Rotate").unwrap().as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(pages, [(b"second".to_vec(), 180), (b"first".to_vec(), 180)]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_removes_pdf_when_reorient_fails() {
        let tmp = tempfile::tempdir().unwrap();
        let fixture = tmp.path().join("fixture.pdf");
        std::fs::write(&fixture, b"%PDF-1.4\nnot really\n").unwrap();
        let config = ScanConfig {
            scan_program: mock_scanner(tmp.path(), &fixture),
            tmp_dir: tmp.path().join("out"),
            ..ScanConfig::default()
        };

        let err = run(&config).await.unwrap_err();

        assert!(err.to_string().contains("failed to parse"), "got: {err}");
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path().join("out")).unwrap().collect();
        assert!(leftovers.is_empty(), "got: {leftovers:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_skips_reorient_when_disabled() {
        let tmp = tempfile::tempdir().unwrap();
        let fixture = tmp.path().join("fixture.pdf");
        std::fs::write(&fixture, b"%PDF-1.4\nnot really\n").unwrap();
        let config = ScanConfig {
            scan_program: mock_scanner(tmp.path(), &fixture),
            tmp_dir: tmp.path().join("out"),
            rotate: 0,
            page_order: PageOrder::Normal,
            ..ScanConfig::default()
        };

        let pdf = run(&config).await.unwrap();

        assert_eq!(std::fs::read(pdf).unwrap(), b"%PDF-1.4\nnot really\n");
    }

    /// Mock `scanimage` that writes one P5 page (ink when `ink`) per run and
    /// exits 7 like a real ADF; the legacy `scan_program` is left unusable.
    #[cfg(unix)]
    fn native_config(dir: &Path, ink: bool) -> ScanConfig {
        use std::os::unix::fs::PermissionsExt;
        let fixture = dir.join("page.pnm");
        let mut page = b"P5 4 4 255\n".to_vec();
        page.extend([if ink { 0 } else { 255 }; 16]);
        std::fs::write(&fixture, page).unwrap();
        let script = dir.join("scanimage");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in --batch=*) p=\"${{a#--batch=}}\";; esac; done\ncp '{}' \"$(printf \"$p\" 1)\"\nexit 7\n",
                fixture.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        ScanConfig {
            engine: Engine::Native,
            scanimage_program: script.to_string_lossy().into_owned(),
            scan_program: "/definitely/not/sane-scan-pdf".into(),
            tmp_dir: dir.join("out"),
            ..ScanConfig::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_engine_skips_sane_scan_pdf_and_reorient() {
        let tmp = tempfile::tempdir().unwrap();
        let config = native_config(tmp.path(), true);

        let pdf = run(&config).await.unwrap();

        let doc = lopdf::Document::load(&pdf).unwrap();
        let rotations: Vec<i64> = doc
            .get_pages()
            .into_values()
            .map(|id| {
                doc.get_dictionary(id)
                    .unwrap()
                    .get(b"Rotate")
                    .unwrap()
                    .as_i64()
                    .unwrap()
            })
            .collect();
        // Rotated once at assembly, not again by reorient (which would give 0).
        assert_eq!(rotations, [180]);
        let names: Vec<_> = std::fs::read_dir(&config.tmp_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [pdf.file_name().unwrap()], "only the PDF remains");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_engine_failure_keeps_a_preserved_scan_at_the_same_path() {
        let tmp = tempfile::tempdir().unwrap();
        let config = ScanConfig {
            // Coarse timestamp: a later scan reuses an earlier scan's name.
            date_format: "%Y".into(),
            ..native_config(tmp.path(), false)
        };
        std::fs::create_dir_all(&config.tmp_dir).unwrap();
        let preserved = config.tmp_dir.join(generate_filename(&config));
        std::fs::write(&preserved, b"%PDF-1.5 upload failed earlier").unwrap();

        run(&config).await.unwrap_err();

        assert_eq!(
            std::fs::read(&preserved).unwrap(),
            b"%PDF-1.5 upload failed earlier"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn native_engine_failure_leaves_no_files() {
        let tmp = tempfile::tempdir().unwrap();
        let config = native_config(tmp.path(), false);

        let err = run(&config).await.unwrap_err();

        assert!(
            err.to_string().contains("all 1 scanned pages were blank"),
            "got: {err}"
        );
        let leftovers: Vec<_> = std::fs::read_dir(&config.tmp_dir).unwrap().collect();
        assert!(leftovers.is_empty(), "got: {leftovers:?}");
    }
}

use crate::config::FilesystemConfig;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Backend that atomically copies scanned files to a local directory.
#[derive(Debug)]
pub struct FilesystemBackend {
    path: PathBuf,
}

impl FilesystemBackend {
    #[must_use]
    pub fn new(config: &FilesystemConfig) -> Self {
        Self {
            path: config.path.clone(),
        }
    }
}

#[async_trait]
impl super::Backend for FilesystemBackend {
    fn name(&self) -> &'static str {
        "filesystem"
    }

    async fn upload(&self, src: &Path) -> Result<()> {
        let filename = src
            .file_name()
            .ok_or_else(|| ScanStationError::Scan("source path has no filename".into()))?;

        // Create the target directory on demand so a fresh fallback directory
        // (e.g. /scans/failed) works without manual setup.
        tokio::fs::create_dir_all(&self.path)
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "filesystem".into(),
                source: format!("create {}: {e}", self.path.display()).into(),
            })?;

        let dest = self.path.join(filename);
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_dest = self.path.join(format!(
            ".{}.{}.{seq}.tmp",
            filename.to_string_lossy(),
            std::process::id()
        ));

        tracing::info!(
            src = %src.display(),
            dest = %dest.display(),
            "copying file"
        );

        if let Err(e) = tokio::fs::copy(src, &tmp_dest).await {
            let _ = tokio::fs::remove_file(&tmp_dest).await;
            return Err(ScanStationError::Upload {
                backend: "filesystem".into(),
                source: format!("copy to {}: {e}", tmp_dest.display()).into(),
            });
        }

        if let Err(e) = tokio::fs::rename(&tmp_dest, &dest).await {
            let _ = tokio::fs::remove_file(&tmp_dest).await;
            return Err(ScanStationError::Upload {
                backend: "filesystem".into(),
                source: format!("rename to {}: {e}", dest.display()).into(),
            });
        }

        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        tokio::fs::create_dir_all(&self.path).await.map_err(|e| {
            ScanStationError::Config(format!(
                "filesystem backend: cannot create {}: {e}",
                self.path.display()
            ))
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::Backend;
    use crate::config::RetryConfig;

    #[tokio::test]
    async fn copies_file_to_target() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tempfile::tempdir().unwrap();

        let src = src_dir.path().join("test.pdf");
        tokio::fs::write(&src, b"fake pdf content").await.unwrap();

        let backend = FilesystemBackend::new(&FilesystemConfig {
            path: tmp.path().to_path_buf(),
            retry: RetryConfig::default(),
        });

        backend.upload(&src).await.unwrap();

        let dest = tmp.path().join("test.pdf");
        assert!(dest.exists());
        assert_eq!(
            tokio::fs::read_to_string(&dest).await.unwrap(),
            "fake pdf content"
        );
    }

    #[tokio::test]
    async fn validate_creates_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("subdir").join("deep");

        let backend = FilesystemBackend::new(&FilesystemConfig {
            path: target.clone(),
            retry: RetryConfig::default(),
        });

        assert!(!target.exists());
        backend.validate().await.unwrap();
        assert!(target.exists());
    }

    #[tokio::test]
    async fn upload_creates_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("fresh").join("failed");
        let backend = FilesystemBackend::new(&FilesystemConfig {
            path: target.clone(),
            retry: RetryConfig::default(),
        });

        let src = tmp.path().join("test.pdf");
        tokio::fs::write(&src, b"data").await.unwrap();

        backend.upload(&src).await.unwrap();
        assert_eq!(std::fs::read(target.join("test.pdf")).unwrap(), b"data");
    }

    #[tokio::test]
    async fn upload_fails_if_dir_cannot_be_created() {
        let tmp = tempfile::tempdir().unwrap();
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let backend = FilesystemBackend::new(&FilesystemConfig {
            path: blocker.join("sub"),
            retry: RetryConfig::default(),
        });

        let src = tmp.path().join("test.pdf");
        tokio::fs::write(&src, b"data").await.unwrap();

        assert!(backend.upload(&src).await.is_err());
    }
}

use crate::backends::{HTTP_CONNECT_TIMEOUT, HTTP_REQUEST_TIMEOUT};
use crate::config::PapraConfig;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use reqwest::Client;
use std::path::Path;

pub struct PapraBackend {
    client: Client,
    api_url: String,
    api_key: String,
    organization_id: String,
}

impl std::fmt::Debug for PapraBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PapraBackend")
            .field("api_url", &self.api_url)
            .field("api_key", &"[REDACTED]")
            .field("organization_id", &self.organization_id)
            .finish_non_exhaustive()
    }
}

impl PapraBackend {
    /// Construct a [`PapraBackend`] from configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ScanStationError::Config`] if required fields are empty or
    /// building the HTTP client fails.
    pub fn new(config: &PapraConfig) -> Result<Self> {
        if config.api_url.trim().is_empty() {
            return Err(ScanStationError::Config(
                "papra: api_url must not be empty".into(),
            ));
        }
        if config.api_key.trim().is_empty() {
            return Err(ScanStationError::Config(
                "papra: api_key must not be empty".into(),
            ));
        }
        if config.organization_id.trim().is_empty() {
            return Err(ScanStationError::Config(
                "papra: organization_id must not be empty".into(),
            ));
        }

        if config.ocr_language.is_some() {
            tracing::warn!(
                "papra: `ocr_language` is ignored; Papra's upload API has no per-upload OCR \
                 option. Set DOCUMENTS_OCR_LANGUAGES on the Papra server instead"
            );
        }

        let client = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| {
                ScanStationError::Config(format!("papra: failed to build HTTP client: {e}"))
            })?;

        Ok(Self {
            client,
            api_url: config.api_url.trim_end_matches('/').to_owned(),
            api_key: config.api_key.clone(),
            organization_id: config.organization_id.clone(),
        })
    }

    fn endpoint(&self) -> String {
        format!(
            "{}/api/organizations/{}/documents",
            self.api_url, self.organization_id
        )
    }
}

#[async_trait]
impl super::Backend for PapraBackend {
    fn name(&self) -> &'static str {
        "papra"
    }

    async fn upload(&self, path: &Path) -> Result<()> {
        let file_bytes = tokio::fs::read(path).await?;
        let file_name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let file_part = reqwest::multipart::Part::bytes(file_bytes)
            .file_name(file_name)
            .mime_str("application/pdf")
            .map_err(|e| ScanStationError::Upload {
                backend: "papra".into(),
                source: format!("mime error: {e}").into(),
            })?;

        let form = reqwest::multipart::Form::new().part("file", file_part);

        let url = self.endpoint();
        tracing::debug!(url = %url, "uploading to papra");

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "papra".into(),
                source: Box::new(e),
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            // Papra de-duplicates by SHA-256. A 409 means the identical file is
            // already stored (e.g. an earlier attempt succeeded but its response
            // was lost), so the upload goal is met and retrying would be wrong.
            if status == reqwest::StatusCode::CONFLICT && body.contains("document.already_exists") {
                tracing::warn!("papra: document already exists; treating upload as successful");
                return Ok(());
            }
            return Err(ScanStationError::Upload {
                backend: "papra".into(),
                source: format!("HTTP {status}: {body}").into(),
            });
        }

        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        let url = format!("{}?pageSize=1", self.endpoint());
        tracing::debug!(url = %url, "validating papra connectivity");

        let resp = self
            .client
            .get(&url)
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|e| ScanStationError::Config(format!("papra: cannot reach {url}: {e}")))?;

        if !resp.status().is_success() {
            return Err(ScanStationError::Config(format!(
                "papra: validation failed (HTTP {})",
                resp.status()
            )));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::Backend;
    use crate::config::RetryConfig;
    use wiremock::matchers::{header, method, path_regex, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_config(url: &str) -> PapraConfig {
        PapraConfig {
            api_url: url.into(),
            api_key: "test-key-123".into(),
            organization_id: "org-456".into(),
            ocr_language: Some("eng".into()),
            retry: RetryConfig::default(),
        }
    }

    #[tokio::test]
    async fn uploads_successfully() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path_regex("/api/organizations/org-456/documents"))
            .and(header("Authorization", "Bearer test-key-123"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        backend.upload(tmp.path()).await.unwrap();
    }

    #[tokio::test]
    async fn upload_sends_only_the_file_part() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path_regex("/api/organizations/org-456/documents"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();
        backend.upload(tmp.path()).await.unwrap();

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body = String::from_utf8_lossy(&requests[0].body);
        assert!(body.contains("name=\"file\""), "missing file part: {body}");
        assert!(
            !body.contains("ocrLanguages"),
            "unexpected OCR field: {body}"
        );
    }

    #[tokio::test]
    async fn duplicate_document_counts_as_success() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(409).set_body_string(
                r#"{"error":{"code":"document.already_exists","message":"Document already exists."}}"#,
            ))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        backend.upload(tmp.path()).await.unwrap();
    }

    #[tokio::test]
    async fn other_conflicts_still_fail() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(409).set_body_string("something else"))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();
        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        let err = backend.upload(tmp.path()).await.unwrap_err();
        assert!(err.to_string().contains("409"), "got: {err}");
    }

    #[tokio::test]
    async fn returns_error_on_401() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        let err = backend.upload(tmp.path()).await.unwrap_err();
        assert!(err.to_string().contains("401"), "got: {err}");
    }

    #[tokio::test]
    async fn returns_error_on_500() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500).set_body_string("internal error"))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        let err = backend.upload(tmp.path()).await.unwrap_err();
        assert!(err.to_string().contains("500"), "got: {err}");
    }

    #[tokio::test]
    async fn validate_uses_get_and_detects_auth_failure() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path_regex("/api/organizations/org-456/documents"))
            .and(query_param("pageSize", "1"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let backend = PapraBackend::new(&test_config(&server.uri())).unwrap();
        let err = backend.validate().await.unwrap_err();
        assert!(err.to_string().contains("401"), "got: {err}");
    }
}

use crate::backends::{HTTP_CONNECT_TIMEOUT, HTTP_REQUEST_TIMEOUT};
use crate::config::PaperlessConfig;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use reqwest::Client;
use std::path::Path;

pub struct PaperlessBackend {
    client: Client,
    api_url: String,
    token: String,
    title: Option<String>,
    correspondent: Option<u64>,
    document_type: Option<u64>,
    tags: Option<Vec<u64>>,
}

impl std::fmt::Debug for PaperlessBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaperlessBackend")
            .field("api_url", &self.api_url)
            .field("token", &"[REDACTED]")
            .field("title", &self.title)
            .field("correspondent", &self.correspondent)
            .field("document_type", &self.document_type)
            .field("tags", &self.tags)
            .finish_non_exhaustive()
    }
}

impl PaperlessBackend {
    /// Construct a [`PaperlessBackend`] from configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ScanStationError::Config`] if `api_url` or `token` is empty
    /// or building the HTTP client fails.
    pub fn new(config: &PaperlessConfig) -> Result<Self> {
        if config.api_url.trim().is_empty() {
            return Err(ScanStationError::Config(
                "paperless: api_url must not be empty".into(),
            ));
        }
        if config.token.trim().is_empty() {
            return Err(ScanStationError::Config(
                "paperless: token must not be empty".into(),
            ));
        }

        let client = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| {
                ScanStationError::Config(format!("paperless: failed to build HTTP client: {e}"))
            })?;

        Ok(Self {
            client,
            api_url: config.api_url.trim_end_matches('/').to_owned(),
            token: config.token.clone(),
            title: config.title.clone(),
            correspondent: config.correspondent,
            document_type: config.document_type,
            tags: config.tags.clone(),
        })
    }

    fn endpoint(&self) -> String {
        format!("{}/api/documents/post_document/", self.api_url)
    }
}

#[async_trait]
impl super::Backend for PaperlessBackend {
    fn name(&self) -> &'static str {
        "paperless"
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
                backend: "paperless".into(),
                source: format!("mime error: {e}").into(),
            })?;

        let mut form = reqwest::multipart::Form::new().part("document", file_part);

        if let Some(ref title) = self.title {
            form = form.text("title", title.clone());
        }
        if let Some(correspondent) = self.correspondent {
            form = form.text("correspondent", correspondent.to_string());
        }
        if let Some(doc_type) = self.document_type {
            form = form.text("document_type", doc_type.to_string());
        }
        if let Some(ref tags) = self.tags {
            for tag in tags {
                form = form.text("tags", tag.to_string());
            }
        }

        let url = self.endpoint();
        tracing::debug!(url = %url, "uploading to paperless-ngx");

        let resp = self
            .client
            .post(&url)
            .header("Authorization", format!("Token {}", self.token))
            .multipart(form)
            .send()
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "paperless".into(),
                source: Box::new(e),
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(ScanStationError::Upload {
                backend: "paperless".into(),
                source: format!("HTTP {status}: {body}").into(),
            });
        }

        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        let url = format!("{}/api/", self.api_url);
        tracing::debug!(url = %url, "validating paperless-ngx connectivity");

        let resp = self
            .client
            .get(&url)
            .header("Authorization", format!("Token {}", self.token))
            .send()
            .await
            .map_err(|e| ScanStationError::Config(format!("paperless: cannot reach {url}: {e}")))?;

        if !resp.status().is_success() {
            return Err(ScanStationError::Config(format!(
                "paperless: validation failed (HTTP {})",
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
    use wiremock::matchers::{header, method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_config(url: &str) -> PaperlessConfig {
        PaperlessConfig {
            api_url: url.into(),
            token: "test-token-abc".into(),
            title: Some("Test Scan".into()),
            correspondent: Some(3),
            document_type: Some(9),
            tags: Some(vec![1, 4]),
            retry: RetryConfig::default(),
        }
    }

    #[tokio::test]
    async fn uploads_successfully_with_numeric_metadata_fields() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path_regex("/api/documents/post_document"))
            .and(header("Authorization", "Token test-token-abc"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;

        let backend = PaperlessBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        backend.upload(tmp.path()).await.unwrap();

        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        let body = String::from_utf8_lossy(&received[0].body);
        assert!(body.contains("name=\"document\""), "body: {body}");
        assert!(body.contains("Test Scan"), "body: {body}");
        assert!(
            body.contains("name=\"correspondent\"\r\n\r\n3"),
            "body: {body}"
        );
        assert!(
            body.contains("name=\"document_type\"\r\n\r\n9"),
            "body: {body}"
        );
        assert!(body.contains("name=\"tags\"\r\n\r\n1"), "body: {body}");
        assert!(body.contains("name=\"tags\"\r\n\r\n4"), "body: {body}");
    }

    #[tokio::test]
    async fn returns_error_on_403() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
            .mount(&server)
            .await;

        let backend = PaperlessBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        let err = backend.upload(tmp.path()).await.unwrap_err();
        assert!(err.to_string().contains("403"), "got: {err}");
    }

    #[tokio::test]
    async fn validate_detects_auth_failure() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path_regex("/api/"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let backend = PaperlessBackend::new(&test_config(&server.uri())).unwrap();
        let err = backend.validate().await.unwrap_err();
        assert!(err.to_string().contains("401"), "got: {err}");
    }

    #[tokio::test]
    async fn uses_token_auth_not_bearer() {
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(header("Authorization", "Token test-token-abc"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let backend = PaperlessBackend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        backend.upload(tmp.path()).await.unwrap();
    }
}

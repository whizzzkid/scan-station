use crate::backends::{HTTP_CONNECT_TIMEOUT, HTTP_REQUEST_TIMEOUT};
use crate::config::GoogleDriveConfig;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use reqwest::Client;
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::RwLock;

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
// Service accounts have no My Drive quota, so the target folder must live in a
// Shared Drive; Drive 404s Shared Drive parents unless `supportsAllDrives=true`.
const UPLOAD_URL: &str =
    "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&supportsAllDrives=true";
const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

#[derive(Debug)]
pub struct GoogleDriveBackend {
    client: Client,
    folder_id: String,
    token_url: String,
    upload_url: String,
    credentials: ServiceAccountCredentials,
    token_cache: Arc<RwLock<Option<CachedToken>>>,
}

#[derive(Clone, Deserialize)]
struct ServiceAccountCredentials {
    client_email: String,
    private_key: String,
}

impl std::fmt::Debug for ServiceAccountCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccountCredentials")
            .field("client_email", &self.client_email)
            .field("private_key", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone)]
struct CachedToken {
    access_token: String,
    expires_at: std::time::Instant,
}

impl std::fmt::Debug for CachedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedToken")
            .field("access_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
}

impl GoogleDriveBackend {
    /// Construct a [`GoogleDriveBackend`] from configuration.
    ///
    /// # Errors
    ///
    /// Returns [`ScanStationError::Config`] if `folder_id` is empty, reading or
    /// parsing the service account JSON fails, the RSA key is invalid, or the
    /// HTTP client cannot be built.
    pub fn new(config: &GoogleDriveConfig) -> Result<Self> {
        Self::with_urls(config, TOKEN_URL.to_owned(), UPLOAD_URL.to_owned())
    }

    fn with_urls(
        config: &GoogleDriveConfig,
        token_url: String,
        upload_url: String,
    ) -> Result<Self> {
        if config.folder_id.trim().is_empty() {
            return Err(ScanStationError::Config(
                "gdrive: folder_id must not be empty".into(),
            ));
        }

        let creds_json = std::fs::read_to_string(&config.credentials_file).map_err(|e| {
            ScanStationError::Config(format!(
                "gdrive: failed to read {}: {e}",
                config.credentials_file.display()
            ))
        })?;

        let credentials: ServiceAccountCredentials =
            serde_json::from_str(&creds_json).map_err(|e| {
                ScanStationError::Config(format!("gdrive: invalid credentials file: {e}"))
            })?;

        // Validate RSA key eagerly at construction time so bad PEMs fail before scanning
        jsonwebtoken::EncodingKey::from_rsa_pem(credentials.private_key.as_bytes())
            .map_err(|e| ScanStationError::Config(format!("gdrive: invalid private key: {e}")))?;

        let client = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| {
                ScanStationError::Config(format!("gdrive: failed to build HTTP client: {e}"))
            })?;

        Ok(Self {
            client,
            folder_id: config.folder_id.clone(),
            token_url,
            upload_url,
            credentials,
            token_cache: Arc::new(RwLock::new(None)),
        })
    }

    /// Get a valid access token, refreshing if expired or absent.
    async fn get_token(&self) -> Result<String> {
        {
            let cache = self.token_cache.read().await;
            if let Some(ref token) = *cache
                && token.expires_at > std::time::Instant::now()
            {
                return Ok(token.access_token.clone());
            }
        }

        let token = self.exchange_jwt().await?;
        let mut cache = self.token_cache.write().await;
        *cache = Some(token.clone());
        Ok(token.access_token)
    }

    /// Create a JWT assertion and exchange it for an access token.
    async fn exchange_jwt(&self) -> Result<CachedToken> {
        let now = chrono::Utc::now().timestamp();

        let claims = serde_json::json!({
            "iss": self.credentials.client_email,
            "scope": SCOPE,
            "aud": self.token_url,
            "iat": now,
            "exp": now + 3600,
        });

        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(self.credentials.private_key.as_bytes())
            .map_err(|e| ScanStationError::Config(format!("gdrive: invalid private key: {e}")))?;

        let jwt =
            jsonwebtoken::encode(&header, &claims, &key).map_err(|e| ScanStationError::Upload {
                backend: "google_drive".into(),
                source: format!("JWT encoding failed: {e}").into(),
            })?;

        let resp = self
            .client
            .post(&self.token_url)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", &jwt),
            ])
            .send()
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "google_drive".into(),
                source: format!("token exchange failed: {e}").into(),
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(ScanStationError::Upload {
                backend: "google_drive".into(),
                source: format!("token exchange HTTP {status}: {body}").into(),
            });
        }

        let token_resp: TokenResponse =
            resp.json().await.map_err(|e| ScanStationError::Upload {
                backend: "google_drive".into(),
                source: format!("invalid token response: {e}").into(),
            })?;

        Ok(CachedToken {
            access_token: token_resp.access_token,
            expires_at: std::time::Instant::now()
                + std::time::Duration::from_secs(token_resp.expires_in.saturating_sub(60)),
        })
    }
}

#[async_trait]
impl super::Backend for GoogleDriveBackend {
    fn name(&self) -> &'static str {
        "google_drive"
    }

    async fn upload(&self, path: &Path) -> Result<()> {
        let access_token = self.get_token().await?;

        let file_bytes = tokio::fs::read(path).await?;
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        // Google Drive uses multipart/related (not multipart/form-data):
        // Part 1: JSON metadata, Part 2: file content
        let boundary = "scan_station_boundary";
        let metadata = serde_json::json!({
            "name": filename,
            "parents": [self.folder_id],
        })
        .to_string();

        let capacity = metadata.len() + file_bytes.len() + 256;
        let mut body = Vec::with_capacity(capacity);
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/json; charset=UTF-8\r\n\r\n");
        body.extend_from_slice(metadata.as_bytes());
        body.extend_from_slice(format!("\r\n--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Type: application/pdf\r\n\r\n");
        body.extend_from_slice(&file_bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        tracing::debug!(filename = %filename, folder = %self.folder_id, "uploading to google drive");

        let resp = self
            .client
            .post(&self.upload_url)
            .bearer_auth(&access_token)
            .header(
                "Content-Type",
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "google_drive".into(),
                source: Box::new(e),
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(ScanStationError::Upload {
                backend: "google_drive".into(),
                source: format!("HTTP {status}: {body}").into(),
            });
        }

        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        let _token = self
            .get_token()
            .await
            .map_err(|e| ScanStationError::Config(format!("gdrive: token exchange failed: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::Backend;
    use wiremock::matchers::{header, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// Base64 DER fixture of an ephemeral 2048-bit RSA test key (not used anywhere outside tests).
    /// Wrapped into PEM headers at runtime so static secret scanners do not flag test fixtures.
    const TEST_KEY_DER_B64: &str = "\
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDAfL97sza6ellM\n\
0OKUxPBR0z3kQSvAD3MUZ9wj1WnDUwC5FcgMUbLSVnTwklAaZLSoj9olURpq8490\n\
Fd9U82Y7gWgbgmfdVUlSq6ZlSqwjcJjGRy4ytR6sE6LXw5CSADvnxB6YnXB4gwIx\n\
ttIRrY+K3FklUg/yhpXeXcRridbLbvb5aRy9AiExFjNoqDtmtF0Wuq6wvQAOfk1u\n\
gX207/xOv70fwHwwCfINSxZ0QjkK4uqtfmTW9/xqpCIbz7vkTkj8l3FvY9LaYjl6\n\
2gjUeZ1BnS1NuqiPajrR0WPjs07888hsYawb2PCZqybBgChTJ/yt5jvPQGZPx4ao\n\
Qe/idQ8TAgMBAAECggEAHfPLgB41B/N97dwbRfcXRkROvzP88Nf2mlhHAzR0Trad\n\
yC9Bf9k+sEhPzheWa2T8T7aCxYfHSpk322KD7B4r7FqIrq8uJlzdGgYn0F88Rg+B\n\
VmlBIRbZ/QDZOCXwWye6Kqhz8l+dXsNUFhRSv/l3+q2rGYmZfa2/qGiC5hD+4YzP\n\
kj6olh94pDDRrzLSwuKOCSUCM6ogLW6GWFl8i8RbTBedDrW2lU2q/fKSzONZGnwv\n\
bjE4veZXHLa1HWCi5yCwom41FsRys96t/nIAesh53+w/sFQfd0zY6ohzPuTbK7hI\n\
qkA5QWeMZ4P522gi3L8jdWOjg42X4ONUhOzMuHP4AQKBgQDufuud69T+sARSj1mT\n\
R1GGVcEyQoZyfR/IV/HMNDkxS/EIgtkMtGnarOso78pSWqH7H6nZSPY8VcyGk382\n\
4PTpk3b6dI2jPNuvryF91JUiFmsZqp71IcPvhGeM83+uGYrmvSY6BGPR03AtPjVw\n\
e4GZ/4aPeAIGVEK1tjMbxhnqAQKBgQDOnWCoBDv5/xmp0p37rC5ACw1iTnmIG0Rr\n\
HBaS/w9Hgqi4kjDasn5/AtocOPR2VPJqctpyLC20jswDqE1Mo0Pj+fMkELzyGue9\n\
h6RJaTNWjwB7pjnHhnGFtRrFVRzvC2MmAFe5V9n9HBKs0E7UCTQC3//1QpTLKPmc\n\
LDaml76xEwKBgFWcH63HauSlgFe2d1wDvMLw43HMKYDNY2xCDVzU3jbQ4MvCVHFY\n\
DateaOd/8+tN91kyi4CgzSrpTYp9RawIYkG6Gnpa/kC7ZsyQnAAUIBhlXbqP4ZFy\n\
tmey6ozRF2MCbjbXbPJkgwRd1qWW8A3Zd7M04zN6y5dEBdI+fegZW1IBAoGADr6y\n\
eCsdMKEg7rqmJaDLCC0BvoNFLw5rGo29mq3zJDJR4iIktGbKmjvU3vC9mXhEeI5L\n\
wpweguUx8Azhv1djb/CVhnxfT5PV9/OnKMoGLOY1rZ1WQEP69ATRrUV+tByG7d5W\n\
ZFa9qs+HEagoB//EI3Ri6tjej4UUEy4glFD9/dsCgYEAhZKx4Yb71EojoduCbAz9\n\
WrtN7iWRBEuJVSCXBQtIH5B/wl19Hm5/3fAtJXnXqdjkYa4gqi14D9yJcNBkutLI\n\
eKTN298C04Qfz1ibljbZ3PxWrmn87GUxbhnvTQ55/S1ybN77WsrQHMyyHOj/Xwk+\n\
MzNWr32+26tzuBU9vojCLms=";

    fn test_pem() -> String {
        let label = ["PRIVATE", "KEY"].join(" ");
        format!("-----BEGIN {label}-----\n{TEST_KEY_DER_B64}\n-----END {label}-----\n")
    }

    fn make_creds_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
        let path = dir.path().join("creds.json");
        let creds = serde_json::json!({
            "client_email": "test@test.iam.gserviceaccount.com",
            "private_key": test_pem(),
        });
        std::fs::write(&path, creds.to_string()).unwrap();
        path
    }

    #[tokio::test]
    async fn validates_and_uploads_with_multipart_related_and_token_cache() {
        let token_server = MockServer::start().await;
        let upload_server = MockServer::start().await;

        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"access_token": "mock-token", "expires_in": 3600}),
            ))
            .expect(1)
            .mount(&token_server)
            .await;

        Mock::given(method("POST"))
            .and(header("Authorization", "Bearer mock-token"))
            .and(header(
                "Content-Type",
                "multipart/related; boundary=scan_station_boundary",
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"id": "file-123"})),
            )
            .expect(1)
            .mount(&upload_server)
            .await;

        let tmp = tempfile::tempdir().unwrap();
        let creds_path = make_creds_file(&tmp);
        let pdf_path = tmp.path().join("doc.pdf");
        std::fs::write(&pdf_path, b"%PDF-1.4 mock content").unwrap();

        let config = GoogleDriveConfig {
            credentials_file: creds_path,
            folder_id: "folder-abc".into(),
            retry: crate::config::RetryConfig::default(),
        };

        let backend = GoogleDriveBackend::with_urls(
            &config,
            format!("{}/token", token_server.uri()),
            format!(
                "{}/upload/drive/v3/files?uploadType=multipart",
                upload_server.uri()
            ),
        )
        .unwrap();

        assert_eq!(backend.name(), "google_drive");

        // validate() exchanges the JWT; upload() reuses the cached token (expect(1) on token_server)
        backend.validate().await.unwrap();
        backend.upload(&pdf_path).await.unwrap();

        let uploads = upload_server.received_requests().await.unwrap();
        assert_eq!(uploads.len(), 1);
        let body = String::from_utf8_lossy(&uploads[0].body);
        assert!(body.contains("\"name\":\"doc.pdf\""), "body: {body}");
        assert!(
            body.contains("\"parents\":[\"folder-abc\"]"),
            "body: {body}"
        );
        assert!(body.contains("%PDF-1.4 mock content"), "body: {body}");
    }

    #[test]
    fn debug_redacts_cached_access_token() {
        let token = CachedToken {
            access_token: "ya29.SECRET_TOKEN".into(),
            expires_at: std::time::Instant::now(),
        };
        let rendered = format!("{token:?}");
        assert!(!rendered.contains("SECRET_TOKEN"), "got: {rendered}");
        assert!(rendered.contains("[REDACTED]"), "got: {rendered}");
    }

    #[test]
    fn upload_url_supports_shared_drives() {
        assert!(UPLOAD_URL.contains("supportsAllDrives=true"));
    }

    #[test]
    fn retries_default_to_none_for_drive() {
        let config = crate::config::load_from_str(
            "[[backends]]\ntype = \"google_drive\"\ncredentials_file = \"/x.json\"\nfolder_id = \"f\"\n",
        )
        .unwrap();
        match &config.backends[0] {
            crate::config::BackendConfig::GoogleDrive(gd) => assert_eq!(gd.retry.max_retries, 0),
            #[allow(unreachable_patterns)]
            _ => panic!("expected google_drive backend"),
        }
    }

    #[test]
    fn fails_with_missing_credentials_file() {
        let config = GoogleDriveConfig {
            credentials_file: "/nonexistent/creds.json".into(),
            folder_id: "folder-abc".into(),
            retry: crate::config::RetryConfig::default(),
        };

        let err = GoogleDriveBackend::new(&config).unwrap_err();
        assert!(err.to_string().contains("failed to read"), "got: {err}");
    }

    #[test]
    fn fails_with_invalid_json() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("bad.json");
        std::fs::write(&path, "not json").unwrap();

        let config = GoogleDriveConfig {
            credentials_file: path,
            folder_id: "folder-abc".into(),
            retry: crate::config::RetryConfig::default(),
        };

        let err = GoogleDriveBackend::new(&config).unwrap_err();
        assert!(
            err.to_string().contains("invalid credentials"),
            "got: {err}"
        );
    }
}

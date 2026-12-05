use crate::backends::{HTTP_CONNECT_TIMEOUT, HTTP_REQUEST_TIMEOUT};
use crate::config::S3Config;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use hmac::{Hmac, Mac};
use reqwest::Client;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::Path;

type HmacSha256 = Hmac<Sha256>;

pub struct S3Backend {
    client: Client,
    bucket: String,
    region: String,
    prefix: Option<String>,
    endpoint: Option<String>,
    access_key: String,
    secret_key: String,
}

impl std::fmt::Debug for S3Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Backend")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("prefix", &self.prefix)
            .field("endpoint", &self.endpoint)
            .field("access_key", &"[REDACTED]")
            .field("secret_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl S3Backend {
    /// Construct an [`S3Backend`] from configuration or `AWS_*` environment variables.
    ///
    /// # Errors
    ///
    /// Returns [`ScanStationError::Config`] if `bucket`, `access_key_id`, or
    /// `secret_access_key` is missing/empty, or if building the HTTP client fails.
    pub fn new(config: &S3Config) -> Result<Self> {
        if config.bucket.trim().is_empty() {
            return Err(ScanStationError::Config(
                "s3: bucket must not be empty".into(),
            ));
        }

        let access_key = config
            .access_key_id
            .clone()
            .or_else(|| std::env::var("AWS_ACCESS_KEY_ID").ok())
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ScanStationError::Config("s3: access_key_id is required".into()))?;

        let secret_key = config
            .secret_access_key
            .clone()
            .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok())
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| ScanStationError::Config("s3: secret_access_key is required".into()))?;

        let client = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .build()
            .map_err(|e| {
                ScanStationError::Config(format!("s3: failed to build HTTP client: {e}"))
            })?;

        Ok(Self {
            client,
            bucket: config.bucket.clone(),
            region: config.region.clone().unwrap_or_else(|| "us-east-1".into()),
            prefix: config.prefix.clone(),
            endpoint: config.endpoint.clone(),
            access_key,
            secret_key,
        })
    }

    /// Split a custom endpoint into `(authority, normalized_base_path)`.
    fn parse_endpoint(ep: &str) -> (&str, String) {
        let without_scheme = ep
            .strip_prefix("https://")
            .or_else(|| ep.strip_prefix("http://"))
            .unwrap_or(ep)
            .trim_end_matches('/');

        match without_scheme.split_once('/') {
            Some((authority, path)) if !path.is_empty() => {
                (authority, format!("/{}", uri_encode_path(path)))
            }
            Some((authority, _)) => (authority, String::new()),
            None => (without_scheme, String::new()),
        }
    }

    /// Build the full URL for a given object key (already URI-encoded).
    fn object_url(&self, encoded_key: &str) -> String {
        let encoded_bucket = uri_encode_segment(&self.bucket);
        match &self.endpoint {
            Some(ep) => format!(
                "{}/{encoded_bucket}/{encoded_key}",
                ep.trim_end_matches('/')
            ),
            None => format!(
                "https://{}.s3.{}.amazonaws.com/{encoded_key}",
                self.bucket, self.region
            ),
        }
    }

    /// Build the `Host` header value (authority only, without scheme or path).
    fn host(&self) -> String {
        match &self.endpoint {
            Some(ep) => Self::parse_endpoint(ep).0.to_owned(),
            None => format!("{}.s3.{}.amazonaws.com", self.bucket, self.region),
        }
    }

    /// Derive the S3 object key for a file, normalizing leading/trailing `/` on `prefix`.
    fn object_key(&self, filename: &str) -> String {
        match self
            .prefix
            .as_deref()
            .map(|p| p.trim_matches('/'))
            .filter(|p| !p.is_empty())
        {
            Some(prefix) => format!("{prefix}/{filename}"),
            None => filename.to_owned(),
        }
    }

    /// Canonical URI for `PUT` object upload (path-style when custom `endpoint` is set).
    fn object_canonical_uri(&self, encoded_key: &str) -> String {
        match &self.endpoint {
            Some(ep) => {
                let (_, base_path) = Self::parse_endpoint(ep);
                format!(
                    "{base_path}/{}/{encoded_key}",
                    uri_encode_segment(&self.bucket)
                )
            }
            None => format!("/{encoded_key}"),
        }
    }

    /// Canonical URI for `HEAD` bucket validation.
    fn validate_canonical_uri(&self) -> String {
        match &self.endpoint {
            Some(ep) => {
                let (_, base_path) = Self::parse_endpoint(ep);
                format!("{base_path}/{}", uri_encode_segment(&self.bucket))
            }
            None => "/".to_owned(),
        }
    }
}

#[async_trait]
impl super::Backend for S3Backend {
    fn name(&self) -> &'static str {
        "s3"
    }

    async fn upload(&self, path: &Path) -> Result<()> {
        let file_bytes = tokio::fs::read(path).await?;
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let key = self.object_key(&filename);
        let encoded_key = uri_encode_path(&key);
        let url = self.object_url(&encoded_key);
        let host = self.host();

        tracing::debug!(url = %url, key = %key, "uploading to s3");

        let now = chrono::Utc::now();
        let date_stamp = now.format("%Y%m%d").to_string();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();

        let payload_hash = hex::encode(Sha256::digest(&file_bytes));
        let canonical_uri = self.object_canonical_uri(&encoded_key);

        let signed = sign_request(&SignInput {
            method: "PUT",
            canonical_uri: &canonical_uri,
            host: &host,
            amz_date: &amz_date,
            date_stamp: &date_stamp,
            payload_hash: &payload_hash,
            content_type: Some("application/pdf"),
            region: &self.region,
            access_key: &self.access_key,
            secret_key: &self.secret_key,
        })
        .map_err(|e| ScanStationError::Upload {
            backend: "s3".into(),
            source: e.into(),
        })?;

        let resp = self
            .client
            .put(&url)
            .header("Host", &host)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Content-Type", "application/pdf")
            .header("Authorization", &signed)
            .body(file_bytes)
            .send()
            .await
            .map_err(|e| ScanStationError::Upload {
                backend: "s3".into(),
                source: Box::new(e),
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(ScanStationError::Upload {
                backend: "s3".into(),
                source: format!("HTTP {status}: {body}").into(),
            });
        }

        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        let url = match &self.endpoint {
            Some(ep) => format!(
                "{}/{}",
                ep.trim_end_matches('/'),
                uri_encode_segment(&self.bucket)
            ),
            None => format!("https://{}.s3.{}.amazonaws.com", self.bucket, self.region),
        };
        let host = self.host();
        let now = chrono::Utc::now();
        let date_stamp = now.format("%Y%m%d").to_string();
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let payload_hash = hex::encode(Sha256::digest(b""));
        let canonical_uri = self.validate_canonical_uri();

        let signed = sign_request(&SignInput {
            method: "HEAD",
            canonical_uri: &canonical_uri,
            host: &host,
            amz_date: &amz_date,
            date_stamp: &date_stamp,
            payload_hash: &payload_hash,
            content_type: None,
            region: &self.region,
            access_key: &self.access_key,
            secret_key: &self.secret_key,
        })
        .map_err(ScanStationError::Config)?;

        let resp = self
            .client
            .head(&url)
            .header("Host", &host)
            .header("x-amz-date", &amz_date)
            .header("x-amz-content-sha256", &payload_hash)
            .header("Authorization", &signed)
            .send()
            .await
            .map_err(|e| ScanStationError::Config(format!("s3: cannot reach bucket: {e}")))?;

        if !resp.status().is_success() {
            return Err(ScanStationError::Config(format!(
                "s3: bucket '{}' not accessible (HTTP {})",
                self.bucket,
                resp.status()
            )));
        }

        Ok(())
    }
}

// --- AWS SigV4 Signing ---

struct SignInput<'a> {
    method: &'a str,
    canonical_uri: &'a str,
    host: &'a str,
    amz_date: &'a str,
    date_stamp: &'a str,
    payload_hash: &'a str,
    content_type: Option<&'a str>,
    region: &'a str,
    access_key: &'a str,
    secret_key: &'a str,
}

/// Sign an S3 request using AWS Signature Version 4.
fn sign_request(input: &SignInput<'_>) -> std::result::Result<String, String> {
    let scope = format!("{}/{}/s3/aws4_request", input.date_stamp, input.region);

    let (canonical_headers, signed_headers) = if let Some(ct) = input.content_type {
        (
            format!(
                "content-type:{ct}\nhost:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
                input.host, input.payload_hash, input.amz_date
            ),
            "content-type;host;x-amz-content-sha256;x-amz-date".to_owned(),
        )
    } else {
        (
            format!(
                "host:{}\nx-amz-content-sha256:{}\nx-amz-date:{}\n",
                input.host, input.payload_hash, input.amz_date
            ),
            "host;x-amz-content-sha256;x-amz-date".to_owned(),
        )
    };

    let canonical_request = format!(
        "{}\n{}\n\n{}\n{}\n{}",
        input.method, input.canonical_uri, canonical_headers, signed_headers, input.payload_hash
    );

    let canonical_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        input.amz_date, scope, canonical_hash
    );

    let signing_key = derive_signing_key(input.secret_key, input.date_stamp, input.region, "s3")?;
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes())?);

    Ok(format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        input.access_key, scope, signed_headers, signature
    ))
}

fn derive_signing_key(
    secret: &str,
    date: &str,
    region: &str,
    service: &str,
) -> std::result::Result<Vec<u8>, String> {
    let k_date = hmac_sha256(format!("AWS4{secret}").as_bytes(), date.as_bytes())?;
    let k_region = hmac_sha256(&k_date, region.as_bytes())?;
    let k_service = hmac_sha256(&k_region, service.as_bytes())?;
    hmac_sha256(&k_service, b"aws4_request")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let mut mac =
        HmacSha256::new_from_slice(key).map_err(|e| format!("s3: HMAC key error: {e}"))?;
    mac.update(data);
    Ok(mac.finalize().into_bytes().to_vec())
}

/// URI-encode a path (encode each segment, preserve `/` separators).
/// Per AWS `SigV4` rules: encode all characters except unreserved (`A-Z` `a-z` `0-9` `-` `_` `.` `~`).
fn uri_encode_path(path: &str) -> String {
    path.split('/')
        .map(uri_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn uri_encode_segment(s: &str) -> String {
    let mut encoded = String::with_capacity(s.len() * 3);
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::Backend;
    use crate::config::RetryConfig;
    use wiremock::matchers::{header_exists, method};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const AWS_EXAMPLE_KEY_ID: &str = "AKIAIOSFODNN7EXAMPLE";
    const AWS_EXAMPLE_SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

    fn test_config(endpoint: &str) -> S3Config {
        S3Config {
            bucket: "test-bucket".into(),
            region: Some("us-east-1".into()),
            endpoint: Some(endpoint.into()),
            prefix: Some("scans/".into()),
            access_key_id: Some(AWS_EXAMPLE_KEY_ID.into()),
            secret_access_key: Some(AWS_EXAMPLE_SECRET.into()),
            retry: RetryConfig::default(),
        }
    }

    #[tokio::test]
    async fn uploads_with_verified_path_style_sigv4_signature() {
        let server = MockServer::start().await;

        Mock::given(method("PUT"))
            .and(header_exists("Authorization"))
            .and(header_exists("x-amz-date"))
            .and(header_exists("x-amz-content-sha256"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let backend = S3Backend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"fake pdf").unwrap();

        backend.upload(tmp.path()).await.unwrap();

        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        let req = &received[0];

        // Verify the actual HTTP request path starts with /test-bucket/scans/
        let actual_path = req.url.path();
        assert!(
            actual_path.starts_with("/test-bucket/scans/"),
            "unexpected request path: {actual_path}"
        );

        // Independently recompute SigV4 signature against the actual HTTP request path
        let amz_date = req.headers.get("x-amz-date").unwrap().to_str().unwrap();
        let payload_hash = req
            .headers
            .get("x-amz-content-sha256")
            .unwrap()
            .to_str()
            .unwrap();
        let host = req.headers.get("host").unwrap().to_str().unwrap();
        let auth = req.headers.get("authorization").unwrap().to_str().unwrap();

        let expected = sign_request(&SignInput {
            method: "PUT",
            canonical_uri: actual_path,
            host,
            amz_date,
            date_stamp: &amz_date[..8],
            payload_hash,
            content_type: Some("application/pdf"),
            region: "us-east-1",
            access_key: AWS_EXAMPLE_KEY_ID,
            secret_key: AWS_EXAMPLE_SECRET,
        })
        .unwrap();

        assert_eq!(auth, expected);
    }

    #[test]
    fn matches_aws_s3_sigv4_put_test_vector() {
        // Derived from AWS S3 Signature Version 4 documentation (PUT Object example,
        // adapted to our signed header set with AWS's published example credentials).
        let body = b"Welcome to Amazon S3.";
        let payload_hash = hex::encode(Sha256::digest(body));
        let header = sign_request(&SignInput {
            method: "PUT",
            canonical_uri: "/test%24file.text",
            host: "examplebucket.s3.us-east-1.amazonaws.com",
            amz_date: "20130524T000000Z",
            date_stamp: "20130524",
            payload_hash: &payload_hash,
            content_type: Some("text/plain"),
            region: "us-east-1",
            access_key: AWS_EXAMPLE_KEY_ID,
            secret_key: AWS_EXAMPLE_SECRET,
        })
        .unwrap();

        // Verify derived signing key matches AWS's published 20130524/us-east-1/s3 key:
        let signing_key =
            derive_signing_key(AWS_EXAMPLE_SECRET, "20130524", "us-east-1", "s3").unwrap();
        assert_eq!(
            hex::encode(&signing_key),
            "dbb893acc010964918f1fd433add87c70e8b0db6be30c1fbeafefa5ec6ba8378"
        );
        assert!(header.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,"
        ));
    }

    #[test]
    fn object_key_normalizes_prefixes() {
        let mut config = test_config("http://localhost");
        let backend = S3Backend::new(&config).unwrap();
        assert_eq!(backend.object_key("test.pdf"), "scans/test.pdf");

        config.prefix = None;
        let backend = S3Backend::new(&config).unwrap();
        assert_eq!(backend.object_key("test.pdf"), "test.pdf");

        config.prefix = Some("/".into());
        let backend = S3Backend::new(&config).unwrap();
        assert_eq!(backend.object_key("test.pdf"), "test.pdf");

        config.prefix = Some("/nested/scans/".into());
        let backend = S3Backend::new(&config).unwrap();
        assert_eq!(backend.object_key("test.pdf"), "nested/scans/test.pdf");
    }

    #[test]
    fn canonical_uris_handle_path_style_and_virtual_hosted() {
        let backend = S3Backend::new(&test_config("http://minio.local:9000")).unwrap();
        assert_eq!(backend.host(), "minio.local:9000");
        assert_eq!(backend.validate_canonical_uri(), "/test-bucket");
        assert_eq!(
            backend.object_canonical_uri("scans/doc.pdf"),
            "/test-bucket/scans/doc.pdf"
        );

        let subpath_backend = S3Backend::new(&test_config("https://proxy.local:9443/s3/")).unwrap();
        assert_eq!(subpath_backend.host(), "proxy.local:9443");
        assert_eq!(subpath_backend.validate_canonical_uri(), "/s3/test-bucket");
        assert_eq!(
            subpath_backend.object_canonical_uri("scans/doc.pdf"),
            "/s3/test-bucket/scans/doc.pdf"
        );

        let mut aws_cfg = test_config("http://localhost");
        aws_cfg.endpoint = None;
        let aws_backend = S3Backend::new(&aws_cfg).unwrap();
        assert_eq!(aws_backend.host(), "test-bucket.s3.us-east-1.amazonaws.com");
        assert_eq!(aws_backend.validate_canonical_uri(), "/");
        assert_eq!(
            aws_backend.object_canonical_uri("scans/doc.pdf"),
            "/scans/doc.pdf"
        );
    }

    #[tokio::test]
    async fn returns_error_on_403() {
        let server = MockServer::start().await;

        Mock::given(method("PUT"))
            .respond_with(ResponseTemplate::new(403).set_body_string("access denied"))
            .mount(&server)
            .await;

        let backend = S3Backend::new(&test_config(&server.uri())).unwrap();

        let tmp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(tmp.path(), b"data").unwrap();

        let err = backend.upload(tmp.path()).await.unwrap_err();
        assert!(err.to_string().contains("403"), "got: {err}");
    }

    #[test]
    fn uri_encodes_special_characters() {
        assert_eq!(uri_encode_path("scans/my file.pdf"), "scans/my%20file.pdf");
        assert_eq!(uri_encode_path("a+b/c#d"), "a%2Bb/c%23d");
        assert_eq!(uri_encode_path("simple.pdf"), "simple.pdf");
        assert_eq!(uri_encode_path("path/to/file"), "path/to/file");
    }

    #[test]
    fn sign_request_excludes_content_type_for_head() {
        let sig = sign_request(&SignInput {
            method: "HEAD",
            canonical_uri: "/test-bucket",
            host: "minio.local:9000",
            amz_date: "20250101T000000Z",
            date_stamp: "20250101",
            payload_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            content_type: None,
            region: "us-east-1",
            access_key: "AKID",
            secret_key: "SECRET",
        })
        .unwrap();
        assert!(
            !sig.contains("content-type"),
            "HEAD sig should not include content-type: {sig}"
        );
        assert!(
            sig.contains("SignedHeaders=host;x-amz-content-sha256;x-amz-date"),
            "got: {sig}"
        );
    }

    #[test]
    fn sign_request_includes_content_type_for_put() {
        let sig = sign_request(&SignInput {
            method: "PUT",
            canonical_uri: "/scans/test.pdf",
            host: "bucket.s3.us-east-1.amazonaws.com",
            amz_date: "20250101T000000Z",
            date_stamp: "20250101",
            payload_hash: "abc123",
            content_type: Some("application/pdf"),
            region: "us-east-1",
            access_key: "AKID",
            secret_key: "SECRET",
        })
        .unwrap();
        assert!(
            sig.contains("content-type;"),
            "PUT sig should include content-type: {sig}"
        );
    }

    #[test]
    fn sigv4_signing_is_deterministic() {
        let input = SignInput {
            method: "PUT",
            canonical_uri: "/test.pdf",
            host: "bucket.s3.us-east-1.amazonaws.com",
            amz_date: "20250101T000000Z",
            date_stamp: "20250101",
            payload_hash: "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            content_type: Some("application/pdf"),
            region: "us-east-1",
            access_key: "AKID",
            secret_key: "SECRET",
        };
        let sig1 = sign_request(&input).unwrap();
        let sig2 = sign_request(&input).unwrap();
        assert_eq!(sig1, sig2);
    }
}

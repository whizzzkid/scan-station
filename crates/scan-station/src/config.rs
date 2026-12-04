use crate::error::{Result, ScanStationError};
use chrono::format::{Item, StrftimeItems};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Top-level application configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct AppConfig {
    #[serde(default)]
    pub scan: ScanConfig,

    #[serde(default)]
    pub backends: Vec<BackendConfig>,

    /// Backends used only when at least one entry in `backends` fails after
    /// its retries are exhausted (`[[fallback_backends]]` in TOML).
    #[serde(default)]
    pub fallback_backends: Vec<BackendConfig>,
}

/// Configuration for the scan operation.
#[derive(Debug, Deserialize, Clone)]
pub struct ScanConfig {
    #[serde(default = "default_vendor")]
    pub vendor: String,

    #[serde(default = "default_dpi")]
    pub dpi: u32,

    #[serde(default = "default_mode")]
    pub mode: String,

    #[serde(default = "default_file_prefix")]
    pub file_prefix: String,

    #[serde(default = "default_date_format")]
    pub date_format: String,

    #[serde(default = "default_scan_program")]
    pub scan_program: String,

    #[serde(default = "default_tmp_dir")]
    pub tmp_dir: PathBuf,

    /// Clockwise rotation applied to every page after scanning (0, 90, 180, 270).
    /// Defaults to 180: sheets fed per the ADF's loading direction come out
    /// upside down otherwise.
    #[serde(default = "default_rotate")]
    pub rotate: u16,

    /// Page order of the final PDF. Defaults to `reverse`: the flipped feed
    /// that inverts pages also yields the last sheet's back side first.
    #[serde(default = "default_page_order")]
    pub page_order: PageOrder,

    /// Which scan pipeline produces the PDF. Defaults to `sane-scan-pdf`.
    #[serde(default)]
    pub engine: Engine,

    /// `scanimage` binary used by the native engine.
    #[serde(default = "default_scanimage_program")]
    pub scanimage_program: String,

    /// SANE `--source` for the native engine; empty omits the flag.
    #[serde(default = "default_source")]
    pub source: String,

    /// Extra arguments appended to the native engine's `scanimage` call.
    /// Defaults to the Fujitsu crop/length-detection flags `sane-scan-pdf`
    /// passes with `--crop`.
    #[serde(default = "default_driver_options")]
    pub driver_options: Vec<String>,

    /// Native engine: drop a page when more than this percentage of its
    /// pixels are pure white (0–100).
    #[serde(default = "default_white_threshold")]
    pub white_threshold: f64,

    /// Native engine: JPEG quality (1–100) for Color and Gray pages.
    #[serde(default = "default_jpeg_quality")]
    pub jpeg_quality: u8,
}

/// Scan pipeline that turns scanner output into a PDF.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Engine {
    /// The `sane-scan-pdf` shell script (`ImageMagick`, Ghostscript, netpbm, poppler).
    #[default]
    SaneScanPdf,
    /// `scanimage --batch` plus in-process page processing and PDF assembly.
    Native,
}

impl std::str::FromStr for Engine {
    type Err = ScanStationError;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sane-scan-pdf" => Ok(Self::SaneScanPdf),
            "native" => Ok(Self::Native),
            _ => Err(ScanStationError::Config(format!(
                "invalid scan engine '{raw}': expected \"native\" or \"sane-scan-pdf\""
            ))),
        }
    }
}

/// Order of pages in the final PDF relative to the order the scanner fed them.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PageOrder {
    /// Keep the scanner's feed order.
    Normal,
    /// Reverse the scanner's feed order.
    Reverse,
}

impl std::str::FromStr for PageOrder {
    type Err = ScanStationError;

    fn from_str(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normal" => Ok(Self::Normal),
            "reverse" => Ok(Self::Reverse),
            _ => Err(ScanStationError::Config(format!(
                "invalid page order '{raw}': expected \"normal\" or \"reverse\""
            ))),
        }
    }
}

impl Default for ScanConfig {
    fn default() -> Self {
        Self {
            vendor: default_vendor(),
            dpi: default_dpi(),
            mode: default_mode(),
            file_prefix: default_file_prefix(),
            date_format: default_date_format(),
            scan_program: default_scan_program(),
            tmp_dir: default_tmp_dir(),
            rotate: default_rotate(),
            page_order: default_page_order(),
            engine: Engine::default(),
            scanimage_program: default_scanimage_program(),
            source: default_source(),
            driver_options: default_driver_options(),
            white_threshold: default_white_threshold(),
            jpeg_quality: default_jpeg_quality(),
        }
    }
}

fn default_vendor() -> String {
    "fujitsu".into()
}
fn default_dpi() -> u32 {
    300
}
fn default_mode() -> String {
    "Color".into()
}
fn default_file_prefix() -> String {
    "scan".into()
}
fn default_date_format() -> String {
    "%Y-%m-%d-%H%M%S-%3f".into()
}
fn default_scan_program() -> String {
    "/app/sane-scan-pdf/scan".into()
}
fn default_tmp_dir() -> PathBuf {
    PathBuf::from("/tmp/scan-station")
}
fn default_rotate() -> u16 {
    180
}
fn default_page_order() -> PageOrder {
    PageOrder::Reverse
}
fn default_scanimage_program() -> String {
    "scanimage".into()
}
fn default_source() -> String {
    "ADF Duplex".into()
}
fn default_driver_options() -> Vec<String> {
    ["--swcrop=yes", "--ald=yes", "-x", "9999", "-y", "9999"]
        .into_iter()
        .map(String::from)
        .collect()
}
fn default_white_threshold() -> f64 {
    99.8
}
fn default_jpeg_quality() -> u8 {
    85
}

/// Per-backend retry configuration.
#[derive(Debug, Deserialize, Clone)]
pub struct RetryConfig {
    #[serde(default = "default_max_retries")]
    pub max_retries: u32,

    #[serde(default = "default_retry_delay_ms")]
    pub retry_delay_ms: u64,
}

impl RetryConfig {
    /// No retries, for backends whose upload is not idempotent.
    #[must_use]
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            max_retries: default_max_retries(),
            retry_delay_ms: default_retry_delay_ms(),
        }
    }
}

fn default_max_retries() -> u32 {
    2
}

fn default_retry_delay_ms() -> u64 {
    2000
}

/// Discriminated union of backend configurations.
///
/// Each variant is gated by its compile-time feature flag.
/// The `type` field in TOML selects which variant to deserialize.
#[derive(Debug, Deserialize, Clone)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BackendConfig {
    Filesystem(FilesystemConfig),

    #[cfg(feature = "papra")]
    Papra(PapraConfig),

    #[cfg(feature = "paperless")]
    Paperless(PaperlessConfig),

    #[cfg(feature = "s3")]
    S3(S3Config),

    #[cfg(feature = "gdrive")]
    GoogleDrive(GoogleDriveConfig),
}

#[derive(Debug, Deserialize, Clone)]
pub struct FilesystemConfig {
    pub path: PathBuf,

    #[serde(default)]
    pub retry: RetryConfig,
}

#[cfg(feature = "papra")]
#[derive(Deserialize, Clone)]
pub struct PapraConfig {
    pub api_url: String,
    pub api_key: String,
    pub organization_id: String,
    pub ocr_language: Option<String>,

    #[serde(default)]
    pub retry: RetryConfig,
}

#[cfg(feature = "papra")]
impl std::fmt::Debug for PapraConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PapraConfig")
            .field("api_url", &self.api_url)
            .field("api_key", &"[REDACTED]")
            .field("organization_id", &self.organization_id)
            .field("ocr_language", &self.ocr_language)
            .field("retry", &self.retry)
            .finish()
    }
}

#[cfg(feature = "paperless")]
#[derive(Deserialize, Clone)]
pub struct PaperlessConfig {
    pub api_url: String,
    pub token: String,
    pub title: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    pub correspondent: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_u64")]
    pub document_type: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_vec_u64")]
    pub tags: Option<Vec<u64>>,

    #[serde(default)]
    pub retry: RetryConfig,
}

#[cfg(feature = "paperless")]
impl std::fmt::Debug for PaperlessConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaperlessConfig")
            .field("api_url", &self.api_url)
            .field("token", &"[REDACTED]")
            .field("title", &self.title)
            .field("correspondent", &self.correspondent)
            .field("document_type", &self.document_type)
            .field("tags", &self.tags)
            .field("retry", &self.retry)
            .finish()
    }
}

#[cfg(feature = "paperless")]
#[derive(Deserialize)]
#[serde(untagged)]
enum IntOrNumericStr {
    Int(u64),
    Str(String),
}

#[cfg(feature = "paperless")]
impl IntOrNumericStr {
    fn into_u64<E: serde::de::Error>(self) -> std::result::Result<u64, E> {
        match self {
            Self::Int(n) => Ok(n),
            Self::Str(s) => s.trim().parse::<u64>().map_err(|_| {
                E::custom(format!(
                    "Paperless-NGX expects numeric primary key IDs (e.g. 1), got '{s}'"
                ))
            }),
        }
    }
}

#[cfg(feature = "paperless")]
fn deserialize_opt_u64<'de, D>(deserializer: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<IntOrNumericStr>::deserialize(deserializer)?;
    opt.map(IntOrNumericStr::into_u64).transpose()
}

#[cfg(feature = "paperless")]
fn deserialize_opt_vec_u64<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<u64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<Vec<IntOrNumericStr>>::deserialize(deserializer)?;
    opt.map(|items| items.into_iter().map(IntOrNumericStr::into_u64).collect())
        .transpose()
}

#[cfg(feature = "s3")]
#[derive(Deserialize, Clone)]
pub struct S3Config {
    pub bucket: String,
    pub region: Option<String>,
    pub endpoint: Option<String>,
    pub prefix: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,

    #[serde(default)]
    pub retry: RetryConfig,
}

#[cfg(feature = "s3")]
impl std::fmt::Debug for S3Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Config")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("prefix", &self.prefix)
            .field(
                "access_key_id",
                &self.access_key_id.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "secret_access_key",
                &self.secret_access_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("retry", &self.retry)
            .finish()
    }
}

#[cfg(feature = "gdrive")]
#[derive(Debug, Deserialize, Clone)]
pub struct GoogleDriveConfig {
    pub credentials_file: PathBuf,
    pub folder_id: String,

    /// Defaults to no retries: Drive's multipart POST has no idempotency key, so
    /// retrying after a lost response (e.g. a timeout once Drive stored the file)
    /// creates a duplicate. Opt in explicitly if duplicates are acceptable.
    #[serde(default = "RetryConfig::none")]
    pub retry: RetryConfig,
}

/// Substitute `${VAR_NAME}` placeholders inside a parsed TOML string value.
///
/// Operating on parsed [`toml::Value::String`] nodes prevents environment values
/// containing quotes, backslashes, newlines, or `#` from corrupting TOML syntax,
/// and ignores TOML comments automatically.
fn substitute_in_string(input: &str, errors: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(open) = rest.find("${") {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 2..];
        if let Some(close) = after_open.find('}') {
            let var_name = &after_open[..close];
            match std::env::var(var_name) {
                Ok(val) if !val.is_empty() => out.push_str(&val),
                _ => {
                    if !var_name.is_empty() && !errors.iter().any(|existing| existing == var_name) {
                        errors.push(var_name.to_owned());
                    }
                }
            }
            rest = &after_open[close + 1..];
        } else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        }
    }

    out.push_str(rest);
    out
}

fn substitute_value_env_vars(value: &mut toml::Value, errors: &mut Vec<String>) {
    match value {
        toml::Value::String(s) => {
            if s.contains("${") {
                *s = substitute_in_string(s, errors);
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                substitute_value_env_vars(item, errors);
            }
        }
        toml::Value::Table(table) => {
            for (_, v) in table.iter_mut() {
                substitute_value_env_vars(v, errors);
            }
        }
        toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_) => {}
    }
}

fn has_path_separator(s: &str) -> bool {
    s.contains('/') || s.contains('\\')
}

/// Validate scan settings and backend-invariant fields on [`AppConfig`].
///
/// # Errors
///
/// Returns [`ScanStationError::Config`] if `dpi` is zero, `rotate`,
/// `white_threshold`, or `jpeg_quality` is out of range, `vendor` or `file_prefix`
/// is empty or contains path separators, or `date_format` contains invalid
/// `strftime` specifiers or path separators.
pub fn validate(config: &AppConfig) -> Result<()> {
    if config.scan.dpi == 0 {
        return Err(ScanStationError::Config(
            "scan.dpi must be greater than 0".into(),
        ));
    }
    if !crate::pdf::VALID_ROTATIONS.contains(&config.scan.rotate) {
        return Err(ScanStationError::Config(format!(
            "invalid scan.rotate {}: expected one of {:?}",
            config.scan.rotate,
            crate::pdf::VALID_ROTATIONS
        )));
    }
    if !(0.0..=100.0).contains(&config.scan.white_threshold) {
        return Err(ScanStationError::Config(format!(
            "invalid scan.white_threshold {}: expected a percentage from 0 to 100",
            config.scan.white_threshold
        )));
    }
    if !(1..=100).contains(&config.scan.jpeg_quality) {
        return Err(ScanStationError::Config(format!(
            "invalid scan.jpeg_quality {}: expected 1 to 100",
            config.scan.jpeg_quality
        )));
    }
    if config.scan.vendor.trim().is_empty() || has_path_separator(&config.scan.vendor) {
        return Err(ScanStationError::Config(format!(
            "invalid scan.vendor '{}'",
            config.scan.vendor
        )));
    }
    if config.scan.file_prefix.trim().is_empty() || has_path_separator(&config.scan.file_prefix) {
        return Err(ScanStationError::Config(format!(
            "invalid scan.file_prefix '{}'",
            config.scan.file_prefix
        )));
    }
    if config.scan.date_format.trim().is_empty()
        || has_path_separator(&config.scan.date_format)
        || StrftimeItems::new(&config.scan.date_format).any(|item| matches!(item, Item::Error))
    {
        return Err(ScanStationError::Config(format!(
            "invalid scan.date_format '{}'",
            config.scan.date_format
        )));
    }
    Ok(())
}

/// Load configuration with a three-tier fallback:
///
/// 1. If the TOML file at `path` exists -> load, resolve `${ENV_VAR}`, and apply `SCAN_*` overrides
/// 2. If no file -> build config from `SCAN_*` environment variables with defaults
/// 3. CLI flags override both (handled by the caller, followed by [`validate`])
///
/// # Errors
///
/// Returns [`ScanStationError::Config`] if reading or parsing the TOML file fails,
/// a referenced `${ENV_VAR}` is unset or empty, or an override/field fails validation.
pub fn load(path: &Path) -> Result<AppConfig> {
    if path.exists() {
        tracing::info!(path = %path.display(), "loading config from file");
        load_from_file(path)
    } else {
        tracing::info!("no config file found, using environment variables and defaults");
        load_from_env()
    }
}

fn parse_and_substitute(toml_str: &str, source_label: &str) -> Result<AppConfig> {
    let mut value: toml::Value = toml::from_str(toml_str)
        .map_err(|e| ScanStationError::Config(format!("failed to parse {source_label}: {e}")))?;

    let mut errors = Vec::new();
    substitute_value_env_vars(&mut value, &mut errors);

    if !errors.is_empty() {
        return Err(ScanStationError::Config(format!(
            "missing or empty environment variables: {}",
            errors.join(", ")
        )));
    }

    let config: AppConfig = value
        .try_into()
        .map_err(|e| ScanStationError::Config(format!("failed to parse {source_label}: {e}")))?;

    Ok(config)
}

fn load_from_file(path: &Path) -> Result<AppConfig> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| ScanStationError::Config(format!("failed to read {}: {e}", path.display())))?;

    let mut config = parse_and_substitute(&raw, &path.display().to_string())?;
    apply_env_overrides(&mut config)?;
    validate(&config)?;
    Ok(config)
}

/// Build config entirely from environment variables with sensible defaults.
fn load_from_env() -> Result<AppConfig> {
    let mut config = AppConfig {
        scan: ScanConfig::default(),
        backends: vec![BackendConfig::Filesystem(FilesystemConfig {
            path: PathBuf::from("/scans"),
            retry: RetryConfig::default(),
        })],
        fallback_backends: Vec::new(),
    };

    apply_env_overrides(&mut config)?;
    validate(&config)?;
    Ok(config)
}

/// Apply `SCAN_*` environment variable overrides on top of any config.
fn apply_env_overrides(config: &mut AppConfig) -> Result<()> {
    if let Ok(v) = std::env::var("SCAN_VENDOR") {
        config.scan.vendor = v;
    }
    if let Ok(raw) = std::env::var("SCAN_DPI") {
        let dpi: u32 = raw.parse().map_err(|_| {
            ScanStationError::Config(format!(
                "invalid SCAN_DPI '{raw}': expected positive integer"
            ))
        })?;
        if dpi == 0 {
            return Err(ScanStationError::Config(
                "invalid SCAN_DPI '0': must be greater than 0".into(),
            ));
        }
        config.scan.dpi = dpi;
    }
    if let Ok(v) = std::env::var("SCAN_MODE") {
        config.scan.mode = v;
    }
    if let Ok(v) = std::env::var("SCAN_FILE_PREFIX") {
        config.scan.file_prefix = v;
    }
    if let Ok(v) = std::env::var("SCAN_DATE_FORMAT") {
        config.scan.date_format = v;
    }
    if let Ok(v) = std::env::var("SCAN_PROGRAM") {
        config.scan.scan_program = v;
    }
    if let Ok(v) = std::env::var("SCAN_TMP_DIR") {
        config.scan.tmp_dir = PathBuf::from(v);
    }
    if let Ok(raw) = std::env::var("SCAN_ROTATE") {
        config.scan.rotate = raw.trim().parse().map_err(|_| {
            ScanStationError::Config(format!(
                "invalid SCAN_ROTATE '{raw}': expected 0, 90, 180, or 270"
            ))
        })?;
    }
    if let Ok(raw) = std::env::var("SCAN_PAGE_ORDER") {
        config.scan.page_order = raw.parse()?;
    }
    if let Ok(raw) = std::env::var("SCAN_ENGINE") {
        config.scan.engine = raw.parse()?;
    }
    if let Ok(v) = std::env::var("SCAN_SCANIMAGE_PROGRAM") {
        config.scan.scanimage_program = v;
    }
    if let Ok(v) = std::env::var("SCAN_SOURCE") {
        config.scan.source = v;
    }
    if let Ok(raw) = std::env::var("SCAN_DRIVER_OPTIONS") {
        // Whitespace-split: an argument containing spaces needs the TOML array.
        config.scan.driver_options = raw.split_whitespace().map(String::from).collect();
    }
    if let Ok(raw) = std::env::var("SCAN_WHITE_THRESHOLD") {
        config.scan.white_threshold = raw.trim().parse().map_err(|_| {
            ScanStationError::Config(format!(
                "invalid SCAN_WHITE_THRESHOLD '{raw}': expected a percentage from 0 to 100"
            ))
        })?;
    }
    if let Ok(raw) = std::env::var("SCAN_JPEG_QUALITY") {
        config.scan.jpeg_quality = raw.trim().parse().map_err(|_| {
            ScanStationError::Config(format!(
                "invalid SCAN_JPEG_QUALITY '{raw}': expected 1 to 100"
            ))
        })?;
    }
    #[allow(irrefutable_let_patterns)]
    if let Ok(v) = std::env::var("SCAN_OUTPUT_DIR")
        && config.backends.len() == 1
        && let BackendConfig::Filesystem(fs) = &mut config.backends[0]
    {
        fs.path = PathBuf::from(v);
    }
    Ok(())
}

/// Load configuration from a TOML string (useful for tests).
///
/// # Errors
///
/// Returns [`ScanStationError::Config`] if parsing, `${ENV_VAR}` resolution,
/// or validation fails.
pub fn load_from_str(toml_str: &str) -> Result<AppConfig> {
    let config = parse_and_substitute(toml_str, "config")?;
    validate(&config)?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    fn parses_minimal_config() {
        let config = load_from_str("").unwrap();
        assert_eq!(config.scan.vendor, "fujitsu");
        assert_eq!(config.scan.dpi, 300);
        assert_eq!(config.scan.mode, "Color");
        assert!(config.backends.is_empty());
    }

    #[test]
    fn parses_scan_config() {
        let toml = r#"
[scan]
vendor = "canon"
dpi = 600
mode = "Gray"
file_prefix = "doc"
"#;
        let config = load_from_str(toml).unwrap();
        assert_eq!(config.scan.vendor, "canon");
        assert_eq!(config.scan.dpi, 600);
        assert_eq!(config.scan.mode, "Gray");
        assert_eq!(config.scan.file_prefix, "doc");
    }

    #[test]
    fn parses_filesystem_backend() {
        let toml = r#"
[[backends]]
type = "filesystem"
path = "/scans"
"#;
        let config = load_from_str(toml).unwrap();
        assert_eq!(config.backends.len(), 1);
        match &config.backends[0] {
            BackendConfig::Filesystem(fs) => {
                assert_eq!(fs.path, PathBuf::from("/scans"));
                assert_eq!(fs.retry.max_retries, 2);
                assert_eq!(fs.retry.retry_delay_ms, 2000);
            }
            #[allow(unreachable_patterns)]
            _ => panic!("expected filesystem backend"),
        }
    }

    #[test]
    fn parses_filesystem_with_retry() {
        let toml = r#"
[[backends]]
type = "filesystem"
path = "/scans"
[backends.retry]
max_retries = 3
retry_delay_ms = 2000
"#;
        let config = load_from_str(toml).unwrap();
        match &config.backends[0] {
            BackendConfig::Filesystem(fs) => {
                assert_eq!(fs.retry.max_retries, 3);
                assert_eq!(fs.retry.retry_delay_ms, 2000);
            }
            #[allow(unreachable_patterns)]
            _ => panic!("expected filesystem backend"),
        }
    }

    #[test]
    fn fallback_backends_parse_separately() {
        let config = load_from_str(
            r#"
[[backends]]
type = "filesystem"
path = "/scans"

[[fallback_backends]]
type = "filesystem"
path = "/scans/failed"
"#,
        )
        .unwrap();
        assert_eq!(config.backends.len(), 1);
        assert_eq!(config.fallback_backends.len(), 1);
        match &config.fallback_backends[0] {
            BackendConfig::Filesystem(fs) => assert_eq!(fs.path, PathBuf::from("/scans/failed")),
            #[allow(unreachable_patterns)]
            other => panic!("expected filesystem fallback, got {other:?}"),
        }
    }

    #[test]
    fn fallback_backends_default_to_empty() {
        let config = load_from_str("").unwrap();
        assert!(config.fallback_backends.is_empty());
    }

    #[test]
    fn multiple_filesystem_backends() {
        let toml = r#"
[[backends]]
type = "filesystem"
path = "/scans"

[[backends]]
type = "filesystem"
path = "/backup"
"#;
        let config = load_from_str(toml).unwrap();
        assert_eq!(config.backends.len(), 2);
    }

    #[cfg(feature = "paperless")]
    #[test]
    fn paperless_accepts_numeric_ids_and_rejects_tag_names() {
        let valid = r#"
[[backends]]
type = "paperless"
api_url = "https://paperless.example.com"
token = "tok"
correspondent = 2
document_type = "5"
tags = [1, "7"]
"#;
        let cfg = load_from_str(valid).unwrap();
        match &cfg.backends[0] {
            BackendConfig::Paperless(p) => {
                assert_eq!(p.correspondent, Some(2));
                assert_eq!(p.document_type, Some(5));
                assert_eq!(p.tags.as_deref(), Some(&[1, 7][..]));
            }
            _ => panic!("expected paperless backend"),
        }

        let invalid = r#"
[[backends]]
type = "paperless"
api_url = "https://paperless.example.com"
token = "tok"
tags = ["scanned"]
"#;
        let err = load_from_str(invalid).unwrap_err();
        assert!(err.to_string().contains("numeric"), "got: {err}");
    }

    #[test]
    #[serial]
    fn env_substitution_handles_quotes_comments_and_special_chars() {
        unsafe {
            std::env::set_var("TEST_SCAN_STATION_KEY", "sec\"ret\\123#ok");
        }
        let toml = r#"
# Full-line comment with ${UNSET_IN_COMMENT}
[[backends]]
type = "filesystem" # inline comment with ${ALSO_UNSET_IN_COMMENT}
path = "${TEST_SCAN_STATION_KEY}/scans"
"#;
        let config = load_from_str(toml).unwrap();
        match &config.backends[0] {
            BackendConfig::Filesystem(fs) => {
                assert_eq!(fs.path, PathBuf::from("sec\"ret\\123#ok/scans"));
            }
            #[allow(unreachable_patterns)]
            _ => panic!("expected filesystem backend"),
        }
        unsafe { std::env::remove_var("TEST_SCAN_STATION_KEY") };
    }

    #[test]
    #[serial]
    fn empty_env_var_returns_error() {
        unsafe { std::env::set_var("TEST_EMPTY_SECRET", "") };
        let toml = r#"
[[backends]]
type = "filesystem"
path = "${TEST_EMPTY_SECRET}/scans"
"#;
        let err = load_from_str(toml).unwrap_err();
        assert!(err.to_string().contains("TEST_EMPTY_SECRET"), "got: {err}");
        unsafe { std::env::remove_var("TEST_EMPTY_SECRET") };
    }

    #[test]
    fn missing_env_var_returns_error() {
        let toml = r#"
[[backends]]
type = "filesystem"
path = "${DEFINITELY_DOES_NOT_EXIST_XYZ}/scans"
"#;
        let err = load_from_str(toml).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("DEFINITELY_DOES_NOT_EXIST_XYZ"), "got: {msg}");
    }

    #[test]
    fn invalid_date_format_returns_error() {
        let toml = r#"
[scan]
date_format = "%Q-broken"
"#;
        let err = load_from_str(toml).unwrap_err();
        assert!(err.to_string().contains("date_format"), "got: {err}");
    }

    #[test]
    fn invalid_toml_returns_error() {
        let err = load_from_str("[[invalid").unwrap_err();
        assert!(err.to_string().contains("failed to parse"), "got: {err}");
    }

    #[test]
    fn unknown_backend_type_returns_error() {
        let toml = r#"
[[backends]]
type = "nonexistent"
path = "/scans"
"#;
        let err = load_from_str(toml).unwrap_err();
        assert!(err.to_string().contains("failed to parse"), "got: {err}");
    }

    #[test]
    #[serial]
    fn load_from_env_returns_defaults() {
        let config = load_from_env().unwrap();
        assert_eq!(config.scan.vendor, "fujitsu");
        assert_eq!(config.scan.dpi, 300);
        assert_eq!(config.backends.len(), 1);
        match &config.backends[0] {
            BackendConfig::Filesystem(fs) => assert_eq!(fs.path, PathBuf::from("/scans")),
            #[allow(unreachable_patterns)]
            _ => panic!("expected filesystem backend"),
        }
    }

    #[test]
    #[serial]
    fn env_overrides_apply_to_scan_config() {
        unsafe {
            std::env::set_var("SCAN_VENDOR", "canon");
            std::env::set_var("SCAN_DPI", "600");
            std::env::set_var("SCAN_MODE", "Gray");
        }
        let config = load_from_env().unwrap();
        assert_eq!(config.scan.vendor, "canon");
        assert_eq!(config.scan.dpi, 600);
        assert_eq!(config.scan.mode, "Gray");
        unsafe {
            std::env::remove_var("SCAN_VENDOR");
            std::env::remove_var("SCAN_DPI");
            std::env::remove_var("SCAN_MODE");
        }
    }

    #[test]
    fn orientation_defaults_to_rotate_180_reverse() {
        let config = load_from_str("").unwrap();
        assert_eq!(config.scan.rotate, 180);
        assert_eq!(config.scan.page_order, PageOrder::Reverse);
    }

    #[test]
    fn parses_orientation_from_toml() {
        let toml = r#"
[scan]
rotate = 90
page_order = "normal"
"#;
        let config = load_from_str(toml).unwrap();
        assert_eq!(config.scan.rotate, 90);
        assert_eq!(config.scan.page_order, PageOrder::Normal);
    }

    #[test]
    fn rejects_invalid_rotate_in_toml() {
        let err = load_from_str("[scan]\nrotate = 45\n").unwrap_err();
        assert!(err.to_string().contains("scan.rotate 45"), "got: {err}");
    }

    #[test]
    fn rejects_invalid_page_order_in_toml() {
        assert!(load_from_str("[scan]\npage_order = \"sideways\"\n").is_err());
    }

    #[test]
    #[serial]
    fn env_overrides_orientation() {
        unsafe {
            std::env::set_var("SCAN_ROTATE", "0");
            std::env::set_var("SCAN_PAGE_ORDER", "Normal");
        }
        let config = load_from_env();
        unsafe {
            std::env::remove_var("SCAN_ROTATE");
            std::env::remove_var("SCAN_PAGE_ORDER");
        }
        let config = config.unwrap();
        assert_eq!(config.scan.rotate, 0);
        assert_eq!(config.scan.page_order, PageOrder::Normal);
    }

    #[test]
    #[serial]
    fn invalid_orientation_env_returns_error() {
        unsafe { std::env::set_var("SCAN_ROTATE", "45") };
        let err = load_from_env().unwrap_err();
        unsafe { std::env::remove_var("SCAN_ROTATE") };
        assert!(err.to_string().contains("scan.rotate 45"), "got: {err}");

        unsafe { std::env::set_var("SCAN_ROTATE", "upside-down") };
        let err = load_from_env().unwrap_err();
        unsafe { std::env::remove_var("SCAN_ROTATE") };
        assert!(err.to_string().contains("SCAN_ROTATE"), "got: {err}");

        unsafe { std::env::set_var("SCAN_PAGE_ORDER", "sideways") };
        let err = load_from_env().unwrap_err();
        unsafe { std::env::remove_var("SCAN_PAGE_ORDER") };
        assert!(err.to_string().contains("invalid page order"), "got: {err}");
    }

    #[test]
    fn native_engine_settings_default_to_legacy_behavior() {
        let scan = load_from_str("").unwrap().scan;
        assert_eq!(scan.engine, Engine::SaneScanPdf);
        assert_eq!(scan.scanimage_program, "scanimage");
        assert_eq!(scan.source, "ADF Duplex");
        assert_eq!(
            scan.driver_options,
            ["--swcrop=yes", "--ald=yes", "-x", "9999", "-y", "9999"]
        );
        assert!((scan.white_threshold - 99.8).abs() < f64::EPSILON);
        assert_eq!(scan.jpeg_quality, 85);
    }

    #[test]
    fn parses_native_engine_settings_from_toml() {
        let toml = r#"
[scan]
engine = "native"
source = "ADF Front"
driver_options = ["--page-height", "355.6"]
white_threshold = 99.5
jpeg_quality = 70
"#;
        let scan = load_from_str(toml).unwrap().scan;
        assert_eq!(scan.engine, Engine::Native);
        assert_eq!(scan.source, "ADF Front");
        assert_eq!(scan.driver_options, ["--page-height", "355.6"]);
        assert!((scan.white_threshold - 99.5).abs() < f64::EPSILON);
        assert_eq!(scan.jpeg_quality, 70);
    }

    #[test]
    fn rejects_invalid_engine_in_toml() {
        let err = load_from_str("[scan]\nengine = \"magic\"\n").unwrap_err();
        assert!(err.to_string().contains("failed to parse"), "got: {err}");
    }

    #[test]
    fn rejects_out_of_range_native_settings() {
        for (toml, needle) in [
            (
                "[scan]\nwhite_threshold = 100.5\n",
                "scan.white_threshold 100.5",
            ),
            (
                "[scan]\nwhite_threshold = -1.0\n",
                "scan.white_threshold -1",
            ),
            (
                "[scan]\nwhite_threshold = nan\n",
                "scan.white_threshold NaN",
            ),
            ("[scan]\njpeg_quality = 0\n", "scan.jpeg_quality 0"),
            ("[scan]\njpeg_quality = 101\n", "scan.jpeg_quality 101"),
        ] {
            let err = load_from_str(toml).unwrap_err();
            assert!(err.to_string().contains(needle), "{toml:?} got: {err}");
        }
    }

    #[test]
    #[serial]
    fn env_overrides_native_engine_settings() {
        unsafe {
            std::env::set_var("SCAN_ENGINE", " Native ");
            std::env::set_var("SCAN_SCANIMAGE_PROGRAM", "/opt/scanimage");
            std::env::set_var("SCAN_SOURCE", "Automatic Document Feeder");
            std::env::set_var("SCAN_DRIVER_OPTIONS", "  --batch-count=2   -x 50 ");
            std::env::set_var("SCAN_WHITE_THRESHOLD", "99.9");
            std::env::set_var("SCAN_JPEG_QUALITY", "60");
        }
        let config = load_from_env();
        unsafe {
            for var in [
                "SCAN_ENGINE",
                "SCAN_SCANIMAGE_PROGRAM",
                "SCAN_SOURCE",
                "SCAN_DRIVER_OPTIONS",
                "SCAN_WHITE_THRESHOLD",
                "SCAN_JPEG_QUALITY",
            ] {
                std::env::remove_var(var);
            }
        }
        let scan = config.unwrap().scan;
        assert_eq!(scan.engine, Engine::Native);
        assert_eq!(scan.scanimage_program, "/opt/scanimage");
        assert_eq!(scan.source, "Automatic Document Feeder");
        assert_eq!(scan.driver_options, ["--batch-count=2", "-x", "50"]);
        assert!((scan.white_threshold - 99.9).abs() < f64::EPSILON);
        assert_eq!(scan.jpeg_quality, 60);
    }

    #[test]
    #[serial]
    fn empty_driver_options_env_clears_defaults() {
        unsafe { std::env::set_var("SCAN_DRIVER_OPTIONS", "") };
        let config = load_from_env();
        unsafe { std::env::remove_var("SCAN_DRIVER_OPTIONS") };
        assert_eq!(config.unwrap().scan.driver_options, Vec::<String>::new());
    }

    #[test]
    #[serial]
    fn invalid_native_engine_env_returns_error() {
        for (var, value, needle) in [
            ("SCAN_ENGINE", "magic", "invalid scan engine 'magic'"),
            ("SCAN_WHITE_THRESHOLD", "lots", "SCAN_WHITE_THRESHOLD"),
            ("SCAN_WHITE_THRESHOLD", "150", "scan.white_threshold 150"),
            ("SCAN_JPEG_QUALITY", "high", "SCAN_JPEG_QUALITY"),
            ("SCAN_JPEG_QUALITY", "300", "SCAN_JPEG_QUALITY"),
            ("SCAN_JPEG_QUALITY", "0", "scan.jpeg_quality 0"),
        ] {
            unsafe { std::env::set_var(var, value) };
            let err = load_from_env().unwrap_err();
            unsafe { std::env::remove_var(var) };
            assert!(err.to_string().contains(needle), "{var}={value} got: {err}");
        }
    }

    #[test]
    #[serial]
    fn invalid_scan_dpi_env_returns_error() {
        unsafe { std::env::set_var("SCAN_DPI", "not-a-number") };
        let err = load_from_env().unwrap_err();
        unsafe { std::env::remove_var("SCAN_DPI") };
        assert!(err.to_string().contains("SCAN_DPI"), "got: {err}");
    }

    #[test]
    #[serial]
    fn env_output_dir_overrides_filesystem_path() {
        unsafe { std::env::set_var("SCAN_OUTPUT_DIR", "/custom/path") };
        let config = load_from_env().unwrap();
        match &config.backends[0] {
            BackendConfig::Filesystem(fs) => assert_eq!(fs.path, PathBuf::from("/custom/path")),
            #[allow(unreachable_patterns)]
            _ => panic!("expected filesystem backend"),
        }
        unsafe { std::env::remove_var("SCAN_OUTPUT_DIR") };
    }

    #[test]
    #[serial]
    fn load_falls_back_to_env_when_no_file() {
        let config = load(Path::new("/nonexistent/config.toml")).unwrap();
        assert_eq!(config.scan.vendor, "fujitsu");
        assert_eq!(config.backends.len(), 1);
    }
}

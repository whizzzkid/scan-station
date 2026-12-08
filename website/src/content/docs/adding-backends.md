---
title: Adding Backends
description: Step-by-step developer guide for contributing a new feature-gated upload backend to scan-station.
---

Every upload backend in `scan-station` is a raw HTTP or filesystem operation—no cloud SDKs are used, keeping binary size small on single-board computers.

## Step 1: Add Feature Flag to `Cargo.toml`

In `crates/scan-station/Cargo.toml`:

```toml
[features]
# Add your feature (pull in reqwest if you need HTTP)
my_backend = ["dep:reqwest"]

# Add to all-backends
all-backends = ["filesystem", "http-backends", "cloud-backends", "my_backend"]
```

## Step 2: Add Config Struct

In `crates/scan-station/src/config.rs`, add a variant to `BackendConfig` and implement `Debug` with secrets redacted:

```rust
// Add to the BackendConfig enum:
#[cfg(feature = "my_backend")]
MyBackend(MyBackendConfig),

#[cfg(feature = "my_backend")]
#[derive(Deserialize, Clone)]
pub struct MyBackendConfig {
    pub api_url: String,
    pub api_key: String,

    #[serde(default)]
    pub retry: RetryConfig,
}

#[cfg(feature = "my_backend")]
impl std::fmt::Debug for MyBackendConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MyBackendConfig")
            .field("api_url", &self.api_url)
            .field("api_key", &"[REDACTED]")
            .field("retry", &self.retry)
            .finish()
    }
}
```

## Step 3: Implement the `Backend` Trait

Create `crates/scan-station/src/backends/my_backend.rs` and implement `super::Backend`:

```rust
use crate::backends::{HTTP_CONNECT_TIMEOUT, HTTP_REQUEST_TIMEOUT};
use crate::config::MyBackendConfig;
use crate::error::{Result, ScanStationError};
use async_trait::async_trait;
use reqwest::Client;
use std::path::Path;

pub struct MyBackend {
    client: Client,
    api_url: String,
    api_key: String,
}

#[async_trait]
impl super::Backend for MyBackend {
    fn name(&self) -> &'static str {
        "my_backend"
    }

    async fn upload(&self, path: &Path) -> Result<()> {
        // Perform raw HTTP upload with HTTP_CONNECT_TIMEOUT / HTTP_REQUEST_TIMEOUT
        let _ = (path, &self.client, &self.api_url, &self.api_key);
        Ok(())
    }

    async fn validate(&self) -> Result<()> {
        Ok(())
    }
}
```

## Step 4: Register in `backends/mod.rs`

In `crates/scan-station/src/backends/mod.rs`:

```rust
#[cfg(feature = "my_backend")]
pub mod my_backend;

// In create_backend():
#[cfg(feature = "my_backend")]
BackendConfig::MyBackend(c) => Ok(Arc::new(my_backend::MyBackend::new(c)?)),

// In extract_retry_configs():
#[cfg(feature = "my_backend")]
BackendConfig::MyBackend(c) => c.retry.clone(),
```

## Step 5: Add Tests, Examples & Docs

1. Add unit/integration tests in `crates/scan-station/src/backends/my_backend.rs` using `wiremock` for HTTP or `tempfile` for filesystem.
2. Add commented example config sections to `config.example.toml` and `example/config.toml`.
3. Document the backend in `README.md` and `website/src/content/docs/backends.mdx`.

## Step 6: Verify

```sh
cargo test -p scan-station --features my_backend
cargo test --workspace --features all-backends
cargo clippy --workspace --features all-backends --all-targets -- -D clippy::pedantic -D warnings
```

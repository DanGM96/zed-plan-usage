//! HTTP helpers shared by the Claude and Codex usage requests.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::usage::FetchError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_BACKOFF_SECS: i64 = 5 * 60;
const MAX_BACKOFF_SECS: i64 = 60 * 60;

/// An agent that returns HTTP error statuses as responses instead of errors.
/// Proxies come from the usual `HTTPS_PROXY`/`ALL_PROXY` variables.
pub fn agent() -> ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT
        .get_or_init(|| {
            // rustls marks ring as deprecated because it lacks post-quantum
            // key exchange. That doesn't matter for reading usage numbers,
            // and ring builds for every target Zed runs on.
            #[allow(deprecated)]
            let crypto = rustls::crypto::ring::default_provider();
            let tls = TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::PlatformVerifier)
                .unversioned_rustls_crypto_provider(Arc::new(crypto))
                .build();
            ureq::Agent::config_builder()
                .timeout_global(Some(REQUEST_TIMEOUT))
                .http_status_as_error(false)
                .tls_config(tls)
                .build()
                .into()
        })
        .clone()
}

/// The error for an HTTP 429, honouring `Retry-After` (in seconds) up to an hour.
pub fn rate_limited<B>(response: &ureq::http::Response<B>) -> FetchError {
    let retry_after_secs = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(DEFAULT_BACKOFF_SECS)
        .min(MAX_BACKOFF_SECS);
    FetchError::RateLimited { retry_after_secs }
}

/// Runs `command --version` and returns the first token that starts with a
/// digit, e.g. `2.1.352` from `2.1.352 (Claude Code)` or `0.179.0` from
/// `codex-cli 0.179.0`.
pub fn cli_version(command: &str) -> Option<String> {
    let output = crate::process::command(command).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
}

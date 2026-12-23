//! HTTP helpers shared by the Claude and Codex usage requests.

use std::time::Duration;

use crate::usage::FetchError;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_BACKOFF_SECS: i64 = 5 * 60;
const MAX_BACKOFF_SECS: i64 = 60 * 60;

/// An agent that returns HTTP error statuses as responses instead of errors.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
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
    let output = std::process::Command::new(command).arg("--version").output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .split_whitespace()
        .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned)
}

//! Claude plan usage from Anthropic's OAuth usage endpoint.
//!
//! The endpoint is undocumented, so parsing is lenient. The OAuth token comes
//! from Claude Code's credentials file and is never refreshed here: refreshing
//! rotates the refresh token and could sign Claude Code out.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use crate::settings::ClaudeSettings;
use crate::usage::{FetchError, Usage, Window};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA: &str = "oauth-2025-04-20";
/// Used when `claude --version` fails. Requests without a Claude Code user
/// agent land in a low-limit bucket and hit 429s.
const FALLBACK_CLI_VERSION: &str = "2.1.352";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_BACKOFF_SECS: i64 = 5 * 60;
const MAX_BACKOFF_SECS: i64 = 60 * 60;
const TOKEN_EXPIRED: &str = "token expired, run claude to renew it";

pub fn credentials_path(settings: &ClaudeSettings) -> PathBuf {
    if settings.credentials_path.is_empty() {
        crate::home_dir().join(".claude").join(".credentials.json")
    } else {
        crate::expand_home(&settings.credentials_path)
    }
}

/// Version string for the User-Agent, from `claude --version`.
pub fn cli_version() -> String {
    Command::new("claude")
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.split_whitespace().next().map(str::to_owned)
        })
        .filter(|v| v.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .unwrap_or_else(|| FALLBACK_CLI_VERSION.to_owned())
}

struct Credentials {
    access_token: String,
    expires_at_ms: Option<i64>,
    subscription_type: Option<String>,
}

fn read_credentials(path: &Path, custom_path: bool) -> Result<Credentials, FetchError> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !custom_path => {
            return Err(FetchError::Absent);
        }
        Err(err) => {
            return Err(FetchError::Failed(format!(
                "can't read {}: {err}",
                path.display()
            )));
        }
    };
    let json: Value = serde_json::from_str(&text)
        .map_err(|err| FetchError::Failed(format!("invalid credentials file: {err}")))?;
    let oauth = &json["claudeAiOauth"];
    let access_token = oauth["accessToken"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| FetchError::Failed("no OAuth token in credentials file".into()))?
        .to_owned();
    Ok(Credentials {
        access_token,
        expires_at_ms: oauth["expiresAt"].as_i64(),
        subscription_type: oauth["subscriptionType"].as_str().map(str::to_owned),
    })
}

pub fn fetch(settings: &ClaudeSettings, cli_version: &str) -> Result<Usage, FetchError> {
    let creds = read_credentials(
        &credentials_path(settings),
        !settings.credentials_path.is_empty(),
    )?;
    let now_ms = jiff::Timestamp::now().as_millisecond();
    if creds.expires_at_ms.is_some_and(|exp| exp <= now_ms) {
        return Err(FetchError::Failed(TOKEN_EXPIRED.into()));
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(REQUEST_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let mut response = agent
        .get(USAGE_URL)
        .header("Authorization", &format!("Bearer {}", creds.access_token))
        .header("anthropic-beta", OAUTH_BETA)
        .header("User-Agent", &format!("claude-code/{cli_version}"))
        .header("Content-Type", "application/json")
        .call()
        .map_err(|err| FetchError::Failed(format!("network error: {err}")))?;

    match response.status().as_u16() {
        200..=299 => {}
        401 | 403 => return Err(FetchError::Failed(TOKEN_EXPIRED.into())),
        429 => {
            let retry_after_secs = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<i64>().ok())
                .filter(|secs| *secs > 0)
                .unwrap_or(DEFAULT_BACKOFF_SECS)
                .min(MAX_BACKOFF_SECS);
            return Err(FetchError::RateLimited { retry_after_secs });
        }
        status => return Err(FetchError::Failed(format!("usage API returned HTTP {status}"))),
    }

    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| FetchError::Failed(format!("can't read response: {err}")))?;
    let json: Value = serde_json::from_str(&body)
        .map_err(|err| FetchError::Failed(format!("invalid usage response: {err}")))?;
    parse(&json, creds.subscription_type)
}

fn parse_time(value: &Value) -> Option<i64> {
    value
        .as_str()
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .map(|t| t.as_second())
}

fn window_from_object(obj: &Value, key: &str, label: String, mins: i64, primary: bool) -> Option<Window> {
    let used_percent = obj["utilization"].as_f64()?;
    Some(Window {
        key: key.to_owned(),
        label,
        used_percent,
        resets_at: parse_time(&obj["resets_at"]),
        duration_mins: Some(mins),
        primary,
    })
}

/// Label for a `seven_day_<suffix>` field: `seven_day_opus` -> `Opus 7d`.
fn scoped_label(suffix: &str) -> String {
    let name = match suffix {
        "oauth_apps" => "Apps".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect::<String>().replace('_', " "),
                None => return "7d".into(),
            }
        }
    };
    format!("{name} 7d")
}

pub fn parse(json: &Value, plan: Option<String>) -> Result<Usage, FetchError> {
    let mut windows = Vec::new();

    if let Some(w) = window_from_object(&json["five_hour"], "five_hour", "5h".into(), 300, true) {
        windows.push(w);
    }
    if let Some(w) = window_from_object(&json["seven_day"], "seven_day", "7d".into(), 10080, true) {
        windows.push(w);
    }

    // Per-model weekly limits, e.g. `seven_day_opus`. Most are null.
    if let Some(map) = json.as_object() {
        for (key, value) in map {
            if let Some(suffix) = key.strip_prefix("seven_day_")
                && let Some(w) = window_from_object(value, key, scoped_label(suffix), 10080, false)
            {
                windows.push(w);
            }
        }
    }

    // Newer per-model entries in `limits[]`.
    if let Some(limits) = json["limits"].as_array() {
        for limit in limits {
            if limit["kind"].as_str() != Some("weekly_scoped") {
                continue;
            }
            let Some(model) = limit["scope"]["model"]["display_name"].as_str() else {
                continue;
            };
            let Some(percent) = limit["percent_precise"].as_f64().or(limit["percent"].as_f64()) else {
                continue;
            };
            let label = format!("{model} 7d");
            if windows.iter().any(|w| w.label == label) {
                continue;
            }
            windows.push(Window {
                key: format!("scoped:{model}"),
                label,
                used_percent: percent,
                resets_at: parse_time(&limit["resets_at"]),
                duration_mins: Some(10080),
                primary: false,
            });
        }
    }

    let extra = &json["extra_usage"];
    if extra["is_enabled"].as_bool() == Some(true)
        && let Some(used) = extra["utilization"].as_f64()
    {
        windows.push(Window {
            key: "extra_usage".into(),
            label: "Extra".into(),
            used_percent: used,
            resets_at: None,
            duration_mins: None,
            primary: false,
        });
    }

    if windows.is_empty() {
        return Err(FetchError::Failed("no usage data in the response".into()));
    }
    Ok(Usage {
        windows,
        plan,
        source_note: None,
        recorded_at: Some(crate::usage::now_secs()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name);
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn parses_real_response() {
        let usage = parse(&fixture("claude_usage.json"), Some("team".into())).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "7d"]);
        assert_eq!(usage.windows[0].used_percent, 26.0);
        assert_eq!(
            usage.windows[0].resets_at,
            Some("2026-12-21T10:20:00Z".parse::<jiff::Timestamp>().unwrap().as_second())
        );
        assert!(usage.windows.iter().all(|w| w.primary));
        assert_eq!(usage.plan.as_deref(), Some("team"));
    }

    #[test]
    fn parses_per_model_and_extra() {
        let usage = parse(&fixture("claude_usage_scoped.json"), None).unwrap();
        let labels: Vec<_> = usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["5h", "7d", "Opus 7d", "Sonnet 4.5 7d", "Extra"]);
        assert!(!usage.windows[2].primary);
        assert_eq!(usage.windows[3].used_percent, 41.5);
    }

    #[test]
    fn empty_response_is_an_error() {
        let json = serde_json::json!({ "five_hour": null, "seven_day": null });
        assert!(matches!(parse(&json, None), Err(FetchError::Failed(_))));
    }

    #[test]
    fn missing_default_credentials_means_absent() {
        let path = Path::new("/nonexistent/.credentials.json");
        assert!(matches!(read_credentials(path, false), Err(FetchError::Absent)));
        assert!(matches!(read_credentials(path, true), Err(FetchError::Failed(_))));
    }
}

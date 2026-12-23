//! Claude plan usage from Anthropic's OAuth usage endpoint.
//!
//! The endpoint is undocumented, so parsing is lenient. The OAuth token comes
//! from Claude Code's credentials file and is never refreshed here: refreshing
//! rotates the refresh token and could sign Claude Code out.
//!
//! When the token is expired or rejected, the server runs Claude Code's own
//! `/usage` command (`claude -p "/usage"`). It's a local command that makes
//! no model call and uses no tokens, but it goes through Claude Code's
//! signed-in client, which renews the token and saves it. The server then
//! retries with the new token.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::settings::ClaudeSettings;
use crate::tools::Tool;
use crate::usage::{FetchError, Fetched, Usage, Window};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA: &str = "oauth-2025-04-20";
/// Used when `claude --version` fails. Requests without a Claude Code user
/// agent land in a low-limit bucket and hit 429s.
const FALLBACK_CLI_VERSION: &str = "2.1.352";
const TOKEN_EXPIRED: &str = "token expired, run claude to renew it";
const RENEW_TIMEOUT: Duration = Duration::from_secs(60);

/// The credentials file: the `credentials_path` setting, or
/// `.credentials.json` in Claude's config directory (`CLAUDE_CONFIG_DIR`).
pub fn credentials_path(settings: &ClaudeSettings, tool: &Tool) -> PathBuf {
    if settings.credentials_path.is_empty() {
        tool.dir.join(".credentials.json")
    } else {
        crate::paths::expand_home(&settings.credentials_path)
    }
}

/// Version string for the User-Agent, from `claude --version`.
pub fn cli_version(binary: &str) -> String {
    crate::http::cli_version(binary).unwrap_or_else(|| FALLBACK_CLI_VERSION.to_owned())
}

struct Credentials {
    access_token: String,
    expires_at_ms: Option<i64>,
    subscription_type: Option<String>,
}

impl Credentials {
    fn expired(&self) -> bool {
        let now_ms = jiff::Timestamp::now().as_millisecond();
        self.expires_at_ms.is_some_and(|exp| exp <= now_ms)
    }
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
    // No subscription sign-in: an API key, Bedrock, or Vertex setup, or a
    // file holding only MCP sign-ins. There are no plan limits to show.
    let Some(access_token) = oauth["accessToken"].as_str().filter(|t| !t.is_empty()) else {
        return Err(if custom_path {
            FetchError::Failed(format!("no Claude sign-in in {}", path.display()))
        } else {
            FetchError::Absent
        });
    };
    let access_token = access_token.to_owned();
    Ok(Credentials {
        access_token,
        expires_at_ms: oauth["expiresAt"].as_i64(),
        subscription_type: oauth["subscriptionType"].as_str().map(str::to_owned),
    })
}

enum RequestError {
    /// HTTP 401 or 403: the token was rejected.
    Rejected,
    Other(FetchError),
}

fn request_usage(creds: &Credentials, cli_version: &str) -> Result<Usage, RequestError> {
    let other = |msg: String| RequestError::Other(FetchError::Failed(msg));
    let started = Instant::now();
    let mut response = crate::http::agent()
        .get(USAGE_URL)
        .header("Authorization", &format!("Bearer {}", creds.access_token))
        .header("anthropic-beta", OAUTH_BETA)
        .header("User-Agent", &format!("claude-code/{cli_version}"))
        .header("Content-Type", "application/json")
        .call()
        .map_err(|err| other(format!("network error: {err}")))?;
    let status = response.status().as_u16();
    crate::logging::debug(&format!(
        "Claude: GET {USAGE_URL} -> HTTP {status} in {} ms",
        started.elapsed().as_millis()
    ));

    match status {
        200..=299 => {}
        401 | 403 => return Err(RequestError::Rejected),
        429 => return Err(RequestError::Other(crate::http::rate_limited(&response))),
        status => return Err(other(format!("usage API returned HTTP {status}"))),
    }

    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| other(format!("can't read response: {err}")))?;
    let json: Value = serde_json::from_str(&body).map_err(|err| {
        crate::logging::save_unparsed_response("Claude", &body, &err.to_string());
        other(format!("invalid usage response: {err}"))
    })?;
    parse(&json, creds.subscription_type.clone()).map_err(|err| {
        if let FetchError::Failed(reason) = &err {
            crate::logging::save_unparsed_response("Claude", &body, reason);
        }
        RequestError::Other(err)
    })
}

/// Fetches Claude usage. `renew_allowed` is false while a renewal ran
/// recently, so a sign-in that can't be renewed doesn't run `claude` every
/// refresh.
pub fn fetch(settings: &ClaudeSettings, tool: &Tool, cli_version: &str, renew_allowed: bool) -> Fetched {
    let path = credentials_path(settings, tool);
    let custom_path = !settings.credentials_path.is_empty();
    let done = |result| Fetched { result, started_helper: false };

    let creds = match read_credentials(&path, custom_path) {
        Ok(creds) => creds,
        Err(err) => return done(Err(err)),
    };
    if !creds.expired() {
        match request_usage(&creds, cli_version) {
            Ok(usage) => return done(Ok(usage)),
            Err(RequestError::Other(err)) => return done(Err(err)),
            Err(RequestError::Rejected) => {}
        }
    }

    // The token is expired or was rejected.
    if !renew_allowed {
        return done(Err(FetchError::Failed(TOKEN_EXPIRED.into())));
    }
    let result = match renew(tool) {
        Err(err) => {
            crate::logging::warn(&format!("Claude token renewal failed: {err}"));
            Err(FetchError::Failed(TOKEN_EXPIRED.into()))
        }
        Ok(()) => match read_credentials(&path, custom_path) {
            Ok(renewed) if renewed.access_token != creds.access_token && !renewed.expired() => {
                crate::logging::info("Claude token renewed by running claude /usage");
                match request_usage(&renewed, cli_version) {
                    Ok(usage) => Ok(usage),
                    Err(RequestError::Rejected) => Err(FetchError::Failed(TOKEN_EXPIRED.into())),
                    Err(RequestError::Other(err)) => Err(err),
                }
            }
            Ok(_) => {
                crate::logging::warn("claude /usage ran but the Claude token didn't change; the sign-in may have ended (run claude auth login)");
                Err(FetchError::Failed(TOKEN_EXPIRED.into()))
            }
            Err(err) => Err(err),
        },
    };
    Fetched { result, started_helper: true }
}

/// Runs `claude -p "/usage"` so Claude Code renews its token. The flags keep
/// the run small: no MCP servers and no saved session.
fn renew(tool: &Tool) -> Result<(), String> {
    run_with_timeout(
        tool.command()
            .args(["-p", "/usage", "--no-session-persistence", "--strict-mcp-config"])
            .current_dir({
                let dir = crate::cache::Cache::default_dir();
                let _ = std::fs::create_dir_all(&dir);
                dir
            }),
        RENEW_TIMEOUT,
    )
}

/// Runs `command` to completion, killing it after `timeout`. Errors include
/// the start of its stderr.
fn run_with_timeout(command: &mut Command, timeout: Duration) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("can't start {program}: {err}"))?;

    // Drain stderr on a thread so a chatty child can't block on a full pipe.
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
            text
        })
    });
    let stderr_text = |handle: Option<std::thread::JoinHandle<String>>| {
        let text = handle.and_then(|h| h.join().ok()).unwrap_or_default();
        text.trim().chars().take(300).collect::<String>()
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(format!("{program} exited with {status}: {}", stderr_text(stderr)));
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} timed out after {}s", timeout.as_secs_f32()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(err) => return Err(err.to_string()),
        }
    }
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

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plan-usage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn helper_runs_report_failures() {
        let dir = temp_dir("helper");
        let short = Duration::from_millis(300);
        let ok = script(&dir, "ok", "exit 0");
        assert!(run_with_timeout(&mut Command::new(&ok), short).is_ok());

        let fails = script(&dir, "fails", "echo 'not signed in' >&2; exit 3");
        let err = run_with_timeout(&mut Command::new(&fails), short).unwrap_err();
        assert!(err.contains("exit status: 3") && err.contains("not signed in"), "{err}");

        let hangs = script(&dir, "hangs", "sleep 5");
        let err = run_with_timeout(&mut Command::new(&hangs), short).unwrap_err();
        assert!(err.contains("timed out"), "{err}");

        let err = run_with_timeout(&mut Command::new(dir.join("missing")), short).unwrap_err();
        assert!(err.contains("can't start"), "{err}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn expired_token_renewal_is_limited_and_checked() {
        let dir = temp_dir("renew");
        let creds = dir.join("credentials.json");
        std::fs::write(&creds, r#"{"claudeAiOauth":{"accessToken":"old","expiresAt":1000}}"#).unwrap();
        // A `claude` that exits cleanly without renewing anything.
        let fake = script(&dir, "claude", "exit 0");
        let settings = ClaudeSettings {
            enabled: true,
            credentials_path: creds.display().to_string(),
            binary: fake.display().to_string(),
        };
        let tool = crate::tools::claude(&settings);
        assert_eq!(tool.binary, fake.display().to_string());

        // Renewal not allowed: report the expired token without running claude.
        let fetched = fetch(&settings, &tool, "0", false);
        assert!(!fetched.started_helper);
        assert!(matches!(fetched.result, Err(FetchError::Failed(m)) if m == TOKEN_EXPIRED));

        // Renewal allowed but the token didn't change: still expired, no request made.
        let fetched = fetch(&settings, &tool, "0", true);
        assert!(fetched.started_helper);
        assert!(matches!(fetched.result, Err(FetchError::Failed(m)) if m == TOKEN_EXPIRED));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_default_credentials_means_absent() {
        let path = Path::new("/nonexistent/.credentials.json");
        assert!(matches!(read_credentials(path, false), Err(FetchError::Absent)));
        assert!(matches!(read_credentials(path, true), Err(FetchError::Failed(_))));
    }

    #[test]
    fn credentials_without_a_sign_in_mean_absent() {
        let dir = std::env::temp_dir().join(format!("plan-usage-claude-nooauth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".credentials.json");
        std::fs::write(&path, r#"{"mcpOAuth":{"server":{"accessToken":"x"}}}"#).unwrap();
        assert!(matches!(read_credentials(&path, false), Err(FetchError::Absent)));
        assert!(matches!(read_credentials(&path, true), Err(FetchError::Failed(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

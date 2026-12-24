//! Claude plan usage from Anthropic's OAuth usage endpoint.
//!
//! The endpoint is undocumented, so parsing is lenient. The OAuth token comes
//! from Claude Code's credentials: the macOS Keychain, or a file elsewhere.
//! It's never refreshed here: refreshing rotates the refresh token and could
//! sign Claude Code out.
//!
//! When the token is expired or rejected, the server runs Claude Code's own
//! `/usage` command (`claude -p "/usage"`). It's a local command that makes
//! no model call and uses no tokens, but it goes through Claude Code's
//! signed-in client, which renews the token and saves it. The server then
//! retries with the new token.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::{FetchContext, Location, UsageProvider};
use crate::settings::{ClaudeSettings, ProviderSettings, Settings};
use crate::tools::Tool;
use crate::usage::{FetchError, Fetched, Usage, Window};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA: &str = "oauth-2025-04-20";
/// Used when `claude --version` fails. Requests without a Claude Code user
/// agent land in a low-limit bucket and hit 429s.
const FALLBACK_CLI_VERSION: &str = "2.1.352";
const TOKEN_EXPIRED: &str = "token expired, run claude to renew it";
const RENEW_TIMEOUT: Duration = Duration::from_secs(60);

/// Claude Pro and Max plans, through Claude Code's sign-in.
pub struct Claude;

impl UsageProvider for Claude {
    fn id(&self) -> &'static str {
        "claude"
    }

    fn name(&self) -> &'static str {
        "Claude"
    }

    fn sign_in_name(&self) -> &'static str {
        "Claude Code"
    }

    fn label(&self) -> &'static str {
        "C"
    }

    fn common<'a>(&self, settings: &'a Settings) -> &'a ProviderSettings {
        &settings.claude.common
    }

    fn locate(&self, settings: &Settings) -> Location {
        let tool = crate::tools::claude(&settings.claude);
        Location {
            description: tool.description.clone(),
            source: credential_source(&settings.claude, &tool).describe(),
            tool: Some(tool),
        }
    }

    fn fetch(&self, settings: &Settings, location: &Location, ctx: &mut FetchContext) -> Fetched {
        let Some(tool) = &location.tool else {
            return Fetched { result: Err(FetchError::Absent), started_helper: false };
        };
        let version = ctx.cli_version(&tool.binary, cli_version);
        fetch(&settings.claude, tool, &version, ctx.helper_allowed && settings.claude.renew)
    }

    fn helper_note(&self) -> &'static str {
        "after running claude /usage"
    }
}

const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// Where Claude Code keeps its token.
#[derive(Debug, Clone, PartialEq)]
pub enum CredentialSource {
    /// `.credentials.json` in Claude's config directory, or the file set in
    /// `credentials_path` (`custom`).
    File { path: PathBuf, custom: bool },
    /// The macOS Keychain, trying each service name in order, then the file.
    Keychain { services: Vec<String>, file: PathBuf },
}

impl CredentialSource {
    /// Identifies the source in the shared cache and the log.
    pub fn describe(&self) -> String {
        match self {
            CredentialSource::File { path, .. } => path.display().to_string(),
            CredentialSource::Keychain { services, file } => {
                format!("Keychain {}, then {}", services.join(" or "), file.display())
            }
        }
    }
}

/// The `credentials_path` setting, or else Claude Code's own store: the
/// Keychain on macOS and `.credentials.json` in its config directory
/// elsewhere. With `CLAUDE_CONFIG_DIR` set, recent Claude Code versions name
/// the Keychain item after a hash of that directory, and older ones use the
/// plain name.
fn credential_source(settings: &ClaudeSettings, tool: &Tool) -> CredentialSource {
    if !settings.credentials_path.is_empty() {
        return CredentialSource::File {
            path: crate::paths::expand_home(&settings.credentials_path),
            custom: true,
        };
    }
    let file = tool.dir.join(".credentials.json");
    if !cfg!(target_os = "macos") {
        return CredentialSource::File { path: file, custom: false };
    }
    let mut services = Vec::new();
    if let Some((_, dir)) = &tool.dir_env {
        let hash = crate::keyring::sha256_prefix(&dir.to_string_lossy(), 8);
        services.push(format!("{KEYCHAIN_SERVICE}-{hash}"));
    }
    services.push(KEYCHAIN_SERVICE.to_owned());
    CredentialSource::Keychain { services, file }
}

/// Version string for the User-Agent, from `claude --version`.
fn cli_version(binary: &str) -> String {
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

fn read_credentials(source: &CredentialSource) -> Result<Credentials, FetchError> {
    match source {
        CredentialSource::File { path, custom } => read_file(path, *custom),
        CredentialSource::Keychain { services, file } => match read_keychain(services)? {
            Some(text) => parse_credentials(&text, "the Keychain", false),
            None => read_file(file, false),
        },
    }
}

fn read_file(path: &Path, custom: bool) -> Result<Credentials, FetchError> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse_credentials(&text, &path.display().to_string(), custom),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !custom => Err(FetchError::Absent),
        Err(err) => Err(FetchError::Failed(format!("can't read {}: {err}", path.display()))),
    }
}

/// The first Keychain item found among `services`.
#[cfg(target_os = "macos")]
fn read_keychain(services: &[String]) -> Result<Option<String>, FetchError> {
    use crate::keyring::Lookup;
    for service in services {
        match crate::keyring::find_generic_password(service) {
            Lookup::Found(secret) => {
                crate::logging::debug(&format!("Claude: token from Keychain item {service}"));
                return Ok(Some(String::from_utf8_lossy(&secret).into_owned()));
            }
            Lookup::NotFound => {}
            Lookup::Locked => return Err(FetchError::Failed("the Keychain is locked".into())),
            Lookup::Failed(msg) => return Err(FetchError::Failed(msg)),
        }
    }
    Ok(None)
}

#[cfg(not(target_os = "macos"))]
fn read_keychain(_services: &[String]) -> Result<Option<String>, FetchError> {
    Ok(None)
}

/// Parses Claude Code's credentials JSON. `origin` names where it came from,
/// for errors.
fn parse_credentials(text: &str, origin: &str, custom: bool) -> Result<Credentials, FetchError> {
    let json: Value = serde_json::from_str(text)
        .map_err(|err| FetchError::Failed(format!("invalid credentials in {origin}: {err}")))?;
    let oauth = &json["claudeAiOauth"];
    // No subscription sign-in: an API key, Bedrock, or Vertex setup, or
    // credentials holding only MCP sign-ins. There are no plan limits to show.
    let Some(access_token) = oauth["accessToken"].as_str().filter(|t| !t.is_empty()) else {
        return Err(if custom {
            FetchError::Failed(format!("no Claude sign-in in {origin}"))
        } else {
            FetchError::Absent
        });
    };
    Ok(Credentials {
        access_token: access_token.to_owned(),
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

/// Fetches Claude usage. `renew_allowed` is false when the `renew` setting
/// is off, or while a renewal ran recently, so a sign-in that can't be
/// renewed doesn't run `claude` every refresh.
fn fetch(settings: &ClaudeSettings, tool: &Tool, cli_version: &str, renew_allowed: bool) -> Fetched {
    let source = credential_source(settings, tool);
    let done = |result| Fetched { result, started_helper: false };

    let creds = match read_credentials(&source) {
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
        Ok(()) => match read_credentials(&source) {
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
    crate::process::run(
        tool.command()
            .args(["-p", "/usage", "--no-session-persistence", "--strict-mcp-config"])
            .current_dir({
                let dir = crate::cache::Cache::default_dir();
                let _ = std::fs::create_dir_all(&dir);
                dir
            }),
        RENEW_TIMEOUT,
    )
    .map(drop)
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

    /// A fake CLI that exits with `code`: a shell script, or a batch file on
    /// Windows.
    fn fake_cli(dir: &Path, name: &str, code: i32) -> PathBuf {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\nexit {code}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
        #[cfg(windows)]
        {
            let path = dir.join(format!("{name}.cmd"));
            std::fs::write(&path, format!("@exit /b {code}\r\n")).unwrap();
            path
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plan-usage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn expired_token_renewal_is_limited_and_checked() {
        let dir = temp_dir("renew");
        let creds = dir.join("credentials.json");
        std::fs::write(&creds, r#"{"claudeAiOauth":{"accessToken":"old","expiresAt":1000}}"#).unwrap();
        // A `claude` that exits cleanly without renewing anything.
        let fake = fake_cli(&dir, "claude", 0);
        let settings = ClaudeSettings {
            credentials_path: creds.display().to_string(),
            binary: fake.display().to_string(),
            ..ClaudeSettings::default()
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
    fn credential_sources() {
        let mut tool = crate::tools::Tool {
            binary: "claude".into(),
            dir: PathBuf::from("/home/u/.claude"),
            dir_env: None,
            description: String::new(),
        };
        let settings = ClaudeSettings::default();
        let file = PathBuf::from("/home/u/.claude/.credentials.json");
        if cfg!(target_os = "macos") {
            assert_eq!(
                credential_source(&settings, &tool),
                CredentialSource::Keychain { services: vec![KEYCHAIN_SERVICE.into()], file: file.clone() }
            );
            tool.dir_env = Some(("CLAUDE_CONFIG_DIR", PathBuf::from("/home/u/.claude-work")));
            let CredentialSource::Keychain { services, .. } = credential_source(&settings, &tool) else {
                panic!("expected the Keychain");
            };
            let hash = crate::keyring::sha256_prefix("/home/u/.claude-work", 8);
            assert_eq!(services, [format!("{KEYCHAIN_SERVICE}-{hash}"), KEYCHAIN_SERVICE.to_owned()]);
        } else {
            assert_eq!(credential_source(&settings, &tool), CredentialSource::File { path: file, custom: false });
        }
        let custom = ClaudeSettings { credentials_path: "/x/creds.json".into(), ..settings };
        assert_eq!(
            credential_source(&custom, &tool),
            CredentialSource::File { path: PathBuf::from("/x/creds.json"), custom: true }
        );
    }

    #[test]
    fn missing_default_credentials_means_absent() {
        let path = Path::new("/nonexistent/.credentials.json");
        assert!(matches!(read_file(path, false), Err(FetchError::Absent)));
        assert!(matches!(read_file(path, true), Err(FetchError::Failed(_))));
    }

    #[test]
    fn credentials_without_a_sign_in_mean_absent() {
        let dir = std::env::temp_dir().join(format!("plan-usage-claude-nooauth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(".credentials.json");
        std::fs::write(&path, r#"{"mcpOAuth":{"server":{"accessToken":"x"}}}"#).unwrap();
        assert!(matches!(read_file(&path, false), Err(FetchError::Absent)));
        assert!(matches!(read_file(&path, true), Err(FetchError::Failed(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

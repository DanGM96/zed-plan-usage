//! Codex rate limits.
//!
//! Three sources, tried in order:
//!
//! 1. ChatGPT's usage endpoint (`/wham/usage`), the same request Codex makes,
//!    using the token Codex stores in `auth.json`, or in the keyring when
//!    Codex is set up that way. It's a single small HTTP request.
//! 2. The Codex app-server, when that token is missing, expired, or
//!    rejected. Codex renews the token itself and saves it, so the next direct
//!    request works again. The server never renews the token on its own:
//!    rotating the refresh token outside Codex could sign Codex out. Starting
//!    the app-server is a full Codex startup, so it runs at most once per
//!    `HELPER_MIN_INTERVAL_SECS`.
//! 3. The newest `rate_limits` record in the session logs, which Codex writes
//!    at the end of every turn on this machine.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use super::{FetchContext, Location, UsageProvider};
use crate::settings::{CodexSettings, ProviderSettings, Settings};
use crate::tools::Tool;
use crate::usage::{FetchError, Fetched, Usage, Window, duration_label, now_secs};

const APP_SERVER_TIMEOUT: Duration = Duration::from_secs(15);
const TAIL_READ_BYTES: u64 = 256 * 1024;
const DEFAULT_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api";
/// Used when `codex --version` fails.
const FALLBACK_CLI_VERSION: &str = "0.179.0";

/// ChatGPT plans, through the Codex CLI's sign-in or Zed's own.
pub struct Codex;

impl UsageProvider for Codex {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn name(&self) -> &'static str {
        "Codex"
    }

    fn label(&self) -> &'static str {
        "X"
    }

    fn common<'a>(&self, settings: &'a Settings) -> &'a ProviderSettings {
        &settings.codex.common
    }

    fn locate(&self, settings: &Settings) -> Location {
        let tool = crate::tools::codex(&settings.codex);
        Location {
            description: tool.description.clone(),
            source: format!("{}|{}", tool.dir.display(), sessions_dir(&settings.codex, &tool).display()),
            tool: Some(tool),
        }
    }

    fn fetch(&self, settings: &Settings, location: &Location, ctx: &mut FetchContext) -> Fetched {
        let Some(tool) = &location.tool else {
            return Fetched { result: Err(FetchError::Absent), started_helper: false };
        };
        let version = ctx.cli_version(&tool.binary, cli_version);
        let app_server_allowed = ctx.helper_allowed && settings.codex.use_app_server;
        fetch(&settings.codex, tool, &version, ctx.previous, ctx.was_absent, app_server_allowed)
    }

    fn helper_note(&self) -> &'static str {
        "via codex app-server"
    }
}

/// Session logs: the `sessions_path` setting, or `sessions` in Codex's home
/// (`CODEX_HOME`).
fn sessions_dir(settings: &CodexSettings, tool: &Tool) -> PathBuf {
    if !settings.sessions_path.is_empty() {
        return crate::paths::expand_home(&settings.sessions_path);
    }
    tool.dir.join("sessions")
}

/// Version string for the User-Agent, from `codex --version`.
fn cli_version(binary: &str) -> String {
    crate::http::cli_version(binary).unwrap_or_else(|| FALLBACK_CLI_VERSION.to_owned())
}

/// Fetches Codex usage. `current` is the last reading, used to decide whether
/// a log record is newer. `was_absent` is true when the last fetches found
/// Codex isn't in use. `app_server_allowed` is false when
/// `use_app_server` is off or the app-server ran recently.
fn fetch(
    settings: &CodexSettings,
    tool: &Tool,
    cli_version: &str,
    current: Option<&Usage>,
    was_absent: bool,
    app_server_allowed: bool,
) -> Fetched {
    let done = |result| Fetched { result, started_helper: false };

    // A custom sessions path means "read these logs", not the live account.
    if !settings.sessions_path.is_empty() {
        return done(from_logs(&sessions_dir(settings, tool), true));
    }

    let home = &tool.dir;
    let direct_err = match from_usage_endpoint(home, cli_version) {
        Ok(usage) => return done(Ok(usage)),
        Err(DirectError::Fetch(err @ (FetchError::Absent | FetchError::RateLimited { .. }))) => {
            return done(Err(err));
        }
        Err(err) => err,
    };

    // The CLI's token is missing or unusable: try Zed's own ChatGPT sign-in
    // before starting the CLI.
    let mut zed_problem = None;
    if matches!(direct_err, DirectError::Auth { .. }) && settings.use_zed_sign_in {
        match from_zed_sign_in(cli_version) {
            Ok(usage) => {
                crate::logging::debug("Codex: used the token from Zed's ChatGPT sign-in");
                return done(Ok(usage));
            }
            Err(ZedSignIn::NotSignedIn) => crate::logging::debug("Codex: no ChatGPT sign-in from Zed in the keyring"),
            Err(ZedSignIn::Fetch(err @ FetchError::RateLimited { .. })) => return done(Err(err)),
            Err(ZedSignIn::Fetch(err)) => zed_problem = Some(format!("with Zed's ChatGPT sign-in: {err:?}")),
            Err(ZedSignIn::Unusable(msg)) => zed_problem = Some(msg),
        }
        if let Some(problem) = &zed_problem {
            crate::logging::debug(&format!("Codex: {problem}"));
        }
    }
    let fetched = fetch_with_cli(settings, tool, current, was_absent, app_server_allowed, direct_err);
    // Without the CLI, a Zed sign-in that can't be used right now is an
    // error to show, not "Codex not in use".
    match (fetched.result, zed_problem) {
        (Err(FetchError::Absent), Some(problem)) => Fetched {
            result: Err(FetchError::Failed(problem)),
            started_helper: fetched.started_helper,
        },
        (result, _) => Fetched { result, started_helper: fetched.started_helper },
    }
}

/// The CLI fallbacks: `codex app-server` to renew the token, then the
/// session logs.
fn fetch_with_cli(
    settings: &CodexSettings,
    tool: &Tool,
    current: Option<&Usage>,
    was_absent: bool,
    app_server_allowed: bool,
    direct_err: DirectError,
) -> Fetched {
    let done = |result| Fetched { result, started_helper: false };

    if let DirectError::Auth { message, renew } = direct_err {
        if !app_server_allowed {
            // The app-server found no ChatGPT sign-in. Logs from an earlier
            // one would only bring back old numbers, so wait for a new token
            // or the next app-server run.
            if was_absent && settings.use_app_server {
                crate::logging::debug(&format!("Codex: {message}; still not in use"));
                return done(Err(FetchError::Absent));
            }
            crate::logging::debug(&format!("Codex: {message}; app-server not allowed (ran recently, or use_app_server is off), trying the session logs"));
            // No token at all and no logs means Codex isn't in use, so hide it
            // rather than show an error that nothing will clear.
            if !renew && matches!(from_logs(&sessions_dir(settings, tool), false), Err(FetchError::Absent)) {
                return done(Err(FetchError::Absent));
            }
            return done(fall_back_to_logs(settings, tool, current, message));
        }
        crate::logging::info(&format!(
            "Codex: {message}; starting codex app-server{}",
            if renew { " to renew the token" } else { "" }
        ));
        let started = Instant::now();
        let app_server = from_app_server(tool, renew);
        crate::logging::debug(&format!("Codex: app-server finished in {} ms", started.elapsed().as_millis()));
        let result = match app_server {
            Ok(usage) => Ok(usage),
            Err(AppServerFetchError::Absent) => Err(FetchError::Absent),
            Err(AppServerFetchError::NotInstalled) => {
                // No CLI to renew the token with: the logs are all that's left.
                match from_logs(&sessions_dir(settings, tool), false) {
                    Ok(usage) => Ok(usage),
                    Err(FetchError::Absent) => Err(FetchError::Absent),
                    Err(_) => Err(FetchError::Failed(message)),
                }
            }
            Err(AppServerFetchError::Failed(msg)) => fall_back_to_logs(settings, tool, current, msg),
        };
        return Fetched { result, started_helper: true };
    }

    let DirectError::Fetch(err) = direct_err else { unreachable!() };
    let message = match err {
        FetchError::Failed(message) => message,
        _ => "usage request failed".into(),
    };
    done(fall_back_to_logs(settings, tool, current, message))
}

/// Uses the newest log record if it's newer than `current`. Otherwise returns
/// `error`, so the cache keeps the current reading and marks it stale.
fn fall_back_to_logs(
    settings: &CodexSettings,
    tool: &Tool,
    current: Option<&Usage>,
    error: String,
) -> Result<Usage, FetchError> {
    match from_logs(&sessions_dir(settings, tool), false) {
        Ok(logged) if current.is_none_or(|c| logged.recorded_at > c.recorded_at) => {
            crate::logging::debug(&format!("Codex: {error}; using a newer session log record"));
            Ok(logged)
        }
        Ok(_) => {
            crate::logging::debug(&format!("Codex: {error}; no session log record newer than the last reading"));
            Err(FetchError::Failed(error))
        }
        Err(err) => {
            crate::logging::debug(&format!("Codex: {error}; session logs unusable: {err:?}"));
            Err(FetchError::Failed(error))
        }
    }
}

enum DirectError {
    /// The token is missing, expired, or rejected. The app-server can fix
    /// this; `renew` asks it to renew the token first.
    Auth { message: String, renew: bool },
    /// Anything else: not signed in with ChatGPT, HTTP 429, network errors.
    Fetch(FetchError),
}

struct CodexAuth {
    access_token: String,
    account_id: Option<String>,
}

fn auth_err(message: &str) -> DirectError {
    DirectError::Auth { message: message.into(), renew: false }
}

/// Codex's credentials: `auth.json`, or the system keyring when Codex is set
/// to keep them there.
fn read_auth(home: &Path) -> Result<CodexAuth, DirectError> {
    let json = match read_auth_file(home)? {
        Some(json) => json,
        None => {
            let store = read_config(home).and_then(|config| top_level_value(&config, "cli_auth_credentials_store"));
            match store.as_deref() {
                // `auto` uses the keyring when there is one, else auth.json.
                Some("keyring" | "auto") => read_keyring_auth(home)?,
                _ => return Err(auth_err("no Codex auth.json")),
            }
        }
    };
    parse_auth(&json)
}

fn read_auth_file(home: &Path) -> Result<Option<Value>, DirectError> {
    let path = home.join("auth.json");
    // Codex rewrites this file when it renews the token; retry a torn read.
    for attempt in 0..3 {
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(value) => return Ok(Some(value)),
                Err(_) if attempt < 2 => thread::sleep(Duration::from_millis(100)),
                Err(_) => return Err(auth_err("can't parse Codex auth.json")),
            },
            Err(_) => return Ok(None),
        }
    }
    Ok(None)
}

fn parse_auth(json: &Value) -> Result<CodexAuth, DirectError> {
    let tokens = &json["tokens"];
    let access_token = tokens["access_token"].as_str().filter(|t| !t.is_empty());
    if json["auth_mode"].as_str() == Some("apikey")
        || (access_token.is_none() && json["OPENAI_API_KEY"].is_string())
    {
        // API-key sign-in: there are no plan limits to show.
        return Err(DirectError::Fetch(FetchError::Absent));
    }
    Ok(CodexAuth {
        access_token: access_token.ok_or_else(|| auth_err("no ChatGPT token in Codex's credentials"))?.to_owned(),
        account_id: tokens["account_id"].as_str().map(str::to_owned),
    })
}

#[cfg(all(unix, not(target_vendor = "apple")))]
const KEYRING_SERVICE: &str = "Codex Auth";

/// The keyring account Codex files its credentials under: `cli|` and the
/// first 16 hex digits of the SHA-256 of its canonical home path.
pub fn keyring_account(home: &Path) -> String {
    let canonical = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    format!("cli|{}", crate::keyring::sha256_prefix(&canonical.to_string_lossy(), 16))
}

/// Codex's credentials from the keyring, as the JSON it would write to
/// auth.json. With Codex's encrypted secrets storage (the default on
/// Windows, behind a feature flag elsewhere), nothing is found here and the
/// app-server reads them.
fn read_keyring_auth(home: &Path) -> Result<Value, DirectError> {
    use crate::keyring::Lookup;
    let secret = match keyring_lookup(&keyring_account(home)) {
        Lookup::Found(secret) => secret,
        Lookup::NotFound => return Err(auth_err("no Codex token in auth.json or the keyring")),
        Lookup::Locked => return Err(auth_err("Codex's token is in a locked keyring")),
        Lookup::Failed(msg) => return Err(auth_err(&msg)),
    };
    serde_json::from_slice(&secret).map_err(|_| auth_err("can't parse Codex's credentials from the keyring"))
}

#[cfg(all(unix, not(target_vendor = "apple")))]
fn keyring_lookup(account: &str) -> crate::keyring::Lookup {
    crate::keyring::find(&[("service", KEYRING_SERVICE), ("username", account)], |_| true)
}

/// On macOS, Codex's Keychain item only lets Codex read it without a
/// prompt. On Windows, Codex encrypts its credentials into a file under its
/// home and keeps only that file's key in Credential Manager, whose entries
/// are too small for a ChatGPT token. Either way, the app-server reads them.
#[cfg(not(all(unix, not(target_vendor = "apple"))))]
fn keyring_lookup(_account: &str) -> crate::keyring::Lookup {
    crate::keyring::Lookup::Failed("Codex keeps its token where only Codex reads it; asking Codex".into())
}

fn read_config(home: &Path) -> Option<String> {
    std::fs::read_to_string(home.join("config.toml")).ok()
}

/// A string value set at the top level of Codex's `config.toml`.
fn top_level_value(config: &str, wanted: &str) -> Option<String> {
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break; // past the top-level keys
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() == wanted {
            let value = value.split('#').next().unwrap_or("").trim();
            return Some(value.trim_matches(|c| c == '"' || c == '\'').to_owned());
        }
    }
    None
}

/// The usage URL for a ChatGPT base URL, following Codex's path rules.
fn usage_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.contains("/backend-api") {
        format!("{base}/wham/usage")
    } else {
        format!("{base}/api/codex/usage")
    }
}

fn from_usage_endpoint(home: &Path, cli_version: &str) -> Result<Usage, DirectError> {
    let auth = read_auth(home)?;
    let base_url = read_config(home)
        .and_then(|config| top_level_value(&config, "chatgpt_base_url"))
        .unwrap_or_else(|| DEFAULT_CHATGPT_BASE_URL.to_owned());
    if !is_secure_url(&base_url) {
        return Err(DirectError::Fetch(FetchError::Failed(
            "chatgpt_base_url in Codex's config.toml must be a valid https:// URL".into(),
        )));
    }
    request_usage(&auth, &base_url, cli_version)
}

/// Whether a token may be sent to `url`: over HTTPS, or to a proxy on this
/// machine.
fn is_secure_url(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else { return false };
    let Some(host) = uri.host().filter(|host| !host.is_empty()) else { return false };
    match uri.scheme_str() {
        Some("https") => true,
        Some("http") => {
            host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

/// Uses the token from Zed's own ChatGPT sign-in, for people who sign in
/// through Zed instead of the Codex CLI. Returns the reason it couldn't. The
/// token always goes to ChatGPT itself: `chatgpt_base_url` is Codex's setting,
/// and Zed's token isn't Codex's to redirect.
fn from_zed_sign_in(cli_version: &str) -> Result<Usage, ZedSignIn> {
    let token = match super::zed_chatgpt::read_token() {
        Ok(token) => token,
        Err(super::zed_chatgpt::ReadError::NotSignedIn) => return Err(ZedSignIn::NotSignedIn),
        Err(super::zed_chatgpt::ReadError::Locked) => {
            return Err(ZedSignIn::Unusable("Zed's ChatGPT sign-in is in a locked keyring".into()));
        }
        Err(super::zed_chatgpt::ReadError::Failed(msg)) => return Err(ZedSignIn::Unusable(msg)),
    };
    if token.expired(jiff::Timestamp::now().as_millisecond()) {
        return Err(ZedSignIn::Unusable(
            "Zed's ChatGPT token expired; Zed renews it the next time it uses ChatGPT".into(),
        ));
    }
    let auth = CodexAuth {
        access_token: token.access_token,
        account_id: token.account_id,
    };
    match request_usage(&auth, DEFAULT_CHATGPT_BASE_URL, cli_version) {
        Ok(usage) => Ok(usage),
        Err(DirectError::Auth { .. }) => Err(ZedSignIn::Unusable("Zed's ChatGPT token was rejected".into())),
        Err(DirectError::Fetch(err)) => Err(ZedSignIn::Fetch(err)),
    }
}

enum ZedSignIn {
    NotSignedIn,
    /// Signed in, but the token can't be used now; the message says why.
    Unusable(String),
    /// The request itself failed (network, HTTP 429, format change).
    Fetch(FetchError),
}

fn request_usage(auth: &CodexAuth, base_url: &str, cli_version: &str) -> Result<Usage, DirectError> {
    let url = usage_url(base_url);

    let mut request = crate::http::agent()
        .get(&url)
        .header("Authorization", &format!("Bearer {}", auth.access_token))
        .header("User-Agent", &format!("codex_cli_rs/{cli_version}"))
        .header("Accept", "application/json");
    if let Some(account_id) = &auth.account_id {
        request = request.header("chatgpt-account-id", account_id);
    }
    let started = Instant::now();
    let mut response = request
        .call()
        .map_err(|err| DirectError::Fetch(FetchError::Failed(format!("network error: {err}"))))?;
    let status = response.status().as_u16();
    crate::logging::debug(&format!(
        "Codex: GET {url} -> HTTP {status} in {} ms",
        started.elapsed().as_millis()
    ));

    match status {
        200..=299 => {}
        401 | 403 => {
            return Err(DirectError::Auth {
                message: "Codex token expired or rejected".into(),
                renew: true,
            });
        }
        429 => return Err(DirectError::Fetch(crate::http::rate_limited(&response))),
        status => {
            return Err(DirectError::Fetch(FetchError::Failed(format!(
                "usage endpoint returned HTTP {status}"
            ))));
        }
    }
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| DirectError::Fetch(FetchError::Failed(format!("can't read response: {err}"))))?;
    let json: Value = serde_json::from_str(&body).map_err(|err| {
        crate::logging::save_unparsed_response("Codex", &body, &err.to_string());
        DirectError::Fetch(FetchError::Failed(format!("invalid usage response: {err}")))
    })?;
    parse_usage_endpoint(&json, now_secs()).map_err(|err| {
        if let FetchError::Failed(reason) = &err {
            crate::logging::save_unparsed_response("Codex", &body, reason);
        }
        DirectError::Fetch(err)
    })
}

fn endpoint_windows(rate_limit: &Value, bucket: &str, name_prefix: Option<&str>, primary: bool, now: i64) -> Vec<Window> {
    [("primary", "primary_window"), ("secondary", "secondary_window")]
        .iter()
        .filter_map(|(slot, field)| {
            let w = &rate_limit[*field];
            let used_percent = w["used_percent"].as_f64()?;
            let mins = w["limit_window_seconds"].as_i64().map(|secs| secs / 60);
            let label = window_label(slot, mins);
            Some(Window {
                key: format!("{bucket}:{slot}"),
                label: match name_prefix {
                    Some(name) => format!("{name} {label}"),
                    None => label,
                },
                used_percent,
                resets_at: w["reset_at"]
                    .as_i64()
                    .or_else(|| w["reset_after_seconds"].as_i64().map(|secs| now + secs)),
                duration_mins: mins,
                primary,
            })
        })
        .collect()
}

/// Parses a `/wham/usage` response. Window keys match the app-server's, so
/// alert history carries over between sources.
pub fn parse_usage_endpoint(json: &Value, now: i64) -> Result<Usage, FetchError> {
    let mut windows = endpoint_windows(&json["rate_limit"], "codex", None, true, now);
    if let Some(additional) = json["additional_rate_limits"].as_array() {
        for limit in additional {
            let id = limit["metered_feature"].as_str().unwrap_or("additional");
            let name = limit["limit_name"].as_str().unwrap_or(id);
            windows.extend(endpoint_windows(&limit["rate_limit"], id, Some(name), false, now));
        }
    }
    if windows.is_empty() {
        return Err(FetchError::Failed("no rate limits in the usage response".into()));
    }
    Ok(Usage {
        windows,
        plan: json["plan_type"].as_str().map(str::to_owned),
        source_note: None,
        recorded_at: Some(now),
    })
}

/// `codex app-server`, started in the cache directory so it doesn't pick up
/// anything from the open project.
fn app_server_command(tool: &Tool) -> Command {
    let mut command = tool.command();
    // A relative CODEX_HOME still means the directory this server reads.
    if let Some((var, dir)) = &tool.dir_env
        && let Ok(dir) = std::path::absolute(dir)
    {
        command.env(var, dir);
    }
    let cwd = crate::cache::Cache::default_dir();
    let _ = std::fs::create_dir_all(&cwd);
    command.arg("app-server").current_dir(cwd);
    command
}

fn from_app_server(tool: &Tool, renew_token: bool) -> Result<Usage, AppServerFetchError> {
    let mut child = match app_server_command(tool)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(AppServerFetchError::NotInstalled);
        }
        Err(err) => return Err(AppServerFetchError::Failed(format!("can't start codex: {err}"))),
    };
    // `talk_to_app_server` drops stdin, so the app-server sees EOF and exits
    // even when `kill` only reaches a wrapper, like the `cmd.exe` running an
    // npm `codex.cmd` shim on Windows.
    let result = talk_to_app_server(&mut child, renew_token);
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Errors from the app-server path. `Absent` means the account has no plan limits.
enum AppServerFetchError {
    NotInstalled,
    Absent,
    Failed(String),
}

fn talk_to_app_server(child: &mut Child, renew_token: bool) -> Result<Usage, AppServerFetchError> {
    let fail = |msg: &str| AppServerFetchError::Failed(format!("codex app-server: {msg}"));
    let mut stdin = child.stdin.take().ok_or_else(|| fail("no stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| fail("no stdout"))?;

    let (tx, rx) = mpsc::channel::<Value>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(message) = serde_json::from_str::<Value>(&line)
                && tx.send(message).is_err()
            {
                break;
            }
        }
    });
    let deadline = Instant::now() + APP_SERVER_TIMEOUT;

    let request = |stdin: &mut ChildStdin, id: i64, method: &str, params: Option<Value>| {
        let mut message = json!({ "method": method, "id": id });
        if let Some(params) = params {
            message["params"] = params;
        }
        send(stdin, &message).map_err(|err| fail(&err.to_string()))?;
        wait_for(&rx, id, deadline).ok_or_else(|| fail(&format!("no reply to {method}")))
    };

    let init = request(
        &mut stdin,
        1,
        "initialize",
        Some(json!({ "clientInfo": {
            "name": "zed_plan_usage",
            "title": "Zed Plan Usage",
            "version": env!("CARGO_PKG_VERSION"),
        }})),
    )?;
    if init["result"]["userAgent"].is_null() {
        return Err(fail("initialize failed"));
    }
    send(&mut stdin, &json!({ "method": "initialized" })).map_err(|err| fail(&err.to_string()))?;

    // `refreshToken: true` makes Codex renew its token through its normal
    // flow and save it, so the direct request works again.
    let account = request(&mut stdin, 2, "account/read", Some(json!({ "refreshToken": renew_token })))?;
    if account["result"]["account"]["type"].as_str() != Some("chatgpt") {
        return Err(AppServerFetchError::Absent);
    }

    let limits = request(&mut stdin, 3, "account/rateLimits/read", None)?;
    if let Some(message) = limits["error"]["message"].as_str() {
        return Err(fail(message));
    }
    parse_app_server(&limits["result"]).map_err(|err| match err {
        FetchError::Failed(msg) => AppServerFetchError::Failed(msg),
        _ => fail("unexpected reply"),
    })
}

fn send(stdin: &mut ChildStdin, message: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stdin.write_all(&line)?;
    stdin.flush()
}

fn wait_for(rx: &mpsc::Receiver<Value>, id: i64, deadline: Instant) -> Option<Value> {
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let message = rx.recv_timeout(remaining).ok()?;
        if message["id"].as_i64() == Some(id) {
            return Some(message);
        }
    }
}

/// Window label: from the reported length, or the usual length for the slot.
fn window_label(slot: &str, mins: Option<i64>) -> String {
    match (mins, slot) {
        (Some(mins), _) => duration_label(mins),
        (None, "primary") => "5h".into(),
        (None, _) => "7d".into(),
    }
}

fn app_server_windows(snapshot: &Value, bucket: &str, name_prefix: Option<&str>, primary: bool) -> Vec<Window> {
    ["primary", "secondary"]
        .iter()
        .filter_map(|slot| {
            let w = &snapshot[*slot];
            let used_percent = w["usedPercent"].as_f64()?;
            let mins = w["windowDurationMins"].as_i64();
            let label = window_label(slot, mins);
            Some(Window {
                key: format!("{bucket}:{slot}"),
                label: match name_prefix {
                    Some(name) => format!("{name} {label}"),
                    None => label,
                },
                used_percent,
                resets_at: w["resetsAt"].as_i64(),
                duration_mins: mins,
                primary,
            })
        })
        .collect()
}

pub fn parse_app_server(result: &Value) -> Result<Usage, FetchError> {
    let by_id = &result["rateLimitsByLimitId"];
    let main = if by_id["codex"].is_object() {
        &by_id["codex"]
    } else {
        &result["rateLimits"]
    };
    let mut windows = app_server_windows(main, "codex", None, true);

    if let Some(buckets) = by_id.as_object() {
        for (id, snapshot) in buckets.iter().filter(|(id, _)| id.as_str() != "codex") {
            let name = snapshot["limitName"].as_str().unwrap_or(id);
            windows.extend(app_server_windows(snapshot, id, Some(name), false));
        }
    }

    if windows.is_empty() {
        return Err(FetchError::Failed("no rate limits reported".into()));
    }
    Ok(Usage {
        windows,
        plan: main["planType"].as_str().map(str::to_owned),
        source_note: None,
        recorded_at: Some(now_secs()),
    })
}

/// A `rate_limits` record from a session log, with the time it was written.
#[derive(Debug)]
struct LogRecord {
    recorded_at: i64,
    usage: Usage,
}

fn parse_log_line(line: &str, fallback_recorded_at: i64, now: i64) -> Option<LogRecord> {
    if !line.contains("\"rate_limits\"") {
        return None;
    }
    let parsed: Value = serde_json::from_str(line).ok()?;
    let limits = if parsed["payload"]["rate_limits"].is_object() {
        &parsed["payload"]["rate_limits"]
    } else {
        &parsed["rate_limits"]
    };
    if !limits.is_object() {
        return None;
    }
    if let Some(id) = limits["limit_id"].as_str()
        && id != "codex"
    {
        return None;
    }
    let recorded_at = parsed["timestamp"]
        .as_str()
        .and_then(|s| s.parse::<jiff::Timestamp>().ok())
        .map(|t| t.as_second())
        .unwrap_or(fallback_recorded_at);

    let mut any_window = false;
    let windows = ["primary", "secondary"]
        .iter()
        .filter_map(|slot| {
            let w = &limits[*slot];
            let used_percent = w["used_percent"].as_f64()?;
            any_window = true;
            let mins = w["window_minutes"].as_i64();
            let resets_at = w["resets_at"]
                .as_i64()
                .or_else(|| w["resets_in_seconds"].as_i64().map(|secs| recorded_at + secs));
            // A window that has reset since the log was written no longer
            // reflects current usage.
            if resets_at.is_some_and(|at| at <= now) {
                return None;
            }
            Some(Window {
                key: format!("codex:{slot}"),
                label: window_label(slot, mins),
                used_percent,
                resets_at,
                duration_mins: mins,
                primary: true,
            })
        })
        .collect();
    if !any_window {
        return None;
    }
    Some(LogRecord {
        recorded_at,
        usage: Usage {
            windows,
            plan: limits["plan_type"].as_str().map(str::to_owned),
            source_note: Some("log".into()),
            recorded_at: Some(recorded_at),
        },
    })
}

fn collect_logs(dir: &Path, out: &mut Vec<(PathBuf, i64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            collect_logs(&path, out);
        } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "jsonl") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs() as i64);
            out.push((path, mtime));
        }
    }
}

/// Newest record in one file: scans the tail first, then the whole file.
fn newest_in_file(path: &Path, mtime: i64, now: i64) -> Option<LogRecord> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_READ_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    file.read_to_end(&mut tail).ok()?;
    let tail = String::from_utf8_lossy(&tail);
    let mut lines: Vec<&str> = tail.lines().collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // partial first line
    }
    if let Some(record) = lines.iter().rev().find_map(|l| parse_log_line(l, mtime, now)) {
        return Some(record);
    }
    if start == 0 {
        return None;
    }
    let file = File::open(path).ok()?;
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .filter_map(|l| parse_log_line(&l, mtime, now))
        .last()
}

fn from_logs(dir: &Path, custom_path: bool) -> Result<Usage, FetchError> {
    if !dir.is_dir() {
        return Err(if custom_path {
            FetchError::Failed(format!("{} not found", dir.display()))
        } else {
            FetchError::Absent
        });
    }
    let mut files = Vec::new();
    collect_logs(dir, &mut files);
    files.sort_by_key(|(_, mtime)| std::cmp::Reverse(*mtime));

    let now = now_secs();
    let mut best: Option<LogRecord> = None;
    for (path, mtime) in files {
        // Records are written before their file's mtime, so older files can't
        // hold a newer record.
        if best.as_ref().is_some_and(|b| mtime < b.recorded_at) {
            break;
        }
        if let Some(record) = newest_in_file(&path, mtime, now)
            && best.as_ref().is_none_or(|b| record.recorded_at > b.recorded_at)
        {
            best = Some(record);
        }
    }
    match best {
        Some(record) => Ok(record.usage),
        None if custom_path => Err(FetchError::Failed("no rate limits in Codex logs".into())),
        None => Err(FetchError::Absent),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
    }

    #[test]
    fn parses_app_server_reply() {
        let text = std::fs::read_to_string(fixtures().join("codex_rate_limits.json")).unwrap();
        let usage = parse_app_server(&serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("prolite"));
        assert_eq!(usage.windows.len(), 2);
        let main = &usage.windows[0];
        assert_eq!((main.label.as_str(), main.used_percent, main.primary), ("7d", 22.0, true));
        let other = &usage.windows[1];
        assert_eq!((other.label.as_str(), other.primary), ("GPT-5.5 Pro 5h", false));
    }

    #[test]
    fn picks_newest_codex_record_from_log() {
        let path = fixtures().join("codex_session.jsonl");
        let now = "2026-12-18T04:35:00Z".parse::<jiff::Timestamp>().unwrap().as_second();
        let record = newest_in_file(&path, 0, now).unwrap();
        let w = &record.usage.windows;
        assert_eq!(record.usage.source_note.as_deref(), Some("log"));
        assert_eq!((w[0].label.as_str(), w[0].used_percent), ("5h", 22.0));
        // resets_in_seconds counts from the record's timestamp.
        assert_eq!(w[0].resets_at, Some(record.recorded_at + 3600));
        assert_eq!((w[1].label.as_str(), w[1].used_percent), ("7d", 23.5));
    }

    #[test]
    fn drops_windows_that_already_reset() {
        let path = fixtures().join("codex_session.jsonl");
        let later = "2026-12-18T06:00:00Z".parse::<jiff::Timestamp>().unwrap().as_second();
        let record = newest_in_file(&path, 0, later).unwrap();
        let labels: Vec<_> = record.usage.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["7d"]);
    }

    #[test]
    fn parses_usage_endpoint_response() {
        let text = std::fs::read_to_string(fixtures().join("codex_wham_usage.json")).unwrap();
        let usage = parse_usage_endpoint(&serde_json::from_str(&text).unwrap(), 1_000).unwrap();
        assert_eq!(usage.plan.as_deref(), Some("prolite"));
        assert_eq!(usage.recorded_at, Some(1_000));
        let summary: Vec<_> = usage
            .windows
            .iter()
            .map(|w| (w.key.as_str(), w.label.as_str(), w.used_percent, w.resets_at, w.primary))
            .collect();
        assert_eq!(
            summary,
            [
                ("codex:primary", "7d", 30.0, Some(1798327254), true),
                // No reset_at: computed from reset_after_seconds.
                ("codex_other:primary", "GPT-6 Pro 5h", 70.0, Some(1_000 + 900), false),
            ]
        );
    }

    #[test]
    fn app_server_starts_outside_the_project() {
        let tool = Tool {
            binary: "codex".into(),
            dir: PathBuf::from("codex-home"),
            dir_env: Some(("CODEX_HOME", PathBuf::from("codex-home"))),
            description: String::new(),
        };
        let command = app_server_command(&tool);
        assert_eq!(command.get_current_dir(), Some(crate::cache::Cache::default_dir().as_path()));
        let expected = std::env::current_dir().unwrap().join("codex-home");
        assert!(command.get_envs().any(|(k, v)| k == "CODEX_HOME" && v == Some(expected.as_os_str())));
    }

    #[test]
    fn tokens_only_go_over_https_or_loopback() {
        for url in [
            DEFAULT_CHATGPT_BASE_URL,
            "HTTPS://proxy.example",
            "http://localhost:8080/backend-api",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
        ] {
            assert!(is_secure_url(url), "{url}");
        }
        for url in [
            "http://proxy.example",
            "http://localhost.evil.example",
            "http://localhost@evil.example",
            "http://192.168.1.2",
            "ftp://localhost",
            "proxy.example",
            "",
        ] {
            assert!(!is_secure_url(url), "{url}");
        }
    }

    #[test]
    fn insecure_base_url_stops_the_request() {
        let home = std::env::temp_dir().join(format!("plan-usage-codex-insecure-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("auth.json"), r#"{"tokens":{"access_token":"t"}}"#).unwrap();
        std::fs::write(home.join("config.toml"), "chatgpt_base_url = \"http://proxy.invalid\"\n").unwrap();
        let result = from_usage_endpoint(&home, "0");
        std::fs::remove_dir_all(&home).unwrap();
        assert!(matches!(result, Err(DirectError::Fetch(FetchError::Failed(m))) if m.contains("https://")));
    }

    #[test]
    fn usage_url_follows_codex_path_rules() {
        assert_eq!(usage_url(DEFAULT_CHATGPT_BASE_URL), "https://chatgpt.com/backend-api/wham/usage");
        assert_eq!(usage_url("https://chatgpt.com/backend-api/"), "https://chatgpt.com/backend-api/wham/usage");
        assert_eq!(usage_url("https://codex.example.com"), "https://codex.example.com/api/codex/usage");
    }

    #[test]
    fn reads_base_url_from_top_level_config_only() {
        let config = "model = \"x\"\nchatgpt_base_url = \"https://example.com/backend-api\" # proxy\n";
        assert_eq!(top_level_value(config, "chatgpt_base_url").as_deref(), Some("https://example.com/backend-api"));
        let nested = "[profiles.work]\nchatgpt_base_url = \"https://nested.example\"\n";
        assert_eq!(top_level_value(nested, "chatgpt_base_url"), None);
    }

    #[test]
    fn keyring_account_matches_codex() {
        // Codex hashes the canonical path; a missing path is hashed as given.
        let home = Path::new("/nonexistent/plan-usage/.codex");
        let expected = format!("cli|{}", crate::keyring::sha256_prefix("/nonexistent/plan-usage/.codex", 16));
        assert_eq!(keyring_account(home), expected);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("plan-usage-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn auth_file_handling() {
        let dir = temp_dir("auth");
        // Missing file: let the app-server handle it (e.g. keyring storage).
        assert!(matches!(read_auth(&dir), Err(DirectError::Auth { renew: false, .. })));

        std::fs::write(dir.join("auth.json"), r#"{"auth_mode":"apikey","OPENAI_API_KEY":"k"}"#).unwrap();
        assert!(matches!(read_auth(&dir), Err(DirectError::Fetch(FetchError::Absent))));

        std::fs::write(
            dir.join("auth.json"),
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"t","account_id":"a"}}"#,
        )
        .unwrap();
        let auth = read_auth(&dir).ok().unwrap();
        assert_eq!((auth.access_token.as_str(), auth.account_id.as_deref()), ("t", Some("a")));

        // Keyring storage with nothing stored for this home: the app-server's turn.
        std::fs::remove_file(dir.join("auth.json")).unwrap();
        std::fs::write(dir.join("config.toml"), "cli_auth_credentials_store = \"keyring\"\n").unwrap();
        assert!(matches!(read_auth(&dir), Err(DirectError::Auth { renew: false, .. })));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn reading(used: f64, recorded_at: i64) -> Usage {
        Usage {
            windows: vec![Window {
                key: "codex:primary".into(),
                label: "7d".into(),
                used_percent: used,
                resets_at: Some(now_secs() + 86400),
                duration_mins: Some(10080),
                primary: true,
            }],
            plan: Some("plus".into()),
            source_note: None,
            recorded_at: Some(recorded_at),
        }
    }

    #[test]
    fn log_fallback_only_replaces_older_readings() {
        let dir = temp_dir("logs");
        let line = format!(
            r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"limit_id":"codex","primary":{{"used_percent":31.0,"window_minutes":10080,"resets_at":{}}},"secondary":null,"plan_type":"plus"}}}}}}"#,
            jiff::Timestamp::from_second(now_secs() - 60).unwrap(),
            now_secs() + 86400,
        );
        std::fs::write(dir.join("rollout.jsonl"), line + "\n").unwrap();
        let settings = CodexSettings {
            sessions_path: dir.display().to_string(),
            ..CodexSettings::default()
        };

        // The log record is newer than the last reading: use it, marked as a log reading.
        let tool = crate::tools::codex(&settings);
        let logged = fall_back_to_logs(&settings, &tool, Some(&reading(30.0, now_secs() - 600)), "boom".into()).unwrap();
        assert_eq!((logged.windows[0].used_percent, logged.source_note.as_deref()), (31.0, Some("log")));

        // The last reading is newer: report the error so the cache keeps it.
        let kept = fall_back_to_logs(&settings, &tool, Some(&reading(30.0, now_secs())), "boom".into());
        assert!(matches!(kept, Err(FetchError::Failed(msg)) if msg == "boom"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn signed_out_codex_stays_hidden_despite_old_logs() {
        let home = temp_dir("signed-out");
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let line = format!(
            r#"{{"payload":{{"rate_limits":{{"primary":{{"used_percent":20.0,"window_minutes":10080,"resets_at":{}}}}}}}}}"#,
            now_secs() + 86400,
        );
        std::fs::write(home.join("sessions").join("old.jsonl"), line + "\n").unwrap();
        let tool = Tool { binary: "codex".into(), dir: home.clone(), dir_env: None, description: String::new() };
        let fetch = |settings: &CodexSettings, was_absent, renew| {
            let err = DirectError::Auth { message: "no Codex auth.json".into(), renew };
            fetch_with_cli(settings, &tool, None, was_absent, false, err).result
        };

        // Codex said nobody is signed in: the old logs don't bring it back.
        let settings = CodexSettings::default();
        assert!(matches!(fetch(&settings, true, false), Err(FetchError::Absent)));
        assert!(matches!(fetch(&settings, true, true), Err(FetchError::Absent)));
        // It was in use until now: the logs are still a useful fallback.
        assert!(fetch(&settings, false, false).is_ok());
        // Without the app-server, the logs are the only source left.
        let settings = CodexSettings { use_app_server: false, ..settings };
        assert!(fetch(&settings, true, false).is_ok());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn missing_default_sessions_dir_means_absent() {
        let dir = Path::new("/nonexistent/sessions");
        assert!(matches!(from_logs(dir, false), Err(FetchError::Absent)));
        assert!(matches!(from_logs(dir, true), Err(FetchError::Failed(_))));
    }

    #[test]
    fn no_sign_in_and_no_logs_hides_codex_without_the_app_server() {
        let settings = CodexSettings::default();
        let tool = Tool {
            binary: "codex".into(),
            dir: PathBuf::from("/nonexistent/codex-home"),
            dir_env: None,
            description: String::new(),
        };
        let fetch = |renew| {
            let err = DirectError::Auth { message: "no Codex auth.json".into(), renew };
            fetch_with_cli(&settings, &tool, None, false, false, err).result
        };
        // Never signed in: Codex isn't in use.
        assert!(matches!(fetch(false), Err(FetchError::Absent)));
        // Signed in, but the token expired: that's worth showing.
        assert!(matches!(fetch(true), Err(FetchError::Failed(_))));
    }
}

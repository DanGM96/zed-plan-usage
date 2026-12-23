//! Logging to stderr (shown in Zed's language server log) and to a file that
//! survives Zed restarts.
//!
//! The file lives in `$XDG_STATE_HOME/zed-plan-usage/server.log` (default
//! `~/.local/state/...`). Every server process appends to it, so each line
//! carries the process id. When it passes `MAX_LOG_BYTES` it's moved to
//! `server.log.1`, replacing the previous one.
//!
//! Nothing logged here may contain a token. Response bodies are only saved
//! when parsing fails, with account identifiers redacted.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::Deserialize;
use serde_json::Value;

const MAX_LOG_BYTES: u64 = 1024 * 1024;
const LOG_FILE: &str = "server.log";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Off = 0,
    Error = 1,
    Warn = 2,
    /// Startup, settings, state changes, helper runs.
    #[default]
    Info = 3,
    /// Every fetch and HTTP request, with timings.
    Debug = 4,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Off => "OFF",
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }

    fn from_u8(value: u8) -> Level {
        match value {
            0 => Level::Off,
            1 => Level::Error,
            2 => Level::Warn,
            4 => Level::Debug,
            _ => Level::Info,
        }
    }
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn default_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::paths::home_dir().join(".local").join("state"))
        .join("zed-plan-usage")
}

/// Starts logging to files in `dir`. Without this, logs only go to stderr.
pub fn init(dir: PathBuf, level: Level) {
    let _ = std::fs::create_dir_all(&dir);
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    set_level(level);
}

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn enabled(level: Level) -> bool {
    level != Level::Off && level <= Level::from_u8(LEVEL.load(Ordering::Relaxed))
}

pub fn log_path() -> Option<PathBuf> {
    DIR.lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|dir| dir.join(LOG_FILE))
}

pub fn log(level: Level, message: &str) {
    if !enabled(level) {
        return;
    }
    let pid = std::process::id();
    eprintln!("plan-usage[{pid}] {}: {message}", level.name());

    let Some(path) = log_path() else { return };
    // Holding the lock keeps this process's lines whole; O_APPEND keeps
    // other processes' lines from overwriting ours.
    let _guard = DIR.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let now = jiff::ZonedDateTime::now().strftime("%Y-%m-%d %H:%M:%S%.3f %:z");
        let _ = writeln!(file, "{now} [{pid}] {:<5} {message}", level.name());
    }
}

pub fn error(message: &str) {
    log(Level::Error, message);
}
pub fn warn(message: &str) {
    log(Level::Warn, message);
}
pub fn info(message: &str) {
    log(Level::Info, message);
}
pub fn debug(message: &str) {
    log(Level::Debug, message);
}

/// Replaces values of keys that identify the account. Tokens never appear in
/// usage responses, but emails and account ids do.
pub fn redact(value: &mut Value) {
    const SENSITIVE: [&str; 8] = [
        "email", "user_id", "account_id", "accountId", "userId", "org_id", "orgId", "uuid",
    ];
    match value {
        Value::Object(map) => {
            for (key, v) in map.iter_mut() {
                if SENSITIVE.iter().any(|s| key.eq_ignore_ascii_case(s)) || key.contains("token") {
                    *v = Value::String("<redacted>".into());
                } else {
                    redact(v);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact),
        _ => {}
    }
}

/// Saves a response the parser couldn't handle, so a changed format can be
/// fixed later. Overwrites the previous one for the same provider.
pub fn save_unparsed_response(provider: &str, body: &str, reason: &str) {
    let Some(dir) = log_path().and_then(|p| p.parent().map(PathBuf::from)) else {
        return;
    };
    let path = dir.join(format!("unparsed-{}-response.json", provider.to_lowercase()));
    let saved = match serde_json::from_str::<Value>(body) {
        Ok(mut json) => {
            redact(&mut json);
            serde_json::to_string_pretty(&json).unwrap_or_default()
        }
        // Not JSON: keep a short prefix only, in case it echoes something private.
        Err(_) => body.chars().take(500).collect(),
    };
    match std::fs::write(&path, saved) {
        Ok(()) => warn(&format!(
            "{provider}: couldn't parse the usage response ({reason}); saved a redacted copy to {}",
            path.display()
        )),
        Err(err) => warn(&format!("{provider}: couldn't parse the usage response ({reason}); saving it failed: {err}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_account_identifiers() {
        let mut value = json!({
            "email": "a@b.c",
            "plan_type": "pro",
            "nested": [{ "account_id": "x", "access_token": "t", "used_percent": 3 }],
        });
        redact(&mut value);
        assert_eq!(
            value,
            json!({
                "email": "<redacted>",
                "plan_type": "pro",
                "nested": [{ "account_id": "<redacted>", "access_token": "<redacted>", "used_percent": 3 }],
            })
        );
    }

    #[test]
    fn levels_filter() {
        set_level(Level::Warn);
        assert!(enabled(Level::Error) && enabled(Level::Warn));
        assert!(!enabled(Level::Info) && !enabled(Level::Debug));
        set_level(Level::Off);
        assert!(!enabled(Level::Error));
        set_level(Level::Info);
    }
}

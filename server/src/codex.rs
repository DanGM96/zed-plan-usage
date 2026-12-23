//! Codex rate limits.
//!
//! Two sources:
//!
//! - The Codex app-server reads the live account, but starting it is a full
//!   Codex startup (about a second of work, and it rewrites Codex's caches).
//! - The session logs get a `rate_limits` record at the end of every Codex
//!   turn on this machine. Reading the newest one is cheap.
//!
//! The server asks the app-server every `live_check_minutes` and reads the
//! logs in between, so the bar updates right after local Codex use and still
//! catches use from other devices.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};

use crate::settings::CodexSettings;
use crate::usage::{FetchError, Usage, Window, duration_label, now_secs};

const APP_SERVER_TIMEOUT: Duration = Duration::from_secs(15);
const TAIL_READ_BYTES: u64 = 256 * 1024;

pub fn sessions_dir(settings: &CodexSettings) -> PathBuf {
    if !settings.sessions_path.is_empty() {
        return crate::expand_home(&settings.sessions_path);
    }
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::home_dir().join(".codex"))
        .join("sessions")
}

pub fn fetch(settings: &CodexSettings) -> Result<Usage, FetchError> {
    // A custom sessions path means "read these logs", not the live account.
    if !settings.sessions_path.is_empty() {
        return from_logs(&sessions_dir(settings), true);
    }
    let app_server_err = match from_app_server(&settings.binary) {
        Ok(usage) => return Ok(usage),
        // Signed in with an API key: there are no plan limits to show.
        Err(AppServerFetchError::Absent) => return Err(FetchError::Absent),
        Err(err) => err,
    };
    match from_logs(&sessions_dir(settings), false) {
        Ok(usage) => Ok(usage),
        Err(FetchError::Absent) => Err(match app_server_err {
            // Neither the CLI nor any logs: Codex isn't installed.
            AppServerFetchError::NotInstalled | AppServerFetchError::Absent => FetchError::Absent,
            AppServerFetchError::Failed(msg) => FetchError::Failed(msg),
        }),
        Err(log_err) => Err(log_err),
    }
}

/// Cheap update between live checks: the newest log record if it's newer
/// than `current`, otherwise `current` minus any windows that have reset.
pub fn update_from_logs(settings: &CodexSettings, current: Option<&Usage>) -> Result<Usage, FetchError> {
    let now = now_secs();
    let from_logs = from_logs(&sessions_dir(settings), !settings.sessions_path.is_empty());
    let Some(current) = current else {
        return from_logs;
    };
    match from_logs {
        Ok(mut newer) if newer.recorded_at > current.recorded_at => {
            // The logs mirror the account the last live check read, so only
            // flag them when that live check itself fell back to the logs.
            if current.source_note.is_none() && settings.sessions_path.is_empty() {
                newer.source_note = None;
            }
            Ok(newer)
        }
        _ => {
            let mut kept = current.clone();
            kept.windows.retain(|w| w.resets_at.is_none_or(|at| at > now));
            Ok(kept)
        }
    }
}

fn from_app_server(binary: &str) -> Result<Usage, AppServerFetchError> {
    let mut child = match Command::new(binary)
        .arg("app-server")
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
    let result = talk_to_app_server(&mut child);
    let _ = child.kill();
    let _ = child.wait();
    result
}

/// Errors from the app-server path. `Absent` means the account has no plan limits.
pub enum AppServerFetchError {
    NotInstalled,
    Absent,
    Failed(String),
}

fn talk_to_app_server(child: &mut Child) -> Result<Usage, AppServerFetchError> {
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

    let account = request(&mut stdin, 2, "account/read", Some(json!({ "refreshToken": false })))?;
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

    fn settings_for(dir: &Path) -> CodexSettings {
        CodexSettings {
            sessions_path: dir.display().to_string(),
            ..CodexSettings::default()
        }
    }

    fn live_usage(used: f64, recorded_at: i64, resets_at: i64) -> Usage {
        Usage {
            windows: vec![Window {
                key: "codex:primary".into(),
                label: "7d".into(),
                used_percent: used,
                resets_at: Some(resets_at),
                duration_mins: Some(10080),
                primary: true,
            }],
            plan: Some("plus".into()),
            source_note: None,
            recorded_at: Some(recorded_at),
        }
    }

    #[test]
    fn newer_log_record_replaces_live_reading() {
        let dir = std::env::temp_dir().join(format!("plan-usage-codex-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let resets_at = now_secs() + 86400;
        let line = format!(
            r#"{{"timestamp":"{}","type":"event_msg","payload":{{"type":"token_count","rate_limits":{{"limit_id":"codex","primary":{{"used_percent":31.0,"window_minutes":10080,"resets_at":{resets_at}}},"secondary":null,"plan_type":"plus"}}}}}}"#,
            jiff::Timestamp::from_second(now_secs() - 60).unwrap()
        );
        std::fs::write(dir.join("rollout.jsonl"), line + "\n").unwrap();
        let settings = settings_for(&dir);

        // Live reading older than the log record: the log wins.
        let older = live_usage(30.0, now_secs() - 600, resets_at);
        let updated = update_from_logs(&settings, Some(&older)).unwrap();
        assert_eq!(updated.windows[0].used_percent, 31.0);

        // Live reading newer than the log record: keep it.
        let newer = live_usage(30.0, now_secs(), resets_at);
        assert_eq!(update_from_logs(&settings, Some(&newer)).unwrap(), newer);

        // A kept reading loses windows that have reset.
        let expired = live_usage(30.0, now_secs(), now_secs() - 1);
        assert!(update_from_logs(&settings, Some(&expired)).unwrap().windows.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_default_sessions_dir_means_absent() {
        let dir = Path::new("/nonexistent/sessions");
        assert!(matches!(from_logs(dir, false), Err(FetchError::Absent)));
        assert!(matches!(from_logs(dir, true), Err(FetchError::Failed(_))));
    }
}

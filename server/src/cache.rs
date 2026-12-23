//! On-disk state shared by every server process.
//!
//! Zed starts one server per project, so several windows mean several
//! servers. They share one state file, guarded by a file lock, so each
//! provider is fetched at most once per refresh interval and each alert
//! fires once.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::usage::{FetchError, Usage};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// Keyed by provider id, e.g. `claude`.
    #[serde(default)]
    pub providers: HashMap<String, Entry>,
    /// Alerts already shown, keyed by provider, window, and reset time.
    #[serde(default)]
    pub alerts: HashMap<String, AlertRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Settings that produced this entry. A change invalidates it.
    pub source: String,
    pub usage: Option<Usage>,
    /// Last successful fetch, Unix seconds.
    pub fetched_at: Option<i64>,
    /// Last attempt, successful or not.
    pub attempted_at: Option<i64>,
    /// Error from the last attempt; cleared on success.
    pub error: Option<String>,
    /// The provider isn't installed or signed in.
    pub absent: bool,
    pub backoff_until: Option<i64>,
    /// Last time this provider ran a helper process to renew its token
    /// (`claude -p "/usage"` or `codex app-server`), to limit how often
    /// that happens.
    #[serde(default)]
    pub helper_at: Option<i64>,
    /// How many times the refresh interval has been doubled because the
    /// provider kept answering HTTP 429.
    #[serde(default)]
    pub slowdown: u32,
    /// The last HTTP 429, or the last time `slowdown` stepped down.
    #[serde(default)]
    pub rate_limited_at: Option<i64>,
}

/// At most 2^4 = 16 times the configured interval...
const MAX_SLOWDOWN: u32 = 4;
/// ...and no slower than this, unless the configured interval already is.
const MAX_SLOWED_INTERVAL_SECS: i64 = 30 * 60;
/// One doubling is undone after this long without a 429.
const SLOWDOWN_RECOVERY_SECS: i64 = 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AlertRecord {
    pub level: u8,
    /// Drop the record after this time (Unix seconds).
    pub expires_at: i64,
}

impl Entry {
    /// Short state description for the log, e.g. `ok`, `ok (log)`,
    /// `error: token expired`.
    pub fn status(&self) -> String {
        if self.absent {
            return "not in use".into();
        }
        match (&self.error, &self.usage) {
            (Some(err), _) if self.backoff_until.is_some() => format!("backing off: {err}"),
            (Some(err), _) => format!("error: {err}"),
            (None, Some(usage)) => match &usage.source_note {
                Some(note) => format!("ok ({note})"),
                None => "ok".into(),
            },
            (None, None) => "no data".into(),
        }
    }

    /// The configured interval, doubled once for each step of `slowdown`.
    pub fn effective_interval(&self, interval_secs: i64) -> i64 {
        if self.slowdown == 0 {
            return interval_secs;
        }
        (interval_secs << self.slowdown.min(MAX_SLOWDOWN)).min(MAX_SLOWED_INTERVAL_SECS.max(interval_secs))
    }

    pub fn needs_fetch(&self, source: &str, interval_secs: i64, now: i64) -> bool {
        if self.source != source {
            return true;
        }
        if self.backoff_until.is_some_and(|until| now < until) {
            return false;
        }
        self.attempted_at
            .is_none_or(|at| now - at >= self.effective_interval(interval_secs))
    }

    pub fn record(&mut self, source: &str, result: Result<Usage, FetchError>, now: i64) {
        if self.source != source {
            *self = Entry {
                source: source.to_owned(),
                ..Entry::default()
            };
        }
        self.attempted_at = Some(now);
        match result {
            Ok(usage) => {
                self.usage = Some(usage);
                self.fetched_at = Some(now);
                self.error = None;
                self.absent = false;
                self.backoff_until = None;
                if self.slowdown > 0 && self.rate_limited_at.is_none_or(|at| now - at >= SLOWDOWN_RECOVERY_SECS) {
                    self.slowdown -= 1;
                    self.rate_limited_at = Some(now);
                }
            }
            Err(FetchError::Absent) => {
                self.usage = None;
                self.error = None;
                self.absent = true;
            }
            Err(FetchError::RateLimited { retry_after_secs }) => {
                self.backoff_until = Some(now + retry_after_secs);
                self.error = Some("rate limited (HTTP 429)".into());
                self.slowdown = (self.slowdown + 1).min(MAX_SLOWDOWN);
                self.rate_limited_at = Some(now);
            }
            Err(FetchError::Failed(message)) => {
                self.error = Some(message);
            }
        }
    }
}

pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    pub fn new(dir: PathBuf) -> Cache {
        Cache { dir }
    }

    pub fn default_dir() -> PathBuf {
        crate::paths::cache_dir()
    }

    /// Runs `f` on the shared state while holding the lock, then saves it if
    /// it changed.
    pub fn with_lock<T>(&self, f: impl FnOnce(&mut State) -> T) -> io::Result<T> {
        std::fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("state.lock"))?;
        lock.lock()?;

        let path = self.dir.join("state.json");
        let mut state: State = File::open(&path)
            .ok()
            .and_then(|file| serde_json::from_reader(io::BufReader::new(file)).ok())
            .unwrap_or_default();
        let before = state.clone();
        let result = f(&mut state);
        if state == before {
            lock.unlock()?;
            return Ok(result);
        }

        let tmp = self.dir.join("state.json.tmp");
        serde_json::to_writer(File::create(&tmp)?, &state)?;
        std::fs::rename(&tmp, &path)?;
        lock.unlock()?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::Window;

    fn usage() -> Usage {
        Usage {
            windows: vec![Window {
                key: "five_hour".into(),
                label: "5h".into(),
                used_percent: 10.0,
                resets_at: None,
                duration_mins: Some(300),
                primary: true,
            }],
            ..Usage::default()
        }
    }

    #[test]
    fn fetch_schedule() {
        let mut entry = Entry::default();
        assert!(entry.needs_fetch("a", 60, 1000));
        entry.record("a", Ok(usage()), 1000);
        assert!(!entry.needs_fetch("a", 60, 1059));
        assert!(entry.needs_fetch("a", 60, 1060));
        // Changed settings invalidate the entry.
        assert!(entry.needs_fetch("b", 60, 1001));
    }

    #[test]
    fn backoff_keeps_old_data() {
        let mut entry = Entry::default();
        entry.record("a", Ok(usage()), 1000);
        entry.record("a", Err(FetchError::RateLimited { retry_after_secs: 300 }), 1060);
        assert!(entry.usage.is_some());
        assert!(entry.error.is_some());
        assert!(!entry.needs_fetch("a", 60, 1300));
        assert!(entry.needs_fetch("a", 60, 1360));
        entry.record("a", Ok(usage()), 1360);
        assert_eq!((entry.error.clone(), entry.backoff_until), (None, None));
    }

    #[test]
    fn status_describes_state_changes() {
        let mut entry = Entry::default();
        assert_eq!(entry.status(), "no data");
        entry.record("a", Ok(usage()), 1000);
        assert_eq!(entry.status(), "ok");
        entry.record("a", Err(FetchError::Failed("token expired".into())), 1060);
        assert_eq!(entry.status(), "error: token expired");
        entry.record("a", Err(FetchError::RateLimited { retry_after_secs: 60 }), 1120);
        assert_eq!(entry.status(), "backing off: rate limited (HTTP 429)");
        entry.record("a", Err(FetchError::Absent), 1180);
        assert_eq!(entry.status(), "not in use");
    }

    #[test]
    fn repeated_rate_limits_slow_fetching_down() {
        let mut entry = Entry::default();
        let limited = || Err(FetchError::RateLimited { retry_after_secs: 60 });
        entry.record("a", Ok(Usage::default()), 0);
        assert_eq!(entry.effective_interval(60), 60);

        entry.record("a", limited(), 100);
        entry.record("a", limited(), 300);
        assert_eq!(entry.effective_interval(60), 240);
        assert!(!entry.needs_fetch("a", 60, 300 + 200));
        assert!(entry.needs_fetch("a", 60, 300 + 240));

        for t in 0..10 {
            entry.record("a", limited(), 400 + t);
        }
        assert_eq!(entry.effective_interval(60), 960, "16x at most");
        assert_eq!(entry.effective_interval(600), 1800, "capped at 30 minutes");
        assert_eq!(entry.effective_interval(3600), 3600, "never faster than configured");

        // Successes within the hour don't speed up; each hour without a 429 undoes one step.
        entry.record("a", Ok(Usage::default()), 1000);
        assert_eq!(entry.slowdown, 4);
        entry.record("a", Ok(Usage::default()), 409 + 3600);
        assert_eq!(entry.slowdown, 3);
        entry.record("a", Ok(Usage::default()), 409 + 3600 + 60);
        assert_eq!(entry.slowdown, 3);
        entry.record("a", Ok(Usage::default()), 409 + 7200);
        assert_eq!(entry.slowdown, 2);
    }

    #[test]
    fn changed_source_resets_entry() {
        let mut entry = Entry::default();
        entry.record("a", Ok(usage()), 1000);
        entry.record("b", Err(FetchError::Failed("boom".into())), 1001);
        assert!(entry.usage.is_none());
        assert_eq!(entry.source, "b");
    }

    #[test]
    fn state_round_trips_through_disk() {
        let dir = std::env::temp_dir().join(format!("plan-usage-test-{}", std::process::id()));
        let cache = Cache::new(dir.clone());
        cache
            .with_lock(|state| {
                state.providers.entry("claude".to_owned()).or_default().record("a", Ok(usage()), 5);
            })
            .unwrap();
        let fetched = cache
            .with_lock(|state| state.providers["claude"].fetched_at)
            .unwrap();
        assert_eq!(fetched, Some(5));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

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

use crate::usage::{FetchError, Provider, Usage};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub providers: HashMap<Provider, Entry>,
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
    #[serde(default, alias = "app_server_at")]
    pub helper_at: Option<i64>,
}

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

    pub fn needs_fetch(&self, source: &str, interval_secs: i64, now: i64) -> bool {
        if self.source != source {
            return true;
        }
        if self.backoff_until.is_some_and(|until| now < until) {
            return false;
        }
        self.attempted_at.is_none_or(|at| now - at >= interval_secs)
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
            }
            Err(FetchError::Absent) => {
                self.usage = None;
                self.error = None;
                self.absent = true;
            }
            Err(FetchError::RateLimited { retry_after_secs }) => {
                self.backoff_until = Some(now + retry_after_secs);
                self.error = Some("rate limited (HTTP 429)".into());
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
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| crate::paths::home_dir().join(".cache"))
            .join("zed-plan-usage")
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
                state.providers.entry(Provider::Claude).or_default().record("a", Ok(usage()), 5);
            })
            .unwrap();
        let fetched = cache
            .with_lock(|state| state.providers[&Provider::Claude].fetched_at)
            .unwrap();
        assert_eq!(fetched, Some(5));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

//! Data shared by the providers, the cache, and the formatter.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    pub const ALL: [Provider; 2] = [Provider::Claude, Provider::Codex];

    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Codex => "Codex",
        }
    }

    /// One-letter tag used in the status bar, where space is tight.
    pub fn tag(self) -> &'static str {
        match self {
            Provider::Claude => "C",
            Provider::Codex => "X",
        }
    }
}

/// One rate-limit window, such as the 5-hour session or the weekly limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Stable identifier, used to deduplicate alerts.
    pub key: String,
    /// Short label, e.g. `5h`, `7d`, `Opus 7d`.
    pub label: String,
    pub used_percent: f64,
    /// Unix seconds.
    pub resets_at: Option<i64>,
    /// Window length in minutes, when the provider reports it.
    pub duration_mins: Option<i64>,
    /// Primary windows appear in the status bar; the rest only in `full` mode.
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    pub windows: Vec<Window>,
    pub plan: Option<String>,
    /// Set when the data came from a fallback source, e.g. Codex session logs.
    pub source_note: Option<String>,
    /// When the provider produced this reading (Unix seconds), if known.
    #[serde(default)]
    pub recorded_at: Option<i64>,
}

/// Minimum time between helper runs (`claude -p "/usage"` to renew the Claude
/// token, `codex app-server` to renew the Codex token), so a sign-in problem a
/// helper can't fix doesn't start one every refresh.
pub const HELPER_MIN_INTERVAL_SECS: i64 = 20 * 60;

/// A fetch result, and whether it ran a helper process.
pub struct Fetched {
    pub result: Result<Usage, FetchError>,
    pub started_helper: bool,
}

/// Outcome of a single fetch.
#[derive(Debug)]
pub enum FetchError {
    /// The provider isn't installed or signed in; hide it.
    Absent,
    /// HTTP 429. Back off for this many seconds.
    RateLimited { retry_after_secs: i64 },
    /// Anything else, with a short message for the tooltip.
    Failed(String),
}

impl From<std::io::Error> for FetchError {
    fn from(err: std::io::Error) -> Self {
        FetchError::Failed(err.to_string())
    }
}

pub fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// Label for a window of the given length: `5h`, `7d`, `90m`.
pub fn duration_label(mins: i64) -> String {
    if mins > 0 && mins % 1440 == 0 {
        format!("{}d", mins / 1440)
    } else if mins > 0 && mins % 60 == 0 {
        format!("{}h", mins / 60)
    } else {
        format!("{mins}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_labels() {
        assert_eq!(duration_label(300), "5h");
        assert_eq!(duration_label(10080), "7d");
        assert_eq!(duration_label(1440), "1d");
        assert_eq!(duration_label(90), "90m");
    }
}

//! Settings from `lsp.plan-usage.settings` in Zed's settings.json.

use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DisplayMode {
    /// Shortest window per provider.
    Compact,
    /// Every primary window per provider.
    #[default]
    Standard,
    /// Every window with reset countdowns; Zed truncates it and shows the rest on hover.
    Full,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub refresh_interval_seconds: u64,
    pub display_mode: DisplayMode,
    pub warning_threshold: f64,
    pub error_threshold: f64,
    pub alerts: bool,
    /// Mark windows whose usage is on track to pass 100% before they reset.
    pub show_pace: bool,
    /// `off`, `error`, `warn`, `info` (default), or `debug`.
    pub log_level: crate::logging::Level,
    pub claude: ClaudeSettings,
    pub codex: CodexSettings,
}

/// Settings every provider has, written next to its own:
/// `"claude": { "enabled": true, "refresh_interval_seconds": 120, ... }`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct ProviderSettings {
    pub enabled: bool,
    /// Overrides the global `refresh_interval_seconds` for this provider.
    pub refresh_interval_seconds: Option<u64>,
    /// Status bar tag. Empty: the provider's own, e.g. `C`.
    pub label: String,
}

impl Default for ProviderSettings {
    fn default() -> Self {
        ProviderSettings {
            enabled: true,
            refresh_interval_seconds: None,
            label: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct ClaudeSettings {
    #[serde(flatten)]
    pub common: ProviderSettings,
    pub credentials_path: String,
    /// Claude Code command, used for its version and to renew the token.
    /// Empty: `CLAUDE_CODE_EXECUTABLE`, then `claude`.
    pub binary: String,
    /// Run `claude -p "/usage"` to renew an expired token.
    pub renew: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct CodexSettings {
    #[serde(flatten)]
    pub common: ProviderSettings,
    /// Codex command. Empty: `CODEX_PATH`, then `codex`.
    pub binary: String,
    pub sessions_path: String,
    /// Fall back to the token from Zed's own ChatGPT sign-in. Off by default
    /// on macOS, where reading it shows a Keychain prompt.
    pub use_zed_sign_in: bool,
    /// Start `codex app-server` when Codex's token can't be used directly.
    pub use_app_server: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            refresh_interval_seconds: 60,
            display_mode: DisplayMode::default(),
            warning_threshold: 80.0,
            error_threshold: 95.0,
            alerts: true,
            show_pace: true,
            log_level: crate::logging::Level::default(),
            claude: ClaudeSettings::default(),
            codex: CodexSettings::default(),
        }
    }
}

impl Default for ClaudeSettings {
    fn default() -> Self {
        ClaudeSettings {
            common: ProviderSettings::default(),
            credentials_path: String::new(),
            binary: String::new(),
            renew: true,
        }
    }
}

impl Default for CodexSettings {
    fn default() -> Self {
        CodexSettings {
            common: ProviderSettings::default(),
            binary: String::new(),
            sessions_path: String::new(),
            // On macOS, reading Zed's Keychain item shows a prompt.
            use_zed_sign_in: !cfg!(target_os = "macos"),
            use_app_server: true,
        }
    }
}

/// Shortest refresh interval allowed, so a typo can't hammer the endpoints.
pub const MIN_INTERVAL_SECS: u64 = 30;

/// Longest refresh interval allowed. Keeps the interval arithmetic, which
/// doubles it after rate limits, far from overflowing.
pub const MAX_INTERVAL_SECS: u64 = 24 * 60 * 60;

impl Settings {
    /// One-line summary for the log.
    pub fn summary(&self) -> String {
        format!(
            "refresh={}s mode={:?} thresholds={}/{} alerts={} log={:?} {}",
            self.refresh_interval_seconds,
            self.display_mode,
            self.warning_threshold,
            self.error_threshold,
            self.alerts,
            self.log_level,
            crate::providers::ALL
                .iter()
                .map(|p| match (p.enabled(self), p.common(self).refresh_interval_seconds) {
                    (false, _) => format!("{}=off", p.id()),
                    (true, None) => format!("{}=on", p.id()),
                    (true, Some(_)) => format!("{}=on/{}s", p.id(), p.refresh_interval(self)),
                })
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// Parses settings sent by Zed. Accepts the settings object itself or one
    /// wrapped in a `plan-usage` key. Invalid values fall back to defaults.
    pub fn from_value(value: Option<&Value>) -> Settings {
        let value = match value {
            Some(Value::Object(map)) => map.get("plan-usage").unwrap_or(value.unwrap()),
            _ => return Settings::default(),
        };
        let mut settings: Settings = serde_json::from_value(value.clone()).unwrap_or_else(|err| {
            crate::logging::warn(&format!("ignoring invalid settings, using defaults: {err}"));
            Settings::default()
        });
        settings.refresh_interval_seconds = settings.refresh_interval_seconds.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS);
        settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_when_missing() {
        assert_eq!(Settings::from_value(None), Settings::default());
    }

    #[test]
    fn partial_settings_keep_defaults() {
        let s = Settings::from_value(Some(&json!({
            "display_mode": "full",
            "codex": { "enabled": false }
        })));
        assert_eq!(s.display_mode, DisplayMode::Full);
        assert!(!s.codex.common.enabled);
        assert!(s.claude.renew && s.codex.use_app_server);
        assert_eq!(s.codex.binary, "");
        assert_eq!(s.refresh_interval_seconds, 60);
    }

    #[test]
    fn provider_intervals() {
        use crate::providers::{UsageProvider, claude::Claude, codex::Codex};
        let s = Settings::from_value(Some(&json!({
            "refresh_interval_seconds": 90,
            "claude": { "refresh_interval_seconds": 300 },
            "codex": { "refresh_interval_seconds": 5, "binary": "/x/codex" }
        })));
        assert_eq!(Claude.refresh_interval(&s), 300);
        assert_eq!(Codex.refresh_interval(&s), MIN_INTERVAL_SECS as i64);
        let huge = Settings::from_value(Some(&json!({ "claude": { "refresh_interval_seconds": u64::MAX } })));
        assert_eq!(Claude.refresh_interval(&huge), MAX_INTERVAL_SECS as i64);
        assert_eq!(s.codex.binary, "/x/codex");
        assert!(s.codex.common.enabled);
    }

    #[test]
    fn wrapped_and_clamped() {
        let s = Settings::from_value(Some(&json!({
            "plan-usage": { "refresh_interval_seconds": 1 }
        })));
        assert_eq!(s.refresh_interval_seconds, MIN_INTERVAL_SECS);
    }
}

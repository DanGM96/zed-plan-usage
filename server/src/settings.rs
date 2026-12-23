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
    /// `off`, `error`, `warn`, `info` (default), or `debug`.
    pub log_level: crate::logging::Level,
    pub claude: ClaudeSettings,
    pub codex: CodexSettings,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct ClaudeSettings {
    pub enabled: bool,
    pub credentials_path: String,
    /// Claude Code command, used for its version and to renew the token.
    /// Empty: `CLAUDE_CODE_EXECUTABLE`, then `claude`.
    pub binary: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct CodexSettings {
    pub enabled: bool,
    /// Codex command. Empty: `CODEX_PATH`, then `codex`.
    pub binary: String,
    pub sessions_path: String,
    /// Fall back to the token from Zed's own ChatGPT sign-in. Off by default
    /// on macOS, where reading it shows a Keychain prompt.
    pub use_zed_sign_in: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            refresh_interval_seconds: 60,
            display_mode: DisplayMode::default(),
            warning_threshold: 80.0,
            error_threshold: 95.0,
            alerts: true,
            log_level: crate::logging::Level::default(),
            claude: ClaudeSettings::default(),
            codex: CodexSettings::default(),
        }
    }
}

impl Default for ClaudeSettings {
    fn default() -> Self {
        ClaudeSettings {
            enabled: true,
            credentials_path: String::new(),
            binary: String::new(),
        }
    }
}

impl Default for CodexSettings {
    fn default() -> Self {
        CodexSettings {
            enabled: true,
            binary: String::new(),
            sessions_path: String::new(),
            // On macOS, reading Zed's Keychain item shows a prompt.
            use_zed_sign_in: !cfg!(target_os = "macos"),
        }
    }
}

/// Shortest refresh interval allowed, so a typo can't hammer the endpoints.
const MIN_INTERVAL_SECS: u64 = 30;

impl Settings {
    /// One-line summary for the log.
    pub fn summary(&self) -> String {
        format!(
            "refresh={}s mode={:?} thresholds={}/{} alerts={} log={:?} claude={} codex={}",
            self.refresh_interval_seconds,
            self.display_mode,
            self.warning_threshold,
            self.error_threshold,
            self.alerts,
            self.log_level,
            if self.claude.enabled { "on" } else { "off" },
            if self.codex.enabled { "on" } else { "off" },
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
        settings.refresh_interval_seconds = settings.refresh_interval_seconds.max(MIN_INTERVAL_SECS);
        settings
    }

    pub fn enabled(&self, provider: crate::usage::Provider) -> bool {
        match provider {
            crate::usage::Provider::Claude => self.claude.enabled,
            crate::usage::Provider::Codex => self.codex.enabled,
        }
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
        assert!(!s.codex.enabled);
        assert_eq!(s.codex.binary, "");
        assert_eq!(s.refresh_interval_seconds, 60);
    }

    #[test]
    fn wrapped_and_clamped() {
        let s = Settings::from_value(Some(&json!({
            "plan-usage": { "refresh_interval_seconds": 1 }
        })));
        assert_eq!(s.refresh_interval_seconds, MIN_INTERVAL_SECS);
    }
}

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
    pub claude: ClaudeSettings,
    pub codex: CodexSettings,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct ClaudeSettings {
    pub enabled: bool,
    pub credentials_path: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct CodexSettings {
    pub enabled: bool,
    pub binary: String,
    pub sessions_path: String,
    /// Minutes between live account checks. Session logs fill the gaps.
    pub live_check_minutes: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            refresh_interval_seconds: 60,
            display_mode: DisplayMode::default(),
            warning_threshold: 80.0,
            error_threshold: 95.0,
            alerts: true,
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
        }
    }
}

impl Default for CodexSettings {
    fn default() -> Self {
        CodexSettings {
            enabled: true,
            binary: "codex".into(),
            sessions_path: String::new(),
            live_check_minutes: 20,
        }
    }
}

/// Shortest refresh interval allowed, so a typo can't hammer the endpoints.
const MIN_INTERVAL_SECS: u64 = 30;

impl Settings {
    /// Parses settings sent by Zed. Accepts the settings object itself or one
    /// wrapped in a `plan-usage` key. Invalid values fall back to defaults.
    pub fn from_value(value: Option<&Value>) -> Settings {
        let value = match value {
            Some(Value::Object(map)) => map.get("plan-usage").unwrap_or(value.unwrap()),
            _ => return Settings::default(),
        };
        let mut settings: Settings = serde_json::from_value(value.clone()).unwrap_or_else(|err| {
            eprintln!("plan-usage: ignoring invalid settings: {err}");
            Settings::default()
        });
        settings.refresh_interval_seconds = settings.refresh_interval_seconds.max(MIN_INTERVAL_SECS);
        settings.codex.live_check_minutes = settings.codex.live_check_minutes.max(1);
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
        assert_eq!(s.codex.binary, "codex");
        assert_eq!(s.codex.live_check_minutes, 20);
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

//! Status bar text and threshold alerts.
//!
//! Zed shows the progress item as `Usage: <message>`. It truncates anything
//! longer than 50 bytes and shows the full text on hover, so `compact` and
//! `standard` aim to fit while `full` relies on the hover.

use crate::cache::{AlertRecord, Entry, State};
use crate::settings::{DisplayMode, Settings};
use crate::providers::{self, UsageProvider};
use crate::usage::Window;

/// Alert records outlive their window by this long so a late fetch
/// doesn't repeat them.
const ALERT_GRACE_SECS: i64 = 24 * 60 * 60;

pub fn threshold_level(used_percent: f64, settings: &Settings) -> u8 {
    if used_percent >= settings.error_threshold {
        2
    } else if used_percent >= settings.warning_threshold {
        1
    } else {
        0
    }
}

fn marker(level: u8) -> &'static str {
    match level {
        2 => "!!",
        1 => "!",
        _ => "",
    }
}

/// `45m`, `3h05m`, `6d1h`.
pub fn countdown(resets_at: i64, now: i64) -> String {
    let secs = resets_at - now;
    if secs <= 0 {
        return "now".into();
    }
    let mins = (secs + 59) / 60;
    if mins < 60 {
        format!("{mins}m")
    } else if mins < 24 * 60 {
        format!("{}h{:02}m", mins / 60, mins % 60)
    } else {
        format!("{}d{}h", mins / (24 * 60), (mins % (24 * 60)) / 60)
    }
}

/// Marks a window that is on track to run out before it resets.
const PACE_MARKER: &str = "↑";
/// Below either share, a projection says more about noise than about pace.
const MIN_PACE_ELAPSED: f64 = 0.1;
const MIN_PACE_USED_PERCENT: f64 = 10.0;

/// Usage the window would reach by its reset at the rate so far, once enough
/// of the window has passed to tell.
pub fn projected_percent(window: &Window, now: i64) -> Option<f64> {
    let total = window.duration_mins? * 60;
    let left = window.resets_at? - now;
    if total <= 0 || left <= 0 || left > total {
        return None;
    }
    let elapsed = (total - left) as f64 / total as f64;
    if elapsed < MIN_PACE_ELAPSED || window.used_percent < MIN_PACE_USED_PERCENT {
        return None;
    }
    Some(window.used_percent / elapsed)
}

fn format_window(window: &Window, settings: &Settings, now: i64, full: bool) -> String {
    let level = threshold_level(window.used_percent, settings);
    let mut text = format!("{} {:.0}%{}", window.label, window.used_percent, marker(level));
    let projected = projected_percent(window, now)
        .filter(|p| settings.show_pace && *p >= 100.0 && window.used_percent < 100.0);
    if projected.is_some() {
        text.push_str(PACE_MARKER);
    }
    if full {
        let details: Vec<String> = [
            window.resets_at.map(|at| countdown(at, now)),
            projected.map(|p| format!("pace {p:.0}%")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !details.is_empty() {
            text.push_str(&format!(" ({})", details.join(", ")));
        }
    }
    text
}

fn is_stale(entry: &Entry, interval_secs: i64, now: i64) -> bool {
    let max_age = 3 * interval_secs;
    entry.error.is_some()
        || entry.fetched_at.is_none_or(|at| now - at > max_age)
        || entry.usage.as_ref().is_some_and(|u| u.source_note.is_some())
}

fn provider_segment(provider: &dyn UsageProvider, entry: Option<&Entry>, settings: &Settings, now: i64) -> Option<String> {
    let tag = provider.bar_label(settings);
    let Some(entry) = entry else {
        return Some(format!("{tag} …"));
    };
    if entry.absent {
        return None;
    }
    let full = settings.display_mode == DisplayMode::Full;
    let Some(usage) = &entry.usage else {
        return Some(match (&entry.error, full) {
            (Some(err), true) => format!("{tag} {err}"),
            (Some(_), false) => format!("{tag} error"),
            (None, _) => format!("{tag} …"),
        });
    };

    // A window past its reset time no longer reflects usage. Hide it until
    // the next reading arrives.
    let current = || usage.windows.iter().filter(|w| w.resets_at.is_none_or(|at| at > now));
    let windows: Vec<&Window> = match settings.display_mode {
        DisplayMode::Compact => current()
            .filter(|w| w.primary)
            .min_by_key(|w| w.duration_mins.unwrap_or(i64::MAX))
            .into_iter()
            .collect(),
        DisplayMode::Standard => current().filter(|w| w.primary).collect(),
        DisplayMode::Full => current().collect(),
    };
    let body = if windows.is_empty() {
        "…".to_owned()
    } else {
        windows
            .iter()
            .map(|w| format_window(w, settings, now, full))
            .collect::<Vec<_>>()
            .join(" ")
    };

    let stale = is_stale(entry, entry.effective_interval(provider.refresh_interval(settings)), now);
    if full {
        let mut text = format!("{} ", provider.name());
        if let Some(plan) = &usage.plan {
            text.push_str(&format!("{plan} "));
        }
        text.push_str(&body);
        if let Some(note) = &usage.source_note {
            text.push_str(&format!(" (from {note})"));
        }
        if let Some(err) = &entry.error {
            text.push_str(&format!(" (stale: {err})"));
        }
        Some(text)
    } else {
        Some(format!("{tag}{} {body}", if stale { "~" } else { "" }))
    }
}

pub fn bar_message(state: &State, settings: &Settings, now: i64) -> String {
    let segments: Vec<String> = providers::ALL
        .iter()
        .filter(|p| p.enabled(settings))
        .filter_map(|p| provider_segment(*p, state.providers.get(p.id()), settings, now))
        .collect();
    if segments.is_empty() {
        nothing_in_use(settings)
    } else {
        segments.join(" | ")
    }
}

/// What to do when no enabled provider is installed and signed in.
fn nothing_in_use(settings: &Settings) -> String {
    let names: Vec<&str> = providers::ALL
        .iter()
        .filter(|p| p.enabled(settings))
        .map(|p| p.sign_in_name())
        .collect();
    if names.is_empty() {
        "no providers enabled".into()
    } else {
        format!("sign in to {}", names.join(" or "))
    }
}

/// Text appended to the bar message when a provider has no reading because
/// its fetches fail: the errors (unless `full` mode already shows them) and
/// where the log is. It makes the message long enough for Zed to truncate it,
/// and Zed only shows the hover with the full text on truncated messages.
pub fn error_details(state: &State, settings: &Settings, log_path: Option<&str>) -> Option<String> {
    let errors: Vec<String> = providers::ALL
        .iter()
        .filter(|p| p.enabled(settings))
        .filter_map(|p| {
            let entry = state.providers.get(p.id())?;
            match (&entry.usage, &entry.error) {
                (None, Some(err)) if !entry.absent => Some(format!("{}: {err}", p.name())),
                _ => None,
            }
        })
        .collect();
    if errors.is_empty() {
        return None;
    }
    let mut parts = if settings.display_mode == DisplayMode::Full { Vec::new() } else { errors };
    if let Some(path) = log_path {
        parts.push(format!("log: {path}"));
    }
    (!parts.is_empty()).then(|| format!(" ({})", parts.join("; ")))
}

pub struct Alert {
    pub level: u8,
    pub text: String,
}

/// Records and returns alerts for windows that crossed a threshold since the
/// last alert. Call while holding the cache lock so only one server alerts.
pub fn collect_alerts(state: &mut State, settings: &Settings, now: i64) -> Vec<Alert> {
    state.alerts.retain(|_, record| record.expires_at > now);
    let mut alerts = Vec::new();
    for provider in providers::ALL {
        if !provider.enabled(settings) {
            continue;
        }
        let Some(usage) = state.providers.get(provider.id()).and_then(|e| e.usage.as_ref()) else {
            continue;
        };
        for window in &usage.windows {
            let level = threshold_level(window.used_percent, settings);
            if level == 0 {
                continue;
            }
            let key = format!(
                "{}:{}:{}",
                provider.name(),
                window.key,
                window.resets_at.unwrap_or_default()
            );
            if state.alerts.get(&key).is_some_and(|r| r.level >= level) {
                continue;
            }
            let expires_at = window.resets_at.unwrap_or(now) + ALERT_GRACE_SECS;
            state.alerts.insert(key, AlertRecord { level, expires_at });
            let mut text = format!(
                "{} {} limit is {:.0}% used",
                provider.name(),
                window.label,
                window.used_percent
            );
            if let Some(at) = window.resets_at {
                text.push_str(&format!("; resets in {}", countdown(at, now)));
            }
            text.push('.');
            alerts.push(Alert { level, text });
        }
    }
    alerts
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{FetchError, Usage};

    const NOW: i64 = 1_000_000;

    fn window(key: &str, label: &str, used: f64, mins: i64, primary: bool) -> Window {
        Window {
            key: key.into(),
            label: label.into(),
            used_percent: used,
            resets_at: Some(NOW + 3 * 3600 + 12 * 60),
            duration_mins: Some(mins),
            primary,
        }
    }

    fn state() -> State {
        let mut state = State::default();
        state.providers.entry("claude".to_owned()).or_default().record(
            "",
            Ok(Usage {
                windows: vec![
                    window("five_hour", "5h", 26.0, 300, true),
                    window("seven_day", "7d", 2.8, 10080, true),
                    window("seven_day_opus", "Opus 7d", 55.0, 10080, false),
                ],
                plan: Some("max".into()),
                source_note: None,
                recorded_at: None,
            }),
            NOW,
        );
        state.providers.entry("codex".to_owned()).or_default().record(
            "",
            Ok(Usage {
                windows: vec![
                    window("codex:primary", "5h", 81.0, 300, true),
                    window("codex:secondary", "7d", 96.0, 10080, true),
                ],
                plan: Some("plus".into()),
                source_note: None,
                recorded_at: None,
            }),
            NOW,
        );
        state
    }

    #[test]
    fn nothing_in_use_says_what_to_do() {
        let mut state = State::default();
        for id in ["claude", "codex"] {
            state.providers.entry(id.to_owned()).or_default().record("", Err(FetchError::Absent), NOW);
        }
        let mut settings = settings(DisplayMode::Standard);
        let message = bar_message(&state, &settings, NOW);
        assert_eq!(message, "sign in to Claude Code or Codex");
        assert!(format!("Usage: {message}").len() <= 50, "Zed would truncate it");
        settings.codex.common.enabled = false;
        assert_eq!(bar_message(&state, &settings, NOW), "sign in to Claude Code");
        settings.claude.common.enabled = false;
        assert_eq!(bar_message(&state, &settings, NOW), "no providers enabled");
    }

    fn settings(mode: DisplayMode) -> Settings {
        Settings {
            display_mode: mode,
            ..Settings::default()
        }
    }

    #[test]
    fn standard_fits_the_status_bar() {
        let text = bar_message(&state(), &settings(DisplayMode::Standard), NOW);
        assert_eq!(text, "C 5h 26% 7d 3% | X 5h 81%!↑ 7d 96%!!");
        assert!("Usage: ".len() + text.len() <= 50);
    }

    #[test]
    fn compact_shows_shortest_window() {
        let text = bar_message(&state(), &settings(DisplayMode::Compact), NOW);
        assert_eq!(text, "C 5h 26% | X 5h 81%!↑");
    }

    #[test]
    fn full_includes_resets_and_scoped_windows() {
        let text = bar_message(&state(), &settings(DisplayMode::Full), NOW);
        assert_eq!(
            text,
            "Claude max 5h 26% (3h12m) 7d 3% (3h12m) Opus 7d 55% (3h12m) | \
             Codex plus 5h 81%!↑ (3h12m, pace 225%) 7d 96%!! (3h12m)"
        );
    }

    #[test]
    fn errors_absence_and_staleness() {
        let mut state = state();
        let codex = state.providers.get_mut("codex").unwrap();
        codex.record("", Err(FetchError::Absent), NOW);
        let claude = state.providers.get_mut("claude").unwrap();
        claude.record("", Err(FetchError::Failed("boom".into())), NOW);
        let text = bar_message(&state, &settings(DisplayMode::Compact), NOW);
        assert_eq!(text, "C~ 5h 26%");

        let mut state = State::default();
        state
            .providers
            .entry("claude".to_owned())
            .or_default()
            .record("", Err(FetchError::Failed("token expired".into())), NOW);
        assert_eq!(
            bar_message(&state, &settings(DisplayMode::Standard), NOW),
            "C error | X …"
        );
        assert_eq!(
            bar_message(&state, &settings(DisplayMode::Full), NOW),
            "C token expired | X …"
        );
    }

    #[test]
    fn error_details_name_the_error_and_the_log() {
        let log = Some("~/.local/state/zed-plan-usage/server.log");
        let mut stale = state();
        assert_eq!(error_details(&stale, &settings(DisplayMode::Standard), log), None);
        // A reading that's merely stale keeps the bar short.
        stale.providers.get_mut("claude").unwrap().record("", Err(FetchError::Failed("boom".into())), NOW);
        assert_eq!(error_details(&stale, &settings(DisplayMode::Standard), log), None);

        let mut state = State::default();
        state
            .providers
            .entry("claude".to_owned())
            .or_default()
            .record("", Err(FetchError::Failed("token expired".into())), NOW);
        assert_eq!(
            error_details(&state, &settings(DisplayMode::Standard), log).as_deref(),
            Some(" (Claude: token expired; log: ~/.local/state/zed-plan-usage/server.log)")
        );
        // `full` mode shows the error in the bar already.
        assert_eq!(
            error_details(&state, &settings(DisplayMode::Full), log).as_deref(),
            Some(" (log: ~/.local/state/zed-plan-usage/server.log)")
        );
        assert_eq!(error_details(&state, &settings(DisplayMode::Full), None), None);
    }

    #[test]
    fn alerts_fire_once_per_level() {
        let mut state = state();
        let s = settings(DisplayMode::Standard);
        let alerts = collect_alerts(&mut state, &s, NOW);
        let levels: Vec<_> = alerts.iter().map(|a| a.level).collect();
        assert_eq!(levels, [1, 2]);
        assert_eq!(alerts[0].text, "Codex 5h limit is 81% used; resets in 3h12m.");
        assert!(collect_alerts(&mut state, &s, NOW + 60).is_empty());

        // Escalating from warning to error alerts again.
        let codex = state.providers.get_mut("codex").unwrap();
        codex.usage.as_mut().unwrap().windows[0].used_percent = 97.0;
        assert_eq!(collect_alerts(&mut state, &s, NOW + 120).len(), 1);
    }

    #[test]
    fn hides_windows_past_their_reset() {
        let s = settings(DisplayMode::Standard);
        let later = NOW + 4 * 3600;
        assert_eq!(bar_message(&state(), &s, later), "C~ … | X~ …");
    }

    #[test]
    fn countdowns() {
        assert_eq!(countdown(NOW + 45 * 60, NOW), "45m");
        assert_eq!(countdown(NOW + 3 * 3600 + 5 * 60, NOW), "3h05m");
        assert_eq!(countdown(NOW + 6 * 86400 + 3600, NOW), "6d1h");
        assert_eq!(countdown(NOW - 1, NOW), "now");
    }

    #[test]
    fn label_setting_replaces_the_tag() {
        let mut state = State::default();
        state.providers.entry("claude".to_owned()).or_default().record(
            "s",
            Ok(Usage { windows: vec![window("five_hour", "5h", 26.0, 300, true)], ..Usage::default() }),
            NOW,
        );
        let mut settings = Settings::default();
        settings.codex.common.enabled = false;
        settings.claude.common.label = "Cl".into();
        assert_eq!(bar_message(&state, &settings, NOW), "Cl 5h 26%");
        settings.claude.common.label = "  ".into();
        assert_eq!(bar_message(&state, &settings, NOW), "C 5h 26%");
    }

    /// A window `elapsed` of the way through, with `used` percent used.
    fn paced(used: f64, elapsed: f64) -> Window {
        let mins = 10080;
        let left = ((1.0 - elapsed) * (mins * 60) as f64) as i64;
        Window { resets_at: Some(NOW + left), ..window("seven_day", "7d", used, mins, true) }
    }

    #[test]
    fn pace_projection() {
        assert_eq!(projected_percent(&paced(60.0, 0.4), NOW).map(|p| p.round()), Some(150.0));
        assert_eq!(projected_percent(&paced(20.0, 0.5), NOW).map(|p| p.round()), Some(40.0));
        // Too early in the window, or too little used, to judge.
        assert_eq!(projected_percent(&paced(9.0, 0.05), NOW), None);
        assert_eq!(projected_percent(&paced(5.0, 0.3), NOW), None);
        // No length or reset time: nothing to compare against.
        assert_eq!(projected_percent(&Window { duration_mins: None, ..paced(60.0, 0.4) }, NOW), None);
    }

    #[test]
    fn pace_marker() {
        let settings = Settings::default();
        assert_eq!(format_window(&paced(60.0, 0.4), &settings, NOW, false), "7d 60%↑");
        assert_eq!(format_window(&paced(20.0, 0.5), &settings, NOW, false), "7d 20%");
        assert!(format_window(&paced(60.0, 0.4), &settings, NOW, true).ends_with(", pace 150%)"));
        // Already at the limit: the threshold marker says enough.
        assert_eq!(format_window(&paced(100.0, 0.4), &settings, NOW, false), "7d 100%!!");
        let off = Settings { show_pace: false, ..Settings::default() };
        assert_eq!(format_window(&paced(60.0, 0.4), &off, NOW, false), "7d 60%");
    }
}
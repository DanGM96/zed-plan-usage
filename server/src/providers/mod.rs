//! The usage sources: Claude, Codex, and the ChatGPT sign-in Zed keeps for
//! people who don't use the Codex CLI.
//!
//! To add a provider:
//!
//! 1. Write a module here with a unit struct that implements
//!    [`UsageProvider`]. Its `fetch` turns whatever the service reports into
//!    [`Usage`] windows.
//! 2. Add it to [`ALL`], in the order it should appear in the status bar.
//! 3. Give it a settings struct in `settings.rs` that flattens
//!    `ProviderSettings`, and return that from `common`.
//!
//! The poller, shared cache, back-off, alerts, and status bar text work from
//! the trait alone.

pub mod claude;
pub mod codex;
pub mod zed_chatgpt;

use std::collections::HashMap;

use crate::settings::{MAX_INTERVAL_SECS, MIN_INTERVAL_SECS, ProviderSettings, Settings};
use crate::tools::Tool;
use crate::usage::{Fetched, Usage};

pub trait UsageProvider: Sync {
    /// Stable identifier: the key in the shared cache and in log lines.
    /// Never change it, or cached readings are lost.
    fn id(&self) -> &'static str;

    /// Name for logs, alerts, and `full` mode, e.g. `Claude`.
    fn name(&self) -> &'static str;

    /// What to sign in to, for when no provider is in use.
    fn sign_in_name(&self) -> &'static str {
        self.name()
    }

    /// Default tag for the status bar, e.g. `C`. Keep it short and unique.
    fn label(&self) -> &'static str;

    /// The settings every provider has, from this provider's own settings.
    fn common<'a>(&self, settings: &'a Settings) -> &'a ProviderSettings;

    fn enabled(&self, settings: &Settings) -> bool {
        self.common(settings).enabled
    }

    /// The tag shown in the status bar: the `label` setting, or the default.
    fn bar_label<'a>(&self, settings: &'a Settings) -> &'a str {
        let label = self.common(settings).label.trim();
        if label.is_empty() { self.label() } else { label }
    }

    /// Seconds between fetches: the provider's own setting, or the global one.
    fn refresh_interval(&self, settings: &Settings) -> i64 {
        let secs = self
            .common(settings)
            .refresh_interval_seconds
            .unwrap_or(settings.refresh_interval_seconds);
        secs.clamp(MIN_INTERVAL_SECS, MAX_INTERVAL_SECS) as i64
    }

    /// Finds the provider's CLI and credentials for this poll. Runs on every
    /// poll, so it should only look at the file system and settings.
    fn locate(&self, settings: &Settings) -> Location;

    /// Fetches current usage. Runs at most once per refresh interval across
    /// all servers, while holding the shared cache lock.
    fn fetch(&self, settings: &Settings, location: &Location, ctx: &mut FetchContext) -> Fetched;

    /// How the log describes a fetch that ran a helper process, e.g.
    /// `after running claude /usage`.
    fn helper_note(&self) -> &'static str {
        "after running a helper"
    }
}

/// Where a provider's CLI and account data were found.
pub struct Location {
    /// Logged when it changes, e.g. which binary and directory are used.
    pub description: String,
    /// Identifies the account's data. When it changes, the cached reading is
    /// discarded. Leave out anything that differs between projects without
    /// changing the account, such as the binary's path.
    pub source: String,
    /// The CLI, for providers that use one.
    pub tool: Option<Tool>,
}

/// What a fetch may use besides settings and location.
pub struct FetchContext<'a> {
    /// The last reading, if any.
    pub previous: Option<&'a Usage>,
    /// The last fetches found that the provider isn't in use.
    pub was_absent: bool,
    /// False while a helper process ran recently (see
    /// `usage::HELPER_MIN_INTERVAL_SECS`). Providers should then skip
    /// starting one.
    pub helper_allowed: bool,
    versions: &'a mut HashMap<String, String>,
}

impl<'a> FetchContext<'a> {
    pub fn new(
        previous: Option<&'a Usage>,
        was_absent: bool,
        helper_allowed: bool,
        versions: &'a mut HashMap<String, String>,
    ) -> Self {
        FetchContext { previous, was_absent, helper_allowed, versions }
    }

    /// `binary`'s version from `lookup`, run once per binary for the life of
    /// the server.
    pub fn cli_version(&mut self, binary: &str, lookup: fn(&str) -> String) -> String {
        self.versions
            .entry(binary.to_owned())
            .or_insert_with(|| lookup(binary))
            .clone()
    }
}

/// Every provider, in status bar order.
pub static ALL: &[&dyn UsageProvider] = &[&claude::Claude, &codex::Codex];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_labels_are_unique() {
        for (i, a) in ALL.iter().enumerate() {
            for b in &ALL[i + 1..] {
                assert_ne!(a.id(), b.id());
                assert_ne!(a.label(), b.label());
            }
        }
    }
}

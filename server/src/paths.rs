//! Directories this server reads and writes, following each OS's conventions
//! and, for Zed's own directories, the rules in Zed's `paths` crate.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub fn home_dir() -> PathBuf {
    std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"))
}

/// Expands a leading `~/` (or `~\` on Windows) to the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    let rest = path
        .strip_prefix("~/")
        .or_else(|| if cfg!(windows) { path.strip_prefix("~\\") } else { None });
    match rest {
        Some(rest) => home_dir().join(rest),
        None => PathBuf::from(path),
    }
}

/// A path for showing to people, with the home directory shortened to `~`
/// outside Windows.
pub fn display(path: &Path) -> String {
    if !cfg!(windows)
        && let Ok(rest) = path.strip_prefix(home_dir())
    {
        return Path::new("~").join(rest).display().to_string();
    }
    path.display().to_string()
}

/// An absolute directory from an environment variable. Relative values are
/// ignored, as the XDG spec requires.
pub fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Zed's data directory, where it installs agents from its registry.
pub fn zed_data_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library").join("Application Support").join("Zed")
    } else if cfg!(windows) {
        local_app_data().join("Zed")
    } else {
        // Zed in a Flatpak keeps using the host's directories.
        env_dir("FLATPAK_XDG_DATA_HOME")
            .or_else(|| env_dir("XDG_DATA_HOME"))
            .unwrap_or_else(|| home_dir().join(".local").join("share"))
            .join("zed")
    }
}

/// Zed's config directory, holding `settings.json`.
pub fn zed_config_dir() -> PathBuf {
    if cfg!(windows) {
        env_dir("APPDATA")
            .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"))
            .join("Zed")
    } else if cfg!(target_os = "macos") {
        home_dir().join(".config").join("zed")
    } else {
        env_dir("FLATPAK_XDG_CONFIG_HOME")
            .or_else(|| env_dir("XDG_CONFIG_HOME"))
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("zed")
    }
}

const APP_DIR: &str = "zed-plan-usage";

/// The directory Zed gives the extension, passed as `--data-dir`. When set,
/// the cache and the log live inside it instead of the OS's directories.
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Reads `--data-dir <dir>` from the command line. Call once, before using
/// `cache_dir` or `log_dir`.
pub fn init_data_dir(args: impl IntoIterator<Item = String>) {
    if let Some(dir) = parse_data_dir(args) {
        let _ = DATA_DIR.set(dir);
    }
}

/// The absolute path after `--data-dir`, or in `--data-dir=<dir>`. Other
/// arguments are ignored.
fn parse_data_dir(args: impl IntoIterator<Item = String>) -> Option<PathBuf> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let value = match arg.strip_prefix("--data-dir=") {
            Some(value) => Some(value.to_owned()),
            None if arg == "--data-dir" => args.next(),
            None => continue,
        };
        return value.map(PathBuf::from).filter(|dir| dir.is_absolute());
    }
    None
}

/// Where the servers keep their shared state.
pub fn cache_dir() -> PathBuf {
    if let Some(dir) = DATA_DIR.get() {
        dir.join("cache")
    } else if cfg!(windows) {
        local_app_data().join(APP_DIR).join("cache")
    } else if cfg!(target_os = "macos") {
        home_dir().join("Library").join("Caches").join(APP_DIR)
    } else {
        env_dir("XDG_CACHE_HOME")
            .unwrap_or_else(|| home_dir().join(".cache"))
            .join(APP_DIR)
    }
}

/// Where the servers write their log.
pub fn log_dir() -> PathBuf {
    if let Some(dir) = DATA_DIR.get() {
        dir.join("logs")
    } else if cfg!(windows) {
        local_app_data().join(APP_DIR).join("logs")
    } else if cfg!(target_os = "macos") {
        home_dir().join("Library").join("Logs").join(APP_DIR)
    } else {
        env_dir("XDG_STATE_HOME")
            .unwrap_or_else(|| home_dir().join(".local").join("state"))
            .join(APP_DIR)
    }
}

fn local_app_data() -> PathBuf {
    env_dir("LOCALAPPDATA").unwrap_or_else(|| home_dir().join("AppData").join("Local"))
}

/// The newest entry in `dir` whose name starts with `prefix`, by
/// modification time.
pub fn newest_entry(dir: &Path, prefix: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .max_by_key(|entry| entry.metadata().and_then(|m| m.modified()).ok())
        .map(|entry| entry.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_home() {
        assert_eq!(expand_home("~/x"), home_dir().join("x"));
        assert_eq!(expand_home("/abs/x"), PathBuf::from("/abs/x"));
        assert_eq!(expand_home("~user/x"), PathBuf::from("~user/x"));
    }

    #[test]
    fn data_dir_argument() {
        let dir = home_dir().join("work");
        let parse = |args: &[&str]| parse_data_dir(args.iter().map(|a| a.to_string()));
        let text = dir.display().to_string();
        assert_eq!(parse(&["--data-dir", &text]), Some(dir.clone()));
        assert_eq!(parse(&["--verbose", &format!("--data-dir={text}")]), Some(dir));
        assert_eq!(parse(&["--data-dir", "relative"]), None);
        assert_eq!(parse(&["--data-dir"]), None);
        assert_eq!(parse(&[]), None);
    }
}

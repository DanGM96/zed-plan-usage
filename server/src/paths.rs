//! Directories this server reads and writes, following each OS's conventions
//! and, for Zed's own directories, the rules in Zed's `paths` crate.

use std::path::{Path, PathBuf};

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
        env_dir("LOCALAPPDATA")
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"))
            .join("Zed")
    } else {
        // Zed in a Flatpak keeps using the host's directories.
        env_dir("FLATPAK_XDG_DATA_HOME")
            .or_else(|| env_dir("XDG_DATA_HOME"))
            .unwrap_or_else(|| home_dir().join(".local").join("share"))
            .join("zed")
    }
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
}

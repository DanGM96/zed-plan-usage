use std::fs;

use zed_extension_api::{
    self as zed, Architecture, DownloadedFileType, GithubReleaseOptions, LanguageServerId,
    LanguageServerInstallationStatus, Os, Result, settings::LspSettings,
};

const SERVER_NAME: &str = "plan-usage";
const BINARY_NAME: &str = "zed-plan-usage-server";
const REPOSITORY: &str = "DanGM96/zed-plan-usage";

#[derive(Default)]
struct PlanUsageExtension {
    /// The downloaded server, once found or downloaded in this session.
    downloaded: Option<String>,
}

impl PlanUsageExtension {
    fn server_settings(worktree: &zed::Worktree) -> Option<zed::serde_json::Value> {
        LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|settings| settings.settings)
    }

    /// The server from the latest GitHub release, downloaded into the
    /// extension's work directory. Without network access, an earlier
    /// download is used.
    fn downloaded_server(&mut self, id: &LanguageServerId) -> Result<String> {
        if let Some(path) = &self.downloaded
            && fs::metadata(path).is_ok_and(|m| m.is_file())
        {
            return Ok(path.clone());
        }
        let (os, arch) = zed::current_platform();
        let (target, file_type, exe) = release_target(os, arch)?;

        zed::set_language_server_installation_status(
            id,
            &LanguageServerInstallationStatus::CheckingForUpdate,
        );
        let release = match zed::latest_github_release(
            REPOSITORY,
            GithubReleaseOptions { require_assets: true, pre_release: false },
        ) {
            Ok(release) => release,
            Err(err) => {
                zed::set_language_server_installation_status(id, &LanguageServerInstallationStatus::None);
                return previous_download(exe).ok_or(err);
            }
        };

        let archive = match file_type {
            DownloadedFileType::Zip => format!("{BINARY_NAME}-{target}.zip"),
            _ => format!("{BINARY_NAME}-{target}.tar.gz"),
        };
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name == archive)
            .ok_or_else(|| format!("release {} has no {archive}", release.version))?;

        let version_dir = format!("{BINARY_NAME}-{}", release.version);
        let binary = format!("{version_dir}/{BINARY_NAME}{exe}");
        if !fs::metadata(&binary).is_ok_and(|m| m.is_file()) {
            zed::set_language_server_installation_status(
                id,
                &LanguageServerInstallationStatus::Downloading,
            );
            if let Err(err) = zed::download_file(&asset.download_url, &version_dir, file_type) {
                zed::set_language_server_installation_status(
                    id,
                    &LanguageServerInstallationStatus::Failed(err.clone()),
                );
                return Err(format!("can't download {archive}: {err}"));
            }
            zed::make_file_executable(&binary)?;
            remove_other_versions(&version_dir);
        }
        zed::set_language_server_installation_status(id, &LanguageServerInstallationStatus::None);
        self.downloaded = Some(binary.clone());
        Ok(binary)
    }
}

/// The release archive's target triple, archive type, and executable suffix
/// for this machine.
fn release_target(os: Os, arch: Architecture) -> Result<(&'static str, DownloadedFileType, &'static str)> {
    Ok(match (os, arch) {
        (Os::Mac, Architecture::Aarch64) => ("aarch64-apple-darwin", DownloadedFileType::GzipTar, ""),
        (Os::Mac, Architecture::X8664) => ("x86_64-apple-darwin", DownloadedFileType::GzipTar, ""),
        (Os::Linux, Architecture::Aarch64) => ("aarch64-unknown-linux-musl", DownloadedFileType::GzipTar, ""),
        (Os::Linux, Architecture::X8664) => ("x86_64-unknown-linux-musl", DownloadedFileType::GzipTar, ""),
        (Os::Windows, Architecture::Aarch64) => ("aarch64-pc-windows-msvc", DownloadedFileType::Zip, ".exe"),
        (Os::Windows, Architecture::X8664) => ("x86_64-pc-windows-msvc", DownloadedFileType::Zip, ".exe"),
        (_, Architecture::X86) => return Err("32-bit x86 has no prebuilt server".into()),
    })
}

/// The newest server downloaded before, for when GitHub can't be reached.
fn previous_download(exe: &str) -> Option<String> {
    let mut dirs: Vec<String> = fs::read_dir(".")
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(&format!("{BINARY_NAME}-")))
        .collect();
    dirs.sort();
    dirs.into_iter()
        .rev()
        .map(|dir| format!("{dir}/{BINARY_NAME}{exe}"))
        .find(|binary| fs::metadata(binary).is_ok_and(|m| m.is_file()))
}

/// The extension's work directory as a host path. Zed sets `PWD` to it.
fn work_dir() -> Option<String> {
    std::env::var("PWD")
        .ok()
        .or_else(|| std::env::current_dir().ok().map(|dir| dir.to_string_lossy().into_owned()))
        .filter(|dir| !dir.is_empty() && dir != "/")
}

fn remove_other_versions(keep: &str) {
    let Ok(entries) = fs::read_dir(".") else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{BINARY_NAME}-")) && name != keep {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl zed::Extension for PlanUsageExtension {
    fn new() -> Self {
        PlanUsageExtension::default()
    }

    fn language_server_command(
        &mut self,
        language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let binary = LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|settings| settings.binary);
        let mut env = worktree.shell_env();

        let configured_path = binary.as_ref().and_then(|b| b.path.clone());
        let mut args = binary
            .as_ref()
            .and_then(|b| b.arguments.clone())
            .unwrap_or_default();
        // Keep the server's cache and log in the directory Zed gives this
        // extension.
        if let Some(dir) = work_dir() {
            args.extend(["--data-dir".to_owned(), dir]);
        }
        if let Some(extra_env) = binary.and_then(|b| b.env) {
            env.extend(extra_env);
        }

        // A configured path, then a server on PATH (e.g. from
        // `cargo install`), then the latest release.
        let command = match configured_path.or_else(|| worktree.which(BINARY_NAME)) {
            Some(path) => path,
            None => self.downloaded_server(language_server_id).map_err(|err| {
                format!(
                    "{err}. Install {BINARY_NAME} with `cargo install --path server` \
                     from the zed-plan-usage repository, or set \
                     lsp.{SERVER_NAME}.binary.path in your Zed settings."
                )
            })?,
        };

        Ok(zed::Command { command, args, env })
    }

    fn language_server_initialization_options(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<zed::serde_json::Value>> {
        Ok(Self::server_settings(worktree))
    }

    fn language_server_workspace_configuration(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<Option<zed::serde_json::Value>> {
        Ok(Self::server_settings(worktree))
    }
}

zed::register_extension!(PlanUsageExtension);

use zed_extension_api::{self as zed, LanguageServerId, Result, settings::LspSettings};

const SERVER_NAME: &str = "plan-usage";
const BINARY_NAME: &str = "zed-plan-usage-server";

struct PlanUsageExtension;

impl PlanUsageExtension {
    fn server_settings(worktree: &zed::Worktree) -> Option<zed::serde_json::Value> {
        LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|settings| settings.settings)
    }
}

impl zed::Extension for PlanUsageExtension {
    fn new() -> Self {
        PlanUsageExtension
    }

    fn language_server_command(
        &mut self,
        _language_server_id: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let binary = LspSettings::for_worktree(SERVER_NAME, worktree)
            .ok()
            .and_then(|settings| settings.binary);
        let mut env = worktree.shell_env();

        let configured_path = binary.as_ref().and_then(|b| b.path.clone());
        let args = binary
            .as_ref()
            .and_then(|b| b.arguments.clone())
            .unwrap_or_default();
        if let Some(extra_env) = binary.and_then(|b| b.env) {
            env.extend(extra_env);
        }

        let command = configured_path
            .or_else(|| worktree.which(BINARY_NAME))
            .ok_or_else(|| {
                format!(
                    "{BINARY_NAME} not found on PATH. Build it with \
                     `cargo install --path server` from the zed-plan-usage directory, \
                     or set lsp.{SERVER_NAME}.binary.path in your Zed settings."
                )
            })?;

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

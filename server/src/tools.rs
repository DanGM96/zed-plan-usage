//! Where each CLI and its credentials live.
//!
//! The server reads the same credentials and runs the same CLIs as Zed's
//! agents. Each value comes from the first source that sets it:
//!
//! 1. this server's own settings (`lsp.plan-usage.settings`),
//! 2. the `env` Zed gives the agent, under `agent_servers.<id>.env` in Zed's
//!    settings (`claude-acp` or `claude`, `codex-acp` or `codex`),
//! 3. this server's environment, which comes from the project's shell,
//! 4. the CLI's default.
//!
//! The variables are the ones the CLIs and Zed's adapters read:
//! `CLAUDE_CONFIG_DIR` (Claude Code's config directory, holding
//! `.credentials.json`), `CLAUDE_CODE_EXECUTABLE` (the `claude` binary
//! `claude-acp` runs), `CODEX_HOME` (Codex's home, holding `auth.json`), and
//! `CODEX_PATH` (the `codex` binary `codex-acp` runs).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

use serde_json::Value;

use crate::settings::{ClaudeSettings, CodexSettings};

const CLAUDE_AGENT_IDS: [&str; 2] = ["claude-acp", "claude"];
const CODEX_AGENT_IDS: [&str; 2] = ["codex-acp", "codex"];

/// A CLI and its data directory, with where each came from.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub binary: String,
    pub dir: PathBuf,
    /// Set when the directory isn't the default. Pass it to the CLI's
    /// processes so they renew the token in the same place.
    pub dir_env: Option<(&'static str, PathBuf)>,
    /// e.g. `binary claude (default), dir ~/.claude (default)`.
    pub description: String,
}

impl Tool {
    pub fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(&self.binary);
        if let Some((var, value)) = &self.dir_env {
            command.env(var, value);
        }
        command
    }
}

pub fn claude(settings: &ClaudeSettings) -> Tool {
    let agent_env = zed_agent_env(&CLAUDE_AGENT_IDS);
    resolve(
        &settings.binary,
        "claude.binary",
        "CLAUDE_CODE_EXECUTABLE",
        "claude",
        "CLAUDE_CONFIG_DIR",
        crate::home_dir().join(".claude"),
        &agent_env,
    )
}

pub fn codex(settings: &CodexSettings) -> Tool {
    let agent_env = zed_agent_env(&CODEX_AGENT_IDS);
    resolve(
        &settings.binary,
        "codex.binary",
        "CODEX_PATH",
        "codex",
        "CODEX_HOME",
        crate::home_dir().join(".codex"),
        &agent_env,
    )
}

/// A variable's value and where it came from.
fn lookup(var: &str, agent_env: &AgentEnv) -> Option<(String, String)> {
    if let Some((id, value)) = agent_env.get(var) {
        return Some((value.clone(), format!("{var} in agent_servers.{id}")));
    }
    std::env::var(var)
        .ok()
        .filter(|v| !v.is_empty())
        .map(|value| (value, format!("${var}")))
}

fn resolve(
    binary_setting: &str,
    setting_name: &str,
    binary_var: &str,
    default_binary: &str,
    dir_var: &'static str,
    default_dir: PathBuf,
    agent_env: &AgentEnv,
) -> Tool {
    let (binary, binary_source) = if !binary_setting.is_empty() {
        (binary_setting.to_owned(), setting_name.to_owned())
    } else if let Some(found) = lookup(binary_var, agent_env) {
        found
    } else {
        (default_binary.to_owned(), "default".to_owned())
    };
    let (dir, dir_env, dir_source) = match lookup(dir_var, agent_env) {
        Some((value, source)) => {
            let dir = crate::expand_home(&value);
            (dir.clone(), Some((dir_var, dir)), source)
        }
        None => (default_dir, None, "default".to_owned()),
    };
    Tool {
        binary: crate::expand_home(&binary).display().to_string(),
        description: format!("binary {binary} ({binary_source}), dir {} ({dir_source})", dir.display()),
        dir,
        dir_env,
    }
}

/// Variables from `agent_servers.<id>.env`, with the id they came from.
type AgentEnv = HashMap<String, (String, String)>;

/// Reads the `env` of the first listed agent that has one in Zed's settings.
fn zed_agent_env(ids: &[&str]) -> AgentEnv {
    let settings = zed_settings();
    let agents = &settings["agent_servers"];
    for id in ids {
        if let Some(env) = agents[*id]["env"].as_object() {
            return env
                .iter()
                .filter_map(|(k, v)| v.as_str().filter(|v| !v.is_empty()).map(|v| (k.clone(), (id.to_string(), v.to_owned()))))
                .collect();
        }
    }
    AgentEnv::new()
}

fn zed_settings_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::home_dir().join(".config"))
        .join("zed")
        .join("settings.json")
}

/// Zed's user settings, re-read only when the file changes.
fn zed_settings() -> Value {
    static CACHE: Mutex<Option<(PathBuf, Option<SystemTime>, Value)>> = Mutex::new(None);
    let path = zed_settings_path();
    let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_path, cached_mtime, value)) = cache.as_ref()
        && *cached_path == path
        && *cached_mtime == mtime
    {
        return value.clone();
    }
    let value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&strip_jsonc(&text)).unwrap_or_else(|err| {
            crate::logging::warn(&format!("can't parse {}: {err}", path.display()));
            Value::Null
        }),
        Err(_) => Value::Null,
    };
    *cache = Some((path, mtime, value.clone()));
    value
}

/// Turns Zed's JSON-with-comments into JSON: drops `//` and `/* */`
/// comments and trailing commas, leaving strings untouched.
fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = '\0';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            (',', _) => {
                // Drop the comma if only whitespace or comments separate it
                // from a closing bracket.
                let rest: String = chars.clone().collect();
                let next = strip_leading_trivia(&rest);
                if !(next.starts_with('}') || next.starts_with(']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

fn strip_leading_trivia(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("//") {
            s = rest.split_once('\n').map_or("", |(_, after)| after);
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, after)| after);
        } else {
            return s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_and_trailing_commas() {
        let text = r#"{
  // a comment with "quotes", and a comma,
  "url": "http://example.com/a//b", /* block */
  "list": [1, 2, /* x */ ],
  "s": "comma, then brace }",
}"#;
        let value: Value = serde_json::from_str(&strip_jsonc(text)).unwrap();
        assert_eq!(value["url"], "http://example.com/a//b");
        assert_eq!(value["list"], serde_json::json!([1, 2]));
        assert_eq!(value["s"], "comma, then brace }");
    }

    fn agent_env(pairs: &[(&str, &str)]) -> AgentEnv {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), ("codex-acp".to_string(), v.to_string())))
            .collect()
    }

    #[test]
    fn resolution_order() {
        let default_dir = PathBuf::from("/home/u/.codex");
        // Defaults.
        let tool = resolve("", "codex.binary", "PLAN_USAGE_TEST_UNSET_BIN", "codex", "PLAN_USAGE_TEST_UNSET_DIR", default_dir.clone(), &AgentEnv::new());
        assert_eq!((tool.binary.as_str(), tool.dir_env.is_none()), ("codex", true));

        // The agent's env beats the default.
        let env = agent_env(&[("PLAN_USAGE_TEST_UNSET_BIN", "/opt/codex"), ("PLAN_USAGE_TEST_UNSET_DIR", "/data/codex")]);
        let tool = resolve("", "codex.binary", "PLAN_USAGE_TEST_UNSET_BIN", "codex", "PLAN_USAGE_TEST_UNSET_DIR", default_dir.clone(), &env);
        assert_eq!(tool.binary, "/opt/codex");
        assert_eq!(tool.dir, PathBuf::from("/data/codex"));
        assert_eq!(tool.dir_env, Some(("PLAN_USAGE_TEST_UNSET_DIR", PathBuf::from("/data/codex"))));
        assert!(tool.description.contains("in agent_servers.codex-acp"), "{}", tool.description);

        // The server's own setting beats everything.
        let tool = resolve("/usr/bin/codex", "codex.binary", "PLAN_USAGE_TEST_UNSET_BIN", "codex", "PLAN_USAGE_TEST_UNSET_DIR", default_dir, &env);
        assert_eq!(tool.binary, "/usr/bin/codex");
    }
}

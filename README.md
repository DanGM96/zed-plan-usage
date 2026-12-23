# Zed plan usage

Shows how much of your Claude and Codex plan limits you have used in Zed's
bottom status bar, for example:

```
Usage: C 5h 35% 7d 4% | X 7d 23%
```

`C` is Claude and `X` is Codex. Each window shows its length (`5h`, `7d`) and
the share used. The data sources match the VS Code extension
[claude-codex-usage](https://github.com/jun1485/claude-codex-usage).

## How it works

Zed extensions can't add UI to the status bar, title bar, or agent panel. Zed
does show language-server progress in the status bar, so this project has two
parts:

- `extension/` is a Zed extension that registers a language server called
  `plan-usage` for many languages.
- `server/` is that language server, a native binary named
  `zed-plan-usage-server`. It keeps one progress item open and updates its text
  with the current usage.

The server reads usage from these sources:

- **Claude** uses Anthropic's undocumented OAuth usage endpoint with Claude
  Code's token. On macOS, Claude Code keeps it in the Keychain, and the server
  reads it through Apple's `security` tool, which Claude Code also uses, so no
  prompt appears. Elsewhere it's in `~/.claude/.credentials.json`. The server never renews the token itself,
  because rotating it outside Claude Code could sign Claude Code out. When
  the token is expired or rejected, the server runs Claude Code's own
  `claude -p "/usage"` command. That command calls no model and uses no
  tokens, but Claude Code renews its token before running it. The server then
  retries with the new token. This runs at most once every 20 minutes.
  Renewal can't extend the sign-in itself: Claude Code warns when it will end,
  and after that you need to run `claude auth login`.
- **Codex** uses ChatGPT's usage endpoint (`/wham/usage`), the same request
  Codex makes, with the token Codex stores in `~/.codex/auth.json` (or
  `$CODEX_HOME/auth.json`). When Codex's `cli_auth_credentials_store` is
  `keyring` or `auto`, the server reads the token from Secret Service on Linux
  instead. On macOS, Codex's Keychain item only lets Codex read it without a
  prompt, and on Windows Codex encrypts it into a file. In both cases the
  server asks `codex app-server` for usage. It also honours `chatgpt_base_url` in Codex's
  `config.toml`. The server never renews this token either. When it's missing,
  expired, or rejected, the server starts `codex app-server` once and asks
  Codex to renew it, so you never need to run anything by hand. The
  app-server runs at most once every 20 minutes. If both fail, the server
  falls back to the newest `rate_limits` record that Codex writes to
  `~/.codex/sessions` after each turn.
- **Zed's ChatGPT sign-in:** Zed's ChatGPT Subscription provider keeps its own
  token in the system credential store. It's the same account login Codex
  uses, so when the Codex CLI's token is missing or unusable, the server reads
  Zed's token and makes the same usage request. People who only sign in
  through Zed get Codex usage without installing the Codex CLI. The server
  never renews this token, since Zed renews it whenever it uses ChatGPT.
  - Linux and BSD: Secret Service (GNOME Keyring, KDE Wallet, KeePassXC). A
    locked keyring is skipped rather than show a password prompt.
  - Windows: Credential Manager.
  - macOS: the Keychain only lets Zed read the item without asking, so this is
    off by default. Turn on `codex.use_zed_sign_in` and macOS asks once
    whether to allow it; choose "Always Allow". If you deny it, the server
    stops asking until it restarts.

### Which CLIs and credentials

The server reads the same credentials and runs the same CLIs as Zed's agents,
using the variables those tools read:

| Variable | Read by | Used here for |
| --- | --- | --- |
| `CLAUDE_CONFIG_DIR` | Claude Code | Claude's config directory, holding `.credentials.json` (default `~/.claude`) |
| `CLAUDE_CODE_EXECUTABLE` | Zed's `claude-acp` agent | The `claude` command used to renew the token (default `claude`) |
| `CODEX_HOME` | Codex | Codex's home, holding `auth.json` and `sessions/` (default `~/.codex`) |
| `CODEX_PATH` | Zed's `codex-acp` agent | The `codex` command used to start `codex app-server` (default `codex`) |

Each value comes from the first of these that sets it:

1. this server's settings (`claude.binary`, `claude.credentials_path`,
   `codex.binary`, `codex.sessions_path`)
2. the `env` of the agent in Zed's settings, under `agent_servers.claude-acp`
   (or `claude`) and `agent_servers.codex-acp` (or `codex`)
3. the environment of the project's shell
4. the default. For the commands, that's `claude` or `codex` on `PATH`, or
   else the copy Zed installed with its agent: Zed's Claude Agent ships a
   `claude` binary, and the npm package Zed's Codex agent runs includes
   `codex`. People who only use Zed's agents still get token renewal.

When a config directory isn't the default, the renewal commands get it too,
so each CLI renews the token where the server reads it. The log records where
each value came from, e.g. `Codex: binary /usr/bin/codex (CODEX_PATH in
agent_servers.codex-acp), dir /home/me/.codex (default)`.

Zed starts one server per open project. The servers share state in a cache
directory, so each provider is fetched once per refresh interval no matter how
many windows are open. The server finds Zed's own settings where Zed keeps
them, including in a Flatpak.

| OS | Shared state | Log |
| --- | --- | --- |
| Linux | `~/.cache/zed-plan-usage/` (or `$XDG_CACHE_HOME`) | `~/.local/state/zed-plan-usage/` (or `$XDG_STATE_HOME`) |
| macOS | `~/Library/Caches/zed-plan-usage/` | `~/Library/Logs/zed-plan-usage/` |
| Windows | `%LOCALAPPDATA%\zed-plan-usage\cache\` | `%LOCALAPPDATA%\zed-plan-usage\logs\` |

## Install

1. Clone this repository. In Zed, run `zed: install dev extension` and select
   the `extension/` directory. Zed compiles it, which requires Rust installed
   through rustup.

2. Open any file in a supported language. The first time, the extension
   downloads the server for your platform from the
   [latest release](https://github.com/DanGM96/zed-plan-usage/releases/latest).
   The indicator appears in the bottom bar after the first fetch.

Releases include servers for Linux (x86-64 and ARM64, statically linked),
macOS (Intel and Apple silicon), and Windows (x86-64 and ARM64).

The extension uses the first server it finds:

1. `lsp.plan-usage.binary.path` in your Zed settings
2. `zed-plan-usage-server` on the `PATH` of the shell Zed uses, e.g. after
   `cargo install --path server`
3. the download from the latest release, which it keeps for offline use

## Settings

Add these to your Zed `settings.json`. Every key is optional, and the values
shown are the defaults. Changes apply without restarting Zed.

```json
"lsp": {
  "plan-usage": {
    "settings": {
      "refresh_interval_seconds": 60,
      "display_mode": "standard",
      "warning_threshold": 80,
      "error_threshold": 95,
      "alerts": true,
      "show_pace": true,
      "log_level": "info",
      "claude": {
        "enabled": true,
        "refresh_interval_seconds": null,
        "label": "",
        "credentials_path": "",
        "binary": "",
        "renew": true
      },
      "codex": {
        "enabled": true,
        "refresh_interval_seconds": null,
        "label": "",
        "binary": "",
        "sessions_path": "",
        "use_zed_sign_in": true,
        "use_app_server": true
      }
    }
  }
}
```

| Setting | Meaning |
| --- | --- |
| `refresh_interval_seconds` | How often each provider is fetched. The minimum is 30. When a provider keeps answering HTTP 429, the server doubles its interval each time, up to 16 times or 30 minutes, and undoes one doubling for each hour without a 429. |
| `<provider>.enabled` | Show this provider. Providers that aren't installed or signed in hide themselves anyway. |
| `<provider>.refresh_interval_seconds` | Fetch this provider at its own interval instead. `null` uses the global one. |
| `<provider>.label` | The provider's tag in the status bar. Empty uses the default: `C` for Claude, `X` for Codex. |
| `display_mode` | `compact` shows the shortest window per provider. `standard` shows every main window. `full` adds the plan, reset countdowns, and per-model weekly limits. |
| `warning_threshold`, `error_threshold` | Percentages at which a window gets a `!` or `!!` marker and, if `alerts` is on, a Zed notification. Each alert fires once per window per reset period. |
| `alerts` | Show a notification when a window crosses a threshold. |
| `show_pace` | Mark windows with `↑` when usage so far is on track to pass 100% before the window resets. |
| `log_level` | `off`, `error`, `warn`, `info`, or `debug`. See [Troubleshooting](#troubleshooting). |
| `claude.credentials_path` | Read the Claude token from another file. By default it's `.credentials.json` in Claude's config directory. |
| `claude.binary` | Claude Code command, used for its version and to renew the token. Empty means automatic, see [Which CLIs and credentials](#which-clis-and-credentials). |
| `codex.binary` | Codex command, used for its version and to start `codex app-server` when the token needs renewing. Empty means automatic. |
| `codex.use_zed_sign_in` | Use Zed's ChatGPT sign-in when the Codex CLI's token is missing or unusable. On by default, except on macOS. |
| `claude.renew` | Run `claude -p "/usage"` to renew an expired token. When off, an expired token shows as an error until Claude Code renews it on its own. |
| `codex.use_app_server` | Start `codex app-server` when Codex's token is missing, expired, or kept where only Codex can read it (the macOS Keychain, or Codex's encrypted storage on Windows). When off, those cases fall back to the session logs. |
| `codex.sessions_path` | Read Codex usage only from the logs in this directory, skipping the live account. |

## Reading the indicator

- `!` and `!!` mark windows past the warning and error thresholds.
- `↑` marks a window on track to run out before it resets: at the rate used
  so far, it would pass 100% by the reset time. For example, a weekly window
  60% used with 40% of the week gone is on pace for 150%. Windows less than
  10% through, or less than 10% used, aren't judged. `full` mode shows the
  projection, e.g. `pace 150%`.
- `~` after the provider letter means the data may be out of date. The last
  fetch failed, the data is old, or the Codex reading came from session logs
  because the usage request failed.
- `C error` means Claude has no data yet and the last fetch failed. Switch to
  `full` mode, or hover the indicator, to see the error.
- Zed truncates the status text after 50 bytes and shows the whole text on
  hover. `compact` and `standard` usually fit. `full` mode relies on the hover.

## Troubleshooting

Every server process writes to `server.log` in the log directory listed in
[Which CLIs and credentials](#which-clis-and-credentials). The same lines
appear in Zed under `dev: open language server logs` → `plan-usage`, but only
the file survives a restart. Each line shows the time, the process id, and the level. Once the file
passes 1 MB, it moves to `server.log.1`, replacing the previous one.

At the default `info` level, the log records what changes:

- startup, with the Zed version, the project, and the settings
- settings changes and shutdown
- a provider changing state, e.g. `Claude: ok -> error: token expired, run
  claude to renew it: ... in 310 ms`, and recovering
- token renewals: `claude /usage` runs, `codex app-server` starts, and their
  results
- panics, with a backtrace. Polling continues at the next tick.

Set `"log_level": "debug"` to also log every fetch and HTTP request with its
status and timing, and every fallback decision for Codex. Use it while
chasing a problem, then switch back, since it adds a few lines a minute.

If a usage endpoint changes its format and the server can't parse it, it saves
the response to `unparsed-claude-response.json` or
`unparsed-codex-response.json` next to the log, with emails, account ids, and
tokens redacted. That file shows what the parser needs to handle.

The log never contains tokens.

## Setups without plan usage

Some setups have no plan limits to show, or keep the token where the server
can't use it:

- Claude through an API key, Amazon Bedrock, or Google Vertex AI has no plan
  limits. Claude shows as not in use.
- A token from `claude setup-token`, passed in `CLAUDE_CODE_OAUTH_TOKEN`, only
  lives in that variable. The server doesn't read it.
- Codex signed in with an API key has no plan limits.
- Remote projects (SSH, WSL, dev containers) run the language server on the
  remote machine, so it reads that machine's credentials. Usage appears there
  only if the CLIs are signed in on it too.

## Limitations

- The indicator only appears while a file in one of the languages listed in
  `extension/extension.toml` is open. Zed has no wildcard for languages, so
  add a language to that list and reinstall the extension if yours is missing.
- Zed draws every progress item with a spinner, and extensions can't change
  that or the item's colour.
- When other language servers report progress at the same time, such as
  rust-analyzer while indexing, Zed shows one item and adds "+ N more".
- Both usage sources are undocumented and may change without notice.

## Development

```sh
cd server
cargo test
cargo clippy --all-targets
```

Tests use the sample responses in `server/tests/fixtures/`. After changing the
server, run `cargo install --path server` again and restart the language server
in Zed with `editor: restart language server`.

CI runs the tests on Linux, macOS, and Windows, on x86-64 and ARM64. To
publish a release, push a tag such as `v0.2.0`. The release workflow builds
the server for each platform and attaches the archives to a GitHub release,
where the extension finds them. Running the workflow by hand builds the
archives without publishing them.

To add a provider, implement the `UsageProvider` trait in a new module under
`server/src/providers/`, list it in `providers::ALL`, and give it a settings
struct in `settings.rs`. `server/src/providers/mod.rs` describes each method.
The poller, shared cache, back-off, alerts, and status bar text need no
changes.

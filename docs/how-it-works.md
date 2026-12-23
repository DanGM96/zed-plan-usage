# How it works

Zed extensions can't add UI to the status bar, title bar, or agent panel. Zed
does show language-server progress in the status bar, so this project has two
parts:

- `extension/` is a Zed extension that registers a language server called
  `plan-usage` for many languages.
- `server/` is that language server, a native binary named
  `zed-plan-usage-server`. It keeps one progress item open and updates its text
  with the current usage.

Zed starts one server per open project. The servers share state in a cache
directory, so each provider is fetched once per refresh interval no matter how
many windows are open. [Troubleshooting](troubleshooting.md#where-files-live)
lists the directory for each OS.

## Usage sources

The server never renews a token itself, because rotating a token outside the
tool that owns it could sign that tool out. When a token needs renewing, it
asks the owning CLI to do it, at most once every 20 minutes.

### Claude

The server calls Anthropic's undocumented OAuth usage endpoint with Claude
Code's token. On macOS, Claude Code keeps the token in the Keychain, and the
server reads it through Apple's `security` tool, which Claude Code also uses,
so no prompt appears. Elsewhere it's in `~/.claude/.credentials.json`.

When the token is expired or rejected, the server runs `claude -p "/usage"`.
That command calls no model and uses no tokens, but Claude Code renews its
token before running it, and the server then retries. Renewal can't extend
the sign-in itself. Claude Code warns when the sign-in will end, and after
that you need to run `claude auth login`.

### Codex

The server calls ChatGPT's usage endpoint (`/wham/usage`), the same request
Codex makes, with the token Codex stores in `~/.codex/auth.json` (or
`$CODEX_HOME/auth.json`). It honours `chatgpt_base_url` in Codex's
`config.toml`, but only sends the token over HTTPS or to a proxy on the same
machine.

When Codex's `cli_auth_credentials_store` is `keyring` or `auto`, the token
isn't in `auth.json`. On Linux the server reads it from Secret Service. On
macOS, Codex's Keychain item only lets Codex read it without a prompt, and on
Windows Codex encrypts it into a file, so the server asks `codex app-server`
for usage instead.

When the token is missing, expired, or rejected, the server starts
`codex app-server` and asks Codex to renew it. If that fails too, the server
falls back to the newest `rate_limits` record that Codex writes to
`~/.codex/sessions` after each turn.

### Zed's ChatGPT sign-in

Zed's ChatGPT Subscription provider keeps its own token in the system
credential store. It's the same account Codex uses, so with
`codex.use_zed_sign_in` on, the server reads Zed's token when the Codex CLI's
token is missing or unusable, and makes the same request. That request always
goes to `chatgpt.com`, whatever `chatgpt_base_url` says. People who only
sign in through Zed then get Codex usage without installing the Codex CLI.
The setting is off by default because the token belongs to Zed. Zed renews it
whenever it uses ChatGPT.

- Linux and BSD: Secret Service (GNOME Keyring, KDE Wallet, KeePassXC). A
  locked keyring is skipped rather than show a password prompt.
- Windows: Credential Manager.
- macOS: the Keychain only lets Zed read the item without asking, so macOS
  asks once whether to allow it. Choose "Always Allow". If you deny it, the
  server stops asking until it restarts.

## Which CLIs and credentials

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
   else the copy Zed installed with its agent. Zed's Claude Agent ships a
   `claude` binary, and the npm package Zed's Codex agent runs includes
   `codex`, so people who only use Zed's agents still get token renewal.

When a config directory isn't the default, the renewal commands get it too,
so each CLI renews the token where the server reads it. The log records where
each value came from, e.g. `Codex: binary /usr/bin/codex (CODEX_PATH in
agent_servers.codex-acp), dir /home/me/.codex (default)`. The server finds
Zed's own settings where Zed keeps them, including in a Flatpak.

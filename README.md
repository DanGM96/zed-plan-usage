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

- **Claude** uses Anthropic's undocumented OAuth usage endpoint with the token
  in `~/.claude/.credentials.json`. The server never refreshes the token. When
  it expires, running `claude` renews it.
- **Codex** has two sources. `codex app-server` reads the live account, but
  each start is a full Codex startup that also rewrites Codex's caches. Codex
  also writes a `rate_limits` record to `~/.codex/sessions` (or
  `$CODEX_HOME/sessions`) at the end of every turn, and reading it is cheap.
  The server checks the live account every `codex.live_check_minutes` and reads
  the newest log record at every refresh in between. The bar updates as soon
  as a Codex turn on this machine finishes. Use from other devices shows up at
  the next live check. If the app-server fails, the logs are used alone.

Zed starts one server per open project. The servers share state in
`~/.cache/zed-plan-usage/`, so each provider is fetched once per refresh
interval no matter how many windows are open.

## Install

1. Build and install the server (needs Rust):

   ```sh
   cargo install --path server
   ```

   This puts `zed-plan-usage-server` in `~/.cargo/bin`, which must be on the
   `PATH` of the shell Zed uses. To use another location, set
   `lsp.plan-usage.binary.path` in your Zed settings.

2. In Zed, run `zed: install dev extension` and select the `extension/`
   directory. Zed compiles it, which requires Rust installed through rustup.

3. Open any file in a supported language. The indicator appears in the bottom
   bar after the first fetch.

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
      "claude": { "enabled": true, "credentials_path": "" },
      "codex": {
        "enabled": true,
        "binary": "codex",
        "live_check_minutes": 20,
        "sessions_path": ""
      }
    }
  }
}
```

| Setting | Meaning |
| --- | --- |
| `refresh_interval_seconds` | How often each provider is fetched. The minimum is 30. |
| `display_mode` | `compact` shows the shortest window per provider. `standard` shows every main window. `full` adds the plan, reset countdowns, and per-model weekly limits. |
| `warning_threshold`, `error_threshold` | Percentages at which a window gets a `!` or `!!` marker and, if `alerts` is on, a Zed notification. Each alert fires once per window per reset period. |
| `alerts` | Show a notification when a window crosses a threshold. |
| `claude.credentials_path` | Read the Claude token from another file. |
| `codex.binary` | Command used to start `codex app-server`. |
| `codex.live_check_minutes` | Minutes between live account checks. Lower it if you often use Codex on other devices. The minimum is 1. |
| `codex.sessions_path` | Read Codex usage only from the logs in this directory, skipping the live account. |

## Reading the indicator

- `!` and `!!` mark windows past the warning and error thresholds.
- `~` after the provider letter means the data may be out of date. The last
  fetch failed, the data is old, or the Codex reading came only from session
  logs because the live check failed.
- `C error` means Claude has no data yet and the last fetch failed. Switch to
  `full` mode, or hover the indicator, to see the error.
- Zed truncates the status text after 50 bytes and shows the whole text on
  hover. `compact` and `standard` usually fit. `full` mode relies on the hover.
- The server logs every fetch. Open them with `dev: open language server logs`
  and choose `plan-usage`.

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

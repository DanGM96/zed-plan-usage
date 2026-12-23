# Settings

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
        "use_zed_sign_in": false,
        "use_app_server": true
      }
    }
  }
}
```

## Display and polling

| Setting | Meaning |
| --- | --- |
| `display_mode` | `compact` shows the shortest window per provider. `standard` shows every main window. `full` adds the plan, reset countdowns, and per-model weekly limits. |
| `refresh_interval_seconds` | How often each provider is fetched, from 30 seconds to a day. When a provider keeps answering HTTP 429, the server doubles its interval each time, up to 16 times or 30 minutes. Once fetches succeed again, it undoes one doubling per hour. |
| `warning_threshold`, `error_threshold` | Percentages at which a window gets a `!` or `!!` marker and, if `alerts` is on, a Zed notification. Each alert fires once per window per reset period. |
| `alerts` | Show a notification when a window crosses a threshold. |
| `show_pace` | Mark windows with `↑` when usage so far is on track to pass 100% before the window resets. |
| `log_level` | `off`, `error`, `warn`, `info`, or `debug`. See [Troubleshooting](troubleshooting.md). |

## Every provider

These go under `claude` or `codex`.

| Setting | Meaning |
| --- | --- |
| `enabled` | Show this provider. Providers that aren't installed or signed in hide themselves anyway. |
| `refresh_interval_seconds` | Fetch this provider at its own interval instead. `null` uses the global one. |
| `label` | The provider's tag in the status bar. Empty uses the default: `C` for Claude, `X` for Codex. |

## Claude

| Setting | Meaning |
| --- | --- |
| `claude.credentials_path` | Read the Claude token from another file. By default it's `.credentials.json` in Claude's config directory. |
| `claude.binary` | Claude Code command, used for its version and to renew the token. Empty means automatic, see [Which CLIs and credentials](how-it-works.md#which-clis-and-credentials). |
| `claude.renew` | Run `claude -p "/usage"` to renew an expired token. When off, an expired token shows as an error until Claude Code renews it on its own. |

## Codex

| Setting | Meaning |
| --- | --- |
| `codex.binary` | Codex command, used for its version and to start `codex app-server` when the token needs renewing. Empty means automatic. |
| `codex.sessions_path` | Read Codex usage only from the logs in this directory, skipping the live account. |
| `codex.use_zed_sign_in` | Use Zed's ChatGPT sign-in when the Codex CLI's token is missing or unusable. Turn it on if you sign in to ChatGPT only through Zed. See [Zed's ChatGPT sign-in](how-it-works.md#zeds-chatgpt-sign-in). |
| `codex.use_app_server` | Start `codex app-server` when Codex's token is missing, expired, or kept where only Codex can read it (the macOS Keychain, or Codex's encrypted storage on Windows). When off, those cases fall back to the session logs. |

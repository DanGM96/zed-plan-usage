# Zed plan usage

Shows how much of your Claude and Codex plan limits you have used in Zed's
bottom status bar, for example:

```
Usage: C 5h 35% 7d 4% | X 7d 23%
```

`C` is Claude and `X` is Codex. Each window shows its length (`5h`, `7d`) and
the share used. The data sources match the VS Code extension
[claude-codex-usage](https://github.com/jun1485/claude-codex-usage).

Zed extensions can't add UI to the status bar, so the extension registers a
small language server, and that server keeps one progress item open with the
current usage. It reads the tokens that Claude Code and Codex already store
(or, if you turn it on, Zed's own ChatGPT sign-in), and never renews them
itself.
[How it works](docs/how-it-works.md) covers the sources, credential stores,
and CLIs in detail.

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

Every setting is optional. They go in your Zed `settings.json`, and changes
apply without restarting Zed:

```json
"lsp": {
  "plan-usage": {
    "settings": {
      "display_mode": "full",
      "warning_threshold": 70,
      "codex": { "label": "GPT" }
    }
  }
}
```

`display_mode` is `compact`, `standard` (the default), or `full`. See
[Settings](docs/settings.md) for every option and its default.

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
- `C error` means Claude has no data yet and the last fetch failed. Hover the
  indicator to see the error and where the log is.
- Zed truncates the status text after 50 bytes and shows the whole text on
  hover. `compact` and `standard` usually fit. `full` mode relies on the hover.

If a provider is missing or stuck on an error, see
[Troubleshooting](docs/troubleshooting.md).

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

See [CONTRIBUTING.md](CONTRIBUTING.md) for tests, releases, and adding a
provider.

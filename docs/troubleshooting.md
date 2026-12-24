# Troubleshooting

## The indicator doesn't appear

Zed doesn't start language servers in a project until you trust it. If the
title bar shows an exclamation mark icon, click it to review the project and
trust it. You can also run `workspace: toggle worktree security`. Each project
needs this once.

The server also only runs while a file in one of the languages listed in
`extension/extension.toml` is open. After you rebuild or reinstall the
extension, Zed stops its servers without starting them again. Focus a file in
a listed language and run `editor: restart language server`.

## A provider is missing

The indicator hides a provider that isn't installed or signed in, and shows it
within a refresh or so of signing in. When it finds neither, it says
`sign in to Claude Code or Codex`.

You can also be signed in and still not see one. Some setups have no plan
limits to show, or keep the token where the server can't use it:

- Claude through an API key, Amazon Bedrock, or Google Vertex AI has no plan
  limits. Claude shows as not in use.
- A token from `claude setup-token`, passed in `CLAUDE_CODE_OAUTH_TOKEN`, only
  lives in that variable. The server doesn't read it.
- Codex signed in with an API key has no plan limits.
- Remote projects (SSH, WSL, dev containers) run the language server on the
  remote machine, so it reads that machine's credentials. Usage appears there
  only if the CLIs are signed in on it too.

## Reading the log

Every server process writes to `server.log` in the `logs/` directory listed
under [Where files live](#where-files-live). The same lines appear in Zed
under `dev: open language server logs` → `plan-usage`, but only the file
survives a restart. Each line shows the time, the process id, and the level.
Once the file passes 1 MB, it moves to `server.log.1`, replacing the previous
one.

At the default `info` level, the log records what changes:

- startup, with the Zed version, the project, and the settings
- where each CLI and credential came from
- settings changes and shutdown
- a provider changing state, e.g. `Claude: ok -> error: token expired, run
  claude to renew it: ... in 310 ms`, and recovering
- token renewals: `claude /usage` runs, `codex app-server` starts, and their
  results
- a provider slowing down after repeated rate limits, and speeding up again
- panics, with a backtrace. Polling continues at the next tick.

Set `"log_level": "debug"` to also log every fetch and HTTP request with its
status and timing, and every fallback decision for Codex. Use it while
chasing a problem, then switch back, since it adds a few lines a minute.

If a usage endpoint changes its format and the server can't parse it, it saves
the response to `unparsed-claude-response.json` or
`unparsed-codex-response.json` next to the log, with emails, account ids, and
tokens redacted. That file shows what the parser needs to handle.

The log never contains tokens.

## Reporting a problem

[Open an issue](https://github.com/DanGM96/zed-plan-usage/issues/new/choose)
and attach the log. It's the quickest way to see what went wrong.

1. Set `"log_level": "debug"` in the settings, wait for the problem to happen
   again, then set it back.
2. Attach `server.log` from the `logs/` directory below, and `server.log.1` if
   the problem started before the last rotation. When the indicator shows an
   error, hovering it also shows the log's path.
3. Attach any `unparsed-claude-response.json` or
   `unparsed-codex-response.json` next to the log.

The log's first lines give the server version, OS, and Zed version. The log
never contains tokens, and the saved responses have emails and account ids
redacted. The log does contain project names, any error text the Claude and
Codex CLIs print, and file paths, which often include your user name. Read it
before posting and replace anything you'd rather keep private.

## Where files live

The server keeps its shared state in `cache/` and its log in `logs/`, both
inside the directory Zed gives the extension:

| OS | Directory |
| --- | --- |
| Linux | `~/.local/share/zed/extensions/work/ai-plan-usage/` (or under `$XDG_DATA_HOME/zed/`) |
| macOS | `~/Library/Application Support/Zed/extensions/work/ai-plan-usage/` |
| Windows | `%LOCALAPPDATA%\Zed\extensions\work\ai-plan-usage\` |

A server started outside Zed, without `--data-dir`, uses the OS's cache and
log directories instead, such as `~/.cache/zed-plan-usage/` and
`~/.local/state/zed-plan-usage/` on Linux.

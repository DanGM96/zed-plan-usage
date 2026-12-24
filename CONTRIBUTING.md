# Contributing

## Building and testing

```sh
cd server
cargo test
cargo clippy --all-targets
```

Tests use the sample responses in `server/tests/fixtures/`. To try a change
in Zed, run `cargo install --path server`, which puts the server on `PATH`
ahead of the downloaded one. Then focus a file in a listed language and run
`editor: restart language server`. [How it works](docs/how-it-works.md)
describes the design.

CI runs the tests on Linux, macOS, and Windows, on x86-64 and ARM64.

## Releases

Push a tag such as `v0.2.0`. The release workflow builds the extension zip
that people install and the server for each platform, and attaches them to a
GitHub release. The extension finds the server archives by name, so renaming
one breaks every installed copy. To make a file easier to recognise, change
its label in `release.yml` instead. Running the workflow by hand builds the
archives without publishing them.

## Adding a provider

Implement the `UsageProvider` trait in a new module under
`server/src/providers/`, list it in `providers::ALL`, and give it a settings
struct in `settings.rs`. `server/src/providers/mod.rs` describes each method.
The poller, shared cache, back-off, alerts, and status bar text need no
changes.

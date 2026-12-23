# CLAUDE.md

Guidance for Claude Code when working in this repository.

## Project

SSH-Connect: desktop SSH manager (Linux, macOS, Windows) in Rust with egui. Edits
`~/.ssh/config`, manages keys, tunnels and terminal sessions, and syncs `~/.ssh`
end-to-end encrypted over Nextcloud/OpenCloud. `docs/PLAN.md` (German) is the
authoritative design and phase plan. `CHANGELOG.md` gets an entry under
`[Unreleased]` for each phase/feature.

## Commands

CI runs these on Linux, Windows and macOS and fails on any warning:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Conventions

- `unsafe_code = forbid`; every public item has a doc comment; no `unwrap`/`expect`
  outside tests.
- Code, identifiers and doc comments English; GUI strings, `docs/PLAN.md`,
  `CHANGELOG.md` and commit messages German (`Phase N: <crate> — <summary>`).
- Shared dependencies are declared in the root `[workspace.dependencies]`.
- Tests never touch the real `~/.ssh`, keyring or network; use temp directories.
- Files in `~/.ssh` are written only through the write routine in `sc-sshdir`.
- `known_hosts` is never synced. Secrets go to the OS keyring, never to YAML.

## Crates

`sc-sshdir` (config parser, YAML, safe writes, keys) → `sc-ssh` (processes, tunnels,
askpass) and `sc-sync` (vault, merge, engine) → `sc-app` (GUI, backend).
`sc-term` is the terminal widget, `sc-helper` the askpass/supervisor binary.

`oc-storage`, `oc-auth` and `oc-api` come from the OpenCloud sync client, pinned by
`rev` (a `vX.Y.Z` tag there triggers its release workflow). To work on both at once,
put this in `.cargo/local.toml` (git-ignored) and run `cargo --config .cargo/local.toml …`;
do not commit the `Cargo.lock` this produces:

```toml
[patch."https://github.com/schultesdev/opencloud-client.git"]
oc-storage = { path = "../OpenCloud-Rust-Client/crates/oc-storage" }
oc-auth = { path = "../OpenCloud-Rust-Client/crates/oc-auth" }
oc-api = { path = "../OpenCloud-Rust-Client/crates/oc-api" }
```

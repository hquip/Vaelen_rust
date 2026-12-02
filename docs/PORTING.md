# Vaelen → Vaelen_rust porting map

Source: hquip/Vaelen (Go module `vsm`, ~23k LOC non-test Go + ~14k LOC tests, 151 tool manifests, Wails GUI with a 2.5k-line plain-JS frontend).
Target: Cargo workspace producing the same `vsm` CLI (same commands, flags, file formats under `VSM_HOME`) and a Tauri v2 GUI that reuses `gui/frontend/dist` unchanged through a small `window.go.main.App.*` / `window.runtime.*` compatibility bridge.

## Workspace layout (one crate per Go package)

| Crate | Go source | Non-test LOC | Depends on |
|---|---|---|---|
| `vsm-buildinfo` | internal/buildinfo | 9 | – |
| `vsm-logging` | internal/logging | 605 | buildinfo |
| `vsm-netcfg` | internal/netcfg | 587 | logging |
| `vsm-mcpserver` | internal/mcpserver | 291 | logging |
| `vsm-mcpconfig` | internal/mcpconfig | 102 | – |
| `vsm-config` | internal/config | 539 | – |
| `vsm-plugin` | internal/plugin (+ manifests/*.json) | 3475 | logging, netcfg |
| `vsm-core` | internal/core | 8932 | buildinfo, config, logging, mcpserver, netcfg, plugin |
| `vsm-database` | internal/database | 1908 | config, core, logging, mcpserver, plugin |
| `vsm-updater` | internal/updater | 1157 | core, logging, netcfg, plugin |
| `vsm` (bin) | main.go + internal/cli | 3971 | everything above |
| `vsm-gui` (bin, Tauri) | gui/*.go + gui/frontend | 1727 Go + 2.5k JS | everything above |

Shared library choices: `serde`/`serde_json` (strict decoding = `deny_unknown_fields`), `ureq` or `reqwest` (blocking, rustls, proxy + SOCKS5), `sha2`, `zip`/`tar`/`flate2`/`xz2`, `anyhow`/`thiserror`, `tempfile`, `fs2` (file locks). No async runtime outside the GUI.

## Phase 0 – skeleton (one session, before anything else)

Workspace, all crates as compiling stubs, CI (Linux/macOS/Windows `cargo test` + clippy), release workflow, and the cross-crate contract types every piece compiles against:
`plugin::{Plugin, Checksummer, ArtifactProvider, InstallPreparer, Artifact, Target, Manifest, ToolSupport}`, `config::{ToolVersions, Workspace, Task}`, `core::{Paths, Registry, Resolver, Resolution, Installer, ProgressFn}`, `logging::{Fields, record, start}`, `netcfg::{client, Route}`.
Each piece below owns whole files/modules and may only change contract types by adding fields/methods.

## Pieces (portable independently once Phase 0 lands)

| # | Piece | Go files | ~LOC (src/test) | Needs at runtime from |
|---|---|---|---|---|
| 1 | Foundation: buildinfo, logging, netcfg | internal/{buildinfo,logging,netcfg} | 1.2k / 1.1k | – |
| 2 | Config + MCP protocol | internal/{config,mcpserver,mcpconfig} | 0.9k / 1.0k | 1 (logging) |
| 3 | Plugin catalog & backends | internal/plugin/* + manifests | 3.5k / 3.0k | 1 |
| 4 | Core: paths, registry, resolver, versions, constraints, env state, safety, install root | core/{paths,registry,resolver,resolver_files,resolution_scan,versions,constraints,env_state,environment,safety,install_root,install_location,version_unavailable,receipt} | 1.9k / 1.5k | 2, 3 |
| 5 | Core: download, archive, installer, lockfile | core/{download,archive,installer,lockfile} | 1.7k / 1.3k | 1, 3, 4 |
| 6 | Core: detection & adoption | core/{detect*,adopt} | 1.4k / 1.0k | 3, 4 |
| 7 | Core: shells & activation (shims, bash/zsh/fish/pwsh/cmd scripts, Windows PATH/terminal, links) | core/{shellenv*,activator,activation_*,cmd_*,powershell_profile,terminal_*,shim_identity,link_*,command_setup,sysproc_*} | 2.0k / 2.5k | 4 |
| 8 | Core: projects, workspaces, tasks, Docker/Python project modes | core/{project*,workspace*,tasks,python_environment} | 1.9k / 1.5k | 2, 4, 5 |
| 9 | Database instances (Docker + native postgres/mysql/mariadb/redis/valkey) | internal/database | 1.9k / 0.8k | 4, 6 |
| 10 | Self-updater | internal/updater | 1.2k / 0.8k | 1, 3 |
| 11 | CLI (all commands, help text, completions, MCP serve) | main.go, internal/cli | 4.0k / 1.5k | all of 1–10 |
| 12 | GUI (Tauri v2 + JS bridge, packaging) | gui/ | 1.7k + JS | all of 1–10 |

## Waves

- **Wave 0:** Phase 0 skeleton.
- **Wave 1 (parallel):** 1, 2, 3, 4.
- **Wave 2 (parallel):** 5, 6, 7, 8, 9, 10.
- **Wave 3 (parallel):** 11, 12; then an integration pass (scripts/install.sh|ps1, release assets, README).

Pieces in the same wave touch disjoint files; a piece may start early against Phase 0 stubs, but its tests that exercise another piece wait for it to merge.

## Acceptance per piece

Port the Go tests of those files to Rust (`#[test]`, same names in snake_case) and keep them green on all three OSes; keep on-disk formats (`.tool-versions`, `vsm.json`, `vsm.lock`, receipts, logs, proxy/mirror files) byte-compatible so an existing `~/.vsm` keeps working.

## Rules for every piece

- **Where code goes.** Go package `internal/<pkg>` is crate `crates/vsm-<pkg>` (`internal/cli` + `main.go` is `crates/vsm`, `gui/` is `crates/vsm-gui`). Go file `<file>.go` is module `src/<file>.rs`; each stub file names its piece in its first line. Platform files keep their Go build tags as `#[cfg]` in `lib.rs`.
- **Contracts.** Types already defined in the skeleton (see the table above) are shared. Add fields, methods and new types freely; renaming or removing a field, or changing a signature other pieces call, needs a note in the PR description.
- **Names.** Go identifiers become Rust snake_case (`DefaultPaths` → `default_paths`, `ListAll` → `list_all`); JSON field names and on-disk formats stay exactly as in Go. Platform names stay Go-style (`windows/linux/darwin`, `amd64/arm64`) via `vsm_plugin::Target`.
- **Errors.** Return `anyhow::Result` from fallible functions; use `thiserror` enums where callers match on the error (e.g. `VersionUnavailableError`). User-facing messages keep the Go wording (Chinese text included).
- **Tests.** Port each `*_test.go` next to the code as `#[cfg(test)] mod tests` (or `tests/*.rs` for integration tests), keeping the Go test names in snake_case. Tests needing the network are `#[ignore]`.
- **Dependencies.** Add third-party crates to `[workspace.dependencies]` in the root `Cargo.toml` and reference them with `.workspace = true`. Prefer: `ureq`/`reqwest` (blocking, rustls), `sha2`, `zip`, `tar`, `flate2`, `xz2`, `tempfile`, `fs4`, `regex`, `semver`, `dirs`, `windows-sys`.
- **Done means** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass (CI runs them on Linux, macOS and Windows).

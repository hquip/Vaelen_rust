# Vaelen_rust

Rust port of [Vaelen](https://github.com/hquip/Vaelen): `vsm` (Versatile Versions Manager), a multi-language
runtime and toolchain version manager with a CLI and a desktop GUI.

> **Status:** porting in progress. The workspace skeleton is in place; packages are being ported piece by piece
> following [docs/PORTING.md](docs/PORTING.md). Until the CLI piece lands, `vsm` only answers `vsm --version`.

## Build

Requires Rust 1.85+.

```bash
cargo build --release          # builds target/release/vsm
cargo run -p vsm -- --version
cargo test --workspace
```

Release builds for Linux, macOS and Windows are attached to tagged
[GitHub releases](https://github.com/hquip/Vaelen_rust/releases).

## Layout

| Crate | Ports |
|---|---|
| `crates/vsm` | `main.go`, `internal/cli` (the `vsm` binary) |
| `crates/vsm-core` | `internal/core` (install, resolve, activate, projects, tasks) |
| `crates/vsm-plugin` | `internal/plugin` and the built-in tool manifests |
| `crates/vsm-config` | `internal/config` (`.tool-versions`, `vsm.json`) |
| `crates/vsm-database` | `internal/database` |
| `crates/vsm-updater` | `internal/updater` |
| `crates/vsm-logging`, `vsm-netcfg`, `vsm-mcpserver`, `vsm-mcpconfig`, `vsm-buildinfo` | the matching `internal/*` packages |
| `crates/vsm-gui` | `gui/` (Tauri v2 app reusing the original frontend) |

## License

Apache-2.0, same as Vaelen.

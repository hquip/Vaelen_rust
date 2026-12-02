# Vaelen_rust

Rust port of [Vaelen](https://github.com/hquip/Vaelen): `vsm` (Versatile Versions Manager), a multi-language
runtime and toolchain version manager with a CLI and a desktop GUI.

The Rust CLI and GUI use the same on-disk layout as the Go version. The default data directory is `~/.vsm`;
if you already use a custom `VSM_HOME`, keep it set to the same directory.

## Install the CLI

The installers fetch the latest stable build from [Vaelen_rust releases](https://github.com/hquip/Vaelen_rust/releases)
and check it against `SHA256SUMS` before replacing an existing executable. CLI builds are available for Intel/AMD
64-bit and ARM64 on Linux, macOS, and Windows.

**Linux and macOS** (installs to `~/.local/bin`):

```bash
curl --proto '=https' --tlsv1.2 -fsSLO https://raw.githubusercontent.com/hquip/Vaelen_rust/main/scripts/install.sh
bash install.sh
"$HOME/.local/bin/vsm" path-init
```

**Windows PowerShell** (installs to `%LOCALAPPDATA%\VSM\bin` and registers the user command):

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/hquip/Vaelen_rust/main/scripts/install.ps1 -OutFile install.ps1
.\install.ps1
vsm path-init
```

For a pinned release or a custom destination, set `VSM_VERSION` and `VSM_INSTALL_DIR` on Linux/macOS, or
pass `-Version` and `-InstallDir` on Windows. For offline installation, point `VSM_ASSETS_DIR` (or
`-AssetsDir` in PowerShell) at a trusted directory containing the platform executable and `SHA256SUMS`;
a version is required in this mode. Reopen your terminal after `path-init` to load the shell setup.

## CLI quick start

```text
vsm --version
vsm help install
vsm install node 22
vsm use node 22
vsm list node
vsm exec node --version
vsm doctor
```

## Desktop GUI

Download the appropriate GUI asset and verify it against `SHA256SUMS` from the same release:

| Platform | Asset | Launch |
|---|---|---|
| Linux x86-64 | `vsm-gui-linux-amd64` | On Ubuntu/Debian with WebKitGTK 4.1, install `libwebkit2gtk-4.1-0`; run `chmod +x vsm-gui-linux-amd64` and then `./vsm-gui-linux-amd64`. |
| macOS Intel and Apple Silicon | `vsm-gui-macos-universal.zip` | Extract and open `VSM.app`. The app includes its matching CLI and is ad-hoc signed, not notarized. |
| Windows x86-64 | `vsm-gui-windows-amd64.exe` | Run the executable; Microsoft Edge WebView2 Runtime is required. |

On Linux and Windows, put the GUI executable next to the matching installed `vsm` or `vsm.exe` so the GUI
can run CLI-backed operations.

## Build from source

Use the stable Rust toolchain. For the GUI on Ubuntu/Debian, install `libwebkit2gtk-4.1-dev`,
`libxdo-dev`, `libayatana-appindicator3-dev`, and `librsvg2-dev` first.

```bash
cargo build --release --locked -p vsm -p vsm-gui --features tauri/custom-protocol
./target/release/vsm --version
./target/release/vsm-gui
cargo test --workspace
```

On Windows the binaries in `target/release` end in `.exe`. For porting notes, see [docs/PORTING.md](docs/PORTING.md).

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

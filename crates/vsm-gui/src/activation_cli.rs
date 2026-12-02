//! Port of `gui/activation_cli.go` (piece 12).

use std::collections::HashSet;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use std::{env, thread};

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tauri::WebviewWindow;
use vsm_buildinfo::display_version;
use vsm_core::Activator;
use vsm_plugin::Target;
use vsm_updater::Progress;

use crate::app::{App, Components};
use crate::bridge::emit;

impl App {
    pub(crate) fn activation_components(
        &self,
        window: &WebviewWindow,
        c: &Components,
    ) -> Result<Activator> {
        let exe = match locate_vsm_cli() {
            Some(path) => path,
            None => self.prepare_cli(window)?,
        };
        Ok(c.activator(exe.to_string_lossy().into_owned()))
    }

    fn prepare_cli(&self, window: &WebviewWindow) -> Result<PathBuf> {
        let preparing = self.cli_preparing();
        preparing.store(true, Ordering::Release);
        struct Preparing<'a>(&'a AtomicBool);
        impl Drop for Preparing<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _preparing = Preparing(preparing);
        let progress = |stage| {
            emit(
                window,
                "path:progress",
                Progress {
                    stage,
                    ..Default::default()
                },
            )
        };
        progress("checking");
        let version = display_version();
        let result: Result<PathBuf> = (|| {
            let executable = env::current_exe()?;
            // Native packages may install into a read-only directory.
            let directory = self.global_paths()?.root.join("bin");
            let beside_exe = executable.parent().context("程序没有父目录")?;
            for dir in [beside_exe, directory.as_path()] {
                for path in cli_candidates([dir.to_path_buf()]) {
                    if check_activation_cli(&path).is_ok() {
                        return Ok(path);
                    }
                }
            }
            std::fs::create_dir_all(&directory)?;
            let webview = window.clone();
            let client =
                vsm_updater::new().with_progress(move |p| emit(&webview, "path:progress", p));
            let ctx = vsm_updater::Context::with_timeout(Duration::from_secs(600));
            let path = client.install_cli(&ctx, &version, &directory)?;
            check_activation_cli(&path)?;
            Ok(path)
        })();
        progress(if result.is_ok() { "ready" } else { "failed" });
        result.with_context(|| format!("没有找到与 GUI {version} 匹配的 CLI，自动准备失败"))
    }

    pub(crate) fn mcp_config(&self) -> Result<Value> {
        let dir = self.require_project()?;
        let exe = locate_vsm_cli().context(
            "未找到 vsm CLI。请将 v1.0.2 或更新版本的 CLI 重命名为 vsm（Windows 为 vsm.exe），放在 GUI 同目录后重试",
        )?;
        let output = command_output(
            &exe, &["mcp", "config", "--project", &dir.to_string_lossy()],
            Some(&dir), Duration::from_secs(5),
        ).with_context(|| format!("无法使用 CLI {} 生成 MCP 配置。请检查该文件是否为 v1.0.2 或更新版本，并将新版 CLI 放在 GUI 同目录", exe.display()))?;
        let config = serde_json::from_str(&output).with_context(|| {
            format!(
                "CLI {} 未返回有效的 MCP 配置，请更新 CLI 后重试",
                exe.display()
            )
        })?;
        mcp_config_parts(&config)?;
        Ok(config)
    }
}

pub(crate) fn mcp_config_parts(config: &Value) -> Result<(String, Vec<String>)> {
    let server = &config["mcpServers"]["vsm"];
    let command = server["command"].as_str().unwrap_or_default();
    let args: Vec<String> = serde_json::from_value(server["args"].clone())
        .context("CLI 返回了无效的 MCP 参数，请更新 CLI 后重试")?;
    if command.is_empty()
        || args.first().map(String::as_str) != Some("mcp")
        || args.get(1).map(String::as_str) != Some("serve")
    {
        bail!("CLI 不支持所需的 MCP 配置，请更新 CLI 后重试");
    }
    Ok((command.into(), args))
}

pub(crate) fn locate_vsm_cli() -> Option<PathBuf> {
    let executable = env::current_exe().ok();
    let exe_dir = executable.as_deref().and_then(Path::parent);
    let mut dirs: Vec<_> = exe_dir.into_iter().map(Path::to_path_buf).collect();
    if cfg!(target_os = "macos") {
        if let Some(bundle) = exe_dir
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|p| p.extension().is_some_and(|ext| ext == "app"))
        {
            dirs.extend(bundle.parent().map(Path::to_path_buf));
        }
    }
    if let Ok(paths) = vsm_core::Paths::default_paths() {
        dirs.push(paths.root.join("bin"));
    }
    dirs.extend(env::var_os("PATH").iter().flat_map(env::split_paths));
    if cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
        if let Some(home) = dirs::home_dir() {
            dirs.extend([home.join(".local/bin"), home.join("bin")]);
        }
    }
    cli_candidates(dirs).find(|path| check_activation_cli(path).is_ok())
}

fn cli_candidates(dirs: impl IntoIterator<Item = PathBuf>) -> impl Iterator<Item = PathBuf> {
    let suffix = env::consts::EXE_SUFFIX;
    let target = Target::current();
    let names = [
        format!("vsm{suffix}"),
        format!("vsm-{}-{}{suffix}", target.os, target.arch),
    ];
    let mut seen = HashSet::new();
    dirs.into_iter()
        .filter(|dir| dir.is_absolute())
        .flat_map(move |dir| names.clone().map(|name| dir.join(name)))
        .filter(move |path| path.is_file() && seen.insert(path.clone()))
}

fn check_activation_cli(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        bail!("未找到配套 CLI，请将新版 vsm 与 GUI 放在同一目录");
    }
    let version = display_version();
    let output = command_output(path, &["version"], None, Duration::from_secs(15))?;
    if output.trim() != format!("vsm {version}") {
        bail!(
            "CLI 与 GUI 版本不一致：{}；请同时更新 CLI 和 GUI（GUI {version}），并放在同一目录",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn command_output(
    path: &Path,
    args: &[&str],
    dir: Option<&Path>,
    timeout: Duration,
) -> Result<String> {
    let mut output = tempfile::tempfile()?;
    let mut command = Command::new(path);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone()?);
    vsm_mcpserver::configure_process(&mut command);
    let mut child = command.spawn().with_context(|| {
        format!(
            "无法启动配套 CLI：{}；请检查文件是否可执行或仍被占用",
            path.display()
        )
    })?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if start.elapsed() >= timeout => {
                let _ = vsm_mcpserver::cancel_process(&child);
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "读取配套 CLI 版本超时或已取消：{}；请稍后重试",
                    path.display()
                );
            }
            None => thread::sleep(Duration::from_millis(20)),
        }
    };
    if !status.success() {
        bail!("配套 CLI 返回错误：{} ({status})", path.display());
    }
    output.rewind()?;
    let mut text = String::new();
    output.take(1024 * 1024 + 1).read_to_string(&mut text)?;
    if text.len() > 1024 * 1024 {
        bail!("CLI 输出超过 1 MiB");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    fn executable(path: &Path, text: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn standalone_gui_finds_matching_release_cli() {
        let dir = tempfile::tempdir().unwrap();
        let target = Target::current();
        let stale = dir.path().join("vsm");
        let matching = dir
            .path()
            .join(format!("vsm-{}-{}", target.os, target.arch));
        executable(&stale, "#!/bin/sh\necho 'vsm 0.0.0'\n");
        executable(
            &matching,
            &format!("#!/bin/sh\necho 'vsm {}'\n", display_version()),
        );
        assert_eq!(
            cli_candidates([dir.path().to_path_buf()]).find(|p| check_activation_cli(p).is_ok()),
            Some(matching),
        );
    }

    #[test]
    #[cfg(unix)]
    fn activation_cli_failure_reasons() {
        assert!(check_activation_cli(Path::new(""))
            .unwrap_err()
            .to_string()
            .contains("未找到配套 CLI"));
        assert!(check_activation_cli(Path::new("/missing-vsm-test"))
            .unwrap_err()
            .to_string()
            .contains("无法启动配套 CLI"));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vsm");
        executable(&path, "#!/bin/sh\necho 'vsm 0.0.0'\n");
        assert!(check_activation_cli(&path)
            .unwrap_err()
            .to_string()
            .contains("版本不一致"));
    }

    #[test]
    fn mcp_config_rejects_incompatible_cli() {
        let config = json!({"mcpServers": {"vsm": {"command": "vsm", "args": ["version"]}}});
        assert!(mcp_config_parts(&config).is_err());
        assert!(
            mcp_config_parts(&json!({"mcpServers": {"vsm": {"args": ["mcp", "serve"]}}})).is_err()
        );
    }

    #[test]
    fn mcp_config_output_helper() {
        let config = json!({"mcpServers": {"vsm": {"command": "vsm", "args": ["mcp", "serve", "--project", "/a project"]}}});
        let (program, args) = mcp_config_parts(&config).unwrap();
        assert_eq!(program, "vsm");
        assert_eq!(args, ["mcp", "serve", "--project", "/a project"]);
    }
}

//! Port of `internal/cli/shell.go` (piece 11).

use anyhow::{bail, Context, Result};
use std::{env, path::Path, process::Command};
use vsm_core::{
    activator::ExitCodeError, env_state::normalize_shell, install_root::find_executable,
    resolver::best_match,
};
use vsm_plugin::registry::get;

use crate::app::App;

impl App {
    pub(crate) fn shell(&self, args: &[String]) -> Result<()> {
        const USAGE: &str = "用法: vsm shell <tool> <version> [shell]\n      不指定版本时可用 vsm shell <tool> latest";
        let [tool, version, rest @ ..] = args else {
            bail!("{USAGE}");
        };
        let plugin = get(tool).context(USAGE)?;
        let installed = self.reg.installed(tool)?;
        let resolved = best_match(version, &installed);
        if resolved.is_empty() {
            bail!(
                "{tool} 没有匹配 {version:?} 的已安装版本；先执行 `vsm install {tool} {version}`"
            );
        }
        if matches!(self.paths.project_mode.as_str(), "local" | "docker") {
            bail!("隔离项目请使用 vsm run；临时版本会话用于共享版本环境");
        }
        let install = self.paths.install_dir(tool, resolved);
        let mut act = self.act.clone();
        act.resolver.pinned = [(tool.clone(), resolved.to_owned())].into();
        act.which(tool, &self.cwd)?;
        let fallback = if cfg!(windows) { "powershell" } else { "bash" };
        let preferred = env::var("SHELL").unwrap_or_default();
        let base = Path::new(&preferred)
            .file_name()
            .and_then(|val| val.to_str())
            .unwrap_or(fallback);
        let shell = normalize_shell(
            rest.first()
                .filter(|arg| !arg.is_empty())
                .map_or(base, String::as_str),
        )?;
        eprintln!("进入 {tool} {resolved} 临时环境（{shell}）。输入 exit 退出，不影响其它终端。");
        let parent = env::var_os("PATH").unwrap_or_default();
        let path: Vec<_> = env::split_paths(&parent)
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let program = find_executable(&path, &shell)
            .or_else(|| {
                if matches!(shell.as_str(), "powershell" | "pwsh") {
                    find_executable(&path, "powershell")
                } else {
                    None
                }
            })
            .with_context(|| format!("未找到 {shell}"))?;
        let mut command = Command::new(program);
        match shell.as_str() {
            "cmd" => (),
            "powershell" | "pwsh" => {
                command.arg("-NoLogo");
            }
            _ => {
                command.arg("-i");
            }
        }
        let install = install.to_string_lossy();
        let dirs = plugin.bin_paths(&install);
        let vars = plugin.exec_env(&install);
        if vars.contains_key("GOROOT") {
            command.env("GOTOOLCHAIN", "local");
        }
        command
            .env(format!("VSM_{}_VERSION", tool.to_uppercase()), resolved)
            .env("PATH", env::join_paths(dirs.iter().chain(&path))?)
            .envs(vars);
        let result = command.status()?;
        if !result.success() {
            return Err(ExitCodeError {
                code: result.code().unwrap_or(1),
            }
            .into());
        }
        Ok(())
    }
}

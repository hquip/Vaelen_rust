//! Port of `internal/core/activation_status.go` (piece 7).

#[cfg(not(windows))]
use std::fs;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use vsm_config::{toolversions::set_in, ToolVersions};
use vsm_plugin::registry::{detect_commands, get};

use crate::{
    activator::path_dirs, cmd_profile::cmd_activation_command, install_root::find_executable,
    safety::same_dir, Activator,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivationStatus {
    pub global: String,
    pub current: String,
    pub source: String,
    pub executable: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub current_cmd: String,
    pub warnings: Vec<String>,
}

impl Activator {
    pub fn activation_status(&self, tool: &str, dir: impl AsRef<Path>) -> ActivationStatus {
        let dir = dir.as_ref();
        let mut status = ActivationStatus::default();
        if cfg!(windows) && self.paths.root.join("vsm-cmd-init.cmd").is_file() {
            status.current_cmd = cmd_activation_command(&self.paths.root).unwrap_or_default();
        }
        if let Ok(tv) = ToolVersions::load(self.paths.global_tool_versions()) {
            status.global = tv.get(tool).unwrap_or_default().into();
        }
        let r = self.resolver.resolve(tool, dir);
        status.current = r.version.clone();
        status.source = r.source.clone();
        if !r.error.is_empty() {
            status.warnings.push(r.error.clone());
        }
        if !status.global.is_empty() && !r.source.is_empty() && r.source != "全局" {
            status.warnings.push(format!(
                "全局默认 {}；当前目录由 {} 指定 {}，优先于全局设置",
                status.global, r.source, r.spec
            ));
        }
        if r.version.is_empty() {
            if !r.spec.is_empty() && r.error.is_empty() {
                status
                    .warnings
                    .push(self.unavailable_version(tool, &r).to_string());
            }
            return status;
        }
        status.executable = self
            .which(tool, dir)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let commands = detect_commands();
        let name = commands
            .get(tool)
            .and_then(|names| names.first())
            .map_or(tool, String::as_str);
        if let Some(command) = find_executable(&path_dirs(), name) {
            status.command = command.to_string_lossy().into_owned();
            if !same_command_file(&command, Path::new(&status.executable))
                && !command
                    .parent()
                    .is_some_and(|p| same_dir(p, self.paths.shims()))
            {
                let hint = if cfg!(windows) {
                    "请点击「激活 PATH」配置 cmd / PowerShell"
                } else {
                    "请点击「激活 PATH」配置终端启动钩子"
                };
                status.warnings.push(format!("GUI 启动时的 PATH 优先命中 {}；这不代表已激活终端的实际结果。若终端仍使用该程序，{hint}；已通过 VSM shim 的终端后续切换无需重开", status.command));
            }
        } else {
            status.warnings.push(format!(
                "当前进程 PATH 中找不到 {name}；请点击「激活 PATH」，并在终端执行激活命令"
            ));
        }
        status
    }

    pub fn set_global_version(&self, tool: &str, version: &str) -> Result<()> {
        let mut fields = self.activation_fields();
        if self.trace_id.is_empty() {
            fields.insert(
                "operation_id".into(),
                json!(vsm_logging::new_operation_id()),
            );
        }
        fields.insert("tool".into(), json!(tool));
        fields.insert("requested_version".into(), json!(version));
        let finish = vsm_logging::start("activation", "global.save", fields.clone());
        let result = (|| {
            if matches!(self.paths.project_mode.as_str(), "local" | "docker") {
                bail!("隔离项目请设置项目版本，不使用全局默认");
            }
            if get(tool).is_none() {
                bail!("不支持的工具: {tool}");
            }
            if version.is_empty()
                || version.trim() != version
                || version.contains([' ', '\t', '\r', '\n', '\0'])
            {
                bail!("版本号不能为空或包含空白字符");
            }
            self.paths.ensure_dirs()?;
            if self.vsm_exe.is_empty() {
                bail!("未找到配套 VSM CLI，请将新版 CLI 与 GUI 放在同一目录后重试");
            }
            let shim_finish = vsm_logging::start("activation", "shims.generate", fields.clone());
            let shim_result = self.generate_shims();
            shim_finish(shim_result.as_ref().err());
            shim_result.context("生成激活 shim 失败，全局配置未修改")?;
            let config_finish = vsm_logging::start("activation", "global.config.write", fields);
            let result = set_in(self.paths.global_tool_versions(), tool, version);
            config_finish(result.as_ref().err());
            result
        })();
        finish(result.as_ref().err());
        result
    }
}

pub(crate) fn same_command_file(a: &Path, b: &Path) -> bool {
    if a.as_os_str().is_empty() || b.as_os_str().is_empty() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        crate::link_windows::same_file(a, b)
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::canonicalize(a)
            .ok()
            .is_some_and(|a| fs::canonicalize(b).is_ok_and(|b| a == b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activator::tests::{fixture, write_executable};
    use std::{env, process::Command};

    #[test]
    fn set_global_version_refreshes_stale_shims() {
        let home = tempfile::tempdir().unwrap();
        let a = fixture(home.path());
        let shim = a
            .paths
            .shims()
            .join(if cfg!(windows) { "java.cmd" } else { "java" });
        write_executable(&shim, "old-vsm exec java");
        a.set_global_version("java", "21.0.1").unwrap();
        let data = std::fs::read_to_string(shim).unwrap();
        assert!(data.contains(&a.vsm_exe) && !data.contains("old-vsm"));
        assert_eq!(
            ToolVersions::load(a.paths.global_tool_versions())
                .unwrap()
                .get("java"),
            Some("21.0.1")
        );
    }

    #[test]
    fn set_global_version_failure_does_not_change_default() {
        let home = tempfile::tempdir().unwrap();
        let mut a = fixture(home.path());
        set_in(a.paths.global_tool_versions(), "java", "17.0.12").unwrap();
        let shim = a
            .paths
            .shims()
            .join(if cfg!(windows) { "java.cmd" } else { "java" });
        write_executable(&shim.join("keep"), "data");
        assert!(a.set_global_version("java", "21.0.1").is_err());
        assert_eq!(
            ToolVersions::load(a.paths.global_tool_versions())
                .unwrap()
                .get("java"),
            Some("17.0.12")
        );
        for mode in ["local", "docker"] {
            a.paths.project_mode = mode.into();
            assert!(a
                .set_global_version("java", "21.0.1")
                .unwrap_err()
                .to_string()
                .contains("隔离项目"));
        }
        a.paths.project_mode.clear();
        for version in ["", " ", "17\n21"] {
            assert!(a
                .set_global_version("java", version)
                .unwrap_err()
                .to_string()
                .contains("版本号"));
        }
    }

    #[test]
    fn activation_status_explains_path_and_project_overrides() {
        const CHILD: &str = "VSM_ACTIVATION_STATUS_TEST";
        if let Some(root) = env::var_os(CHILD) {
            let project = tempfile::tempdir().unwrap();
            let a = fixture(Path::new(&root));
            a.set_global_version("java", "17.0.12").unwrap();
            set_in(project.path().join(".tool-versions"), "java", "21.0.1").unwrap();
            let status = a.activation_status("java", project.path());
            assert_eq!(status.global, "17.0.12");
            assert_eq!(status.current, "21.0.1");
            assert!(status.command.contains("system-java"));
            assert_eq!(status.warnings.len(), 2, "{status:?}");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let bin = root.join("system-java");
        write_executable(
            &bin.join(if cfg!(windows) { "java.exe" } else { "java" }),
            "system java",
        );
        let out = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "activation_status::tests::activation_status_explains_path_and_project_overrides",
            ])
            .env(CHILD, root)
            .env("VSM_HOME", root)
            .env_remove("VSM_JAVA_VERSION")
            .env("PATH", env::join_paths([bin, root.join("shims")]).unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }
}

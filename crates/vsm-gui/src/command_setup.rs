//! Port of `gui/command_setup.go` (piece 12).

use anyhow::{bail, Context, Result};
use serde::Serialize;
use tauri::WebviewWindow;
use vsm_core::cmd_activation_check::CmdActivationCheck;
use vsm_core::command_setup::CommandSetup;
use vsm_core::detect_path::inspect_tool_path;
use vsm_core::resolver::best_match;
use vsm_core::shellenv::{default_shell, persist_shell_hook, vsm_command};
use vsm_core::Activator;

use crate::app::{App, Components};

#[derive(Default, Serialize)]
pub(crate) struct PathInitResult {
    status: String,
    target: String,
    message: String,
    external_apps_hint: String,
    verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<CmdActivationCheck>,
    #[serde(skip_serializing_if = "String::is_empty")]
    current_cmd: String,
}

impl App {
    pub(crate) fn ensure_command(&self, window: &WebviewWindow) -> Result<CommandSetup> {
        if !cfg!(windows) {
            return Ok(CommandSetup::default());
        }
        self.ensure_command_with(
            |c| self.activation_components(window, c),
            |act| act.register_windows_command(),
        )
    }

    fn ensure_command_with(
        &self,
        prepare: impl FnOnce(&Components) -> Result<Activator>,
        register: impl FnOnce(Activator) -> Result<CommandSetup>,
    ) -> Result<CommandSetup> {
        let _guard = self.begin()?;
        let c = Components::new(self.global_paths()?, self.project_dir());
        let mut act = prepare(&c)?;
        act.trace_id = vsm_logging::new_operation_id();
        register(act)
    }

    pub(crate) fn path_init(&self, window: &WebviewWindow) -> Result<PathInitResult> {
        let _guard = self.begin()?;
        let c = self.components()?;
        if matches!(c.paths.project_mode.as_str(), "local" | "docker") {
            bail!("隔离项目使用 vsm run，不把项目目录写入系统 PATH");
        }
        let mut act = self.activation_components(window, &c)?;
        act.trace_id = vsm_logging::new_operation_id();
        c.paths.ensure_dirs()?;
        act.log_activation_snapshot("gui-process", "before-path-init", "", &c.dir, &[]);
        act.generate_shims()?;
        if cfg!(windows) {
            let status = vsm_core::shellenv::persist_shims_path(
                &c.paths.shims().to_string_lossy(),
                &act.trace_id,
            )?;
            let profiles = vsm_core::powershell_profile::persist_powershell_hooks(&act.vsm_exe)
                .context("用户 PATH 已写入，但 PowerShell 激活配置失败")?;
            vsm_core::cmd_profile::persist_cmd_hook(&c.paths.root, &act.trace_id)
                .context("用户 PATH 和 PowerShell 已配置，但 cmd 自动激活失败")?;
            let check = act
                .verify_cmd_activation(&c.dir)
                .context("启动配置已写入，但 cmd 验证未通过")?;
            let paths: Vec<_> = profiles
                .paths
                .iter()
                .map(|path| path.to_string_lossy())
                .collect();
            let target = format!("用户级 PATH、cmd 用户启动配置、{}", paths.join("、"));
            let mut result = activation_result(status, target, check, &profiles.warnings);
            result.current_cmd =
                vsm_core::cmd_profile::cmd_activation_command(&c.paths.root).unwrap_or_default();
            act.log_activation_snapshot("gui-process", "after-path-init", "", &c.dir, &[]);
            Ok(result)
        } else {
            let (target, status) = persist_shell_hook(default_shell(), &vsm_command(&act.vsm_exe))?;
            Ok(unix_activation_result(
                status,
                target.to_string_lossy().into_owned(),
            ))
        }
    }

    pub(crate) fn set_global(
        &self,
        window: &WebviewWindow,
        tool: &str,
        version: &str,
    ) -> Result<()> {
        self.set_global_with(tool, version, |c| self.activation_components(window, c))
    }

    fn set_global_with(
        &self,
        tool: &str,
        version: &str,
        prepare: impl FnOnce(&Components) -> Result<Activator>,
    ) -> Result<()> {
        let _guard = self.begin()?;
        let c = self.components()?;
        let mut act = prepare(&c)?;
        act.trace_id = vsm_logging::new_operation_id();
        let tools = &[tool.to_owned()];
        act.log_activation_snapshot("gui-process", "before-global-save", "", &c.dir, tools);
        let mut selection = act.clone();
        selection
            .resolver
            .pinned
            .insert(tool.into(), version.into());
        let executable = selection
            .which(tool, &c.dir)
            .context("所选安装不可用，全局默认未修改")?;
        let actual = inspect_tool_path(tool, &executable.to_string_lossy())
            .context("所选程序无法运行，全局默认未修改")?;
        if !version.is_empty()
            && version.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
            && best_match(version, &[&actual.version]).is_empty()
        {
            bail!(
                "安装记录为 {tool} {version}，程序实际报告 {}；请重新检测并纳管，全局默认未修改",
                actual.version
            );
        }
        act.set_global_version(tool, version)?;
        act.log_activation_snapshot("gui-process", "after-global-save", "", &c.dir, tools);
        Ok(())
    }
}

fn unix_activation_result(status: String, target: String) -> PathInitResult {
    PathInitResult {
        status, target, verified: true,
        message: "终端启动配置已保存".into(),
        external_apps_hint: "新的终端会加载此配置；从桌面启动的软件不会读取终端配置。若软件支持手动配置，请在新终端运行 vsm which <工具名>，将返回的完整路径填入软件设置。".into(),
        ..Default::default()
    }
}

fn activation_result(
    status: String,
    target: String,
    check: CmdActivationCheck,
    warnings: &[String],
) -> PathInitResult {
    let mut message = if !check.passed {
        "终端配置已保存，部分工具尚未切换成功；请查看下方原因"
    } else if check.tools.is_empty() {
        "终端激活已配置；选择工具版本后即可验证"
    } else {
        "终端启动配置已保存，所选版本已在受控 cmd 中通过执行验证"
    }
    .to_owned();
    if check.path_ext_repaired {
        message.push_str("；已自动修复 Windows 命令扩展名设置");
    }
    for warning in warnings {
        message.push('\n');
        message.push_str(warning);
    }
    PathInitResult {
        status, target, message, verified: check.passed, check: Some(check),
        external_apps_hint: "请完全退出并重新打开需要查找工具的软件（包括其启动器）。若软件只识别 .exe，或 PATH 中仍优先命中系统版本，请将诊断详情中的「所选安装程序」完整路径填入软件设置，也可在新终端运行 vsm which <工具名> 获取。".into(),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsm_core::cmd_activation_check::CmdToolActivation;

    #[test]
    fn automatic_command_uses_global_home_for_every_project_mode() {
        for mode in ["", "versions", "local", "docker", "broken"] {
            let (app, home, project) = crate::app::test_app();
            if mode == "broken" {
                std::fs::create_dir(project.path().join(".vsm")).unwrap();
                std::fs::write(project.path().join(".vsm/project.json"), "broken").unwrap();
            } else if !mode.is_empty() {
                vsm_core::project::init_project(
                    project.path(),
                    mode,
                    if mode == "docker" { "rust:1" } else { "" },
                )
                .unwrap();
            }
            let setup = app
                .ensure_command_with(
                    |c| Ok(c.activator("matching-vsm".into())),
                    |act| {
                        assert_eq!(act.paths.root, home.path());
                        assert!(act.paths.project_mode.is_empty());
                        Ok(CommandSetup {
                            status: "added".into(),
                            cli: act.vsm_exe,
                            ..Default::default()
                        })
                    },
                )
                .unwrap();
            assert_eq!(setup.cli, "matching-vsm");
            assert_eq!(app.project_dir(), project.path());
            assert!(app
                .ensure_command_with(
                    |_| bail!("CLI unavailable"),
                    |_| panic!("must not register without CLI")
                )
                .is_err());
        }
    }

    #[test]
    #[cfg(unix)]
    fn set_global_requires_matching_cli_and_refreshes_shim() {
        use std::fs;
        use std::os::unix::fs::PermissionsExt;

        let (app, home, _project) = crate::app::test_app();
        let paths = app.global_paths().unwrap();
        assert!(app
            .set_global_with("java", "21", |_| bail!("CLI missing"))
            .is_err());
        assert!(!paths.global_tool_versions().exists());
        let cli = home.path().join("vsm");
        let fixture = |path: &std::path::Path, script: &str| {
            fs::write(path, script).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        fixture(&cli, "#!/bin/sh\nexit 0\n");
        for version in ["21", "17"] {
            let bin = paths.install_dir("java", version).join("bin");
            fs::create_dir_all(&bin).unwrap();
            fixture(
                &bin.join("java"),
                "#!/bin/sh\nprintf 'java version \"21.0.1\"\\n'\n",
            );
        }
        paths.ensure_dirs().unwrap();
        let shim = paths.shims().join("java");
        fixture(&shim, "#!/bin/sh\nold-vsm exec java \"$@\"\n");
        let prepare = |c: &Components| Ok(c.activator(cli.to_string_lossy().into_owned()));
        app.set_global_with("java", "21", prepare).unwrap();
        let text = fs::read_to_string(shim).unwrap();
        assert!(!text.contains("old-vsm") && text.contains(cli.to_str().unwrap()));
        assert!(app
            .set_global_with("java", "17", prepare)
            .unwrap_err()
            .to_string()
            .contains("实际报告"));
        assert!(fs::read_to_string(paths.global_tool_versions())
            .unwrap()
            .contains("java 21"));
    }

    #[test]
    fn unix_path_init_reports_shell_and_desktop_scope() {
        let result = unix_activation_result("exists".into(), "/home/user/.zshrc".into());
        assert_eq!(result.status, "exists");
        assert!(result.verified);
        assert!(result.external_apps_hint.contains("不会读取终端配置"));
        assert!(result.check.is_none());
    }

    #[test]
    fn activation_result_retains_failed_tool_diagnostics() {
        let check = CmdActivationCheck {
            tools: vec![CmdToolActivation {
                tool: "java".into(),
                code: "current-directory-override".into(),
                action: "切换项目目录后重试".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = activation_result(
            "exists".into(),
            "用户启动配置".into(),
            check,
            &["PowerShell 配置警告".into()],
        );
        assert!(!result.verified);
        assert!(
            result.message.contains("尚未切换成功")
                && result.message.contains("PowerShell 配置警告")
        );
        let json = serde_json::to_value(result).unwrap();
        assert_eq!(json["verified"], false);
        assert_eq!(
            json["check"]["tools"][0]["code"],
            "current-directory-override"
        );
        assert_eq!(json["check"]["tools"][0]["action"], "切换项目目录后重试");
        assert!(json["external_apps_hint"]
            .as_str()
            .unwrap()
            .contains("完整路径"));
    }

    #[test]
    fn activation_result_reports_verified_repair_and_empty_selection() {
        for (repaired, expected) in [
            (false, "选择工具版本后即可验证"),
            (true, "已自动修复 Windows 命令扩展名设置"),
        ] {
            let check = CmdActivationCheck {
                passed: true,
                path_ext_repaired: repaired,
                tools: if repaired {
                    vec![CmdToolActivation {
                        passed: true,
                        ..Default::default()
                    }]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let result = activation_result("added".into(), "用户启动配置".into(), check, &[]);
            assert!(result.verified && result.message.contains(expected));
            assert!(
                result.external_apps_hint.contains(".exe")
                    && result.external_apps_hint.contains("vsm which")
            );
        }
    }
}

//! Port of `internal/core/command_setup.go` (piece 7).

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use vsm_logging::{start, Fields};

use crate::{
    activator::executable_file,
    cmd_profile::{cmd_activation_command, persist_cmd_hook_at, CMD_REGISTRY_KEY},
    shellenv::persist_shims_path_at,
    Activator,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSetup {
    pub status: String,
    pub cli: String,
    pub shims: String,
    pub current_cmd: String,
}

impl Activator {
    pub fn register_windows_command(&self) -> Result<CommandSetup> {
        self.register_windows_command_at("Environment", CMD_REGISTRY_KEY)
    }

    pub(crate) fn register_windows_command_at(
        &self,
        environment_key: &str,
        cmd_key: &str,
    ) -> Result<CommandSetup> {
        let finish = start(
            "activation",
            "command.setup",
            Fields::from([
                ("operation_id".into(), json!(self.trace_id)),
                ("cli".into(), json!(self.vsm_exe)),
                ("data_dir".into(), json!(self.paths.root)),
            ]),
        );
        let result = (|| {
            if !cfg!(windows) {
                bail!("自动注册 vsm 命令仅用于 Windows；其它平台使用 path-init");
            }
            if matches!(self.paths.project_mode.as_str(), "local" | "docker") {
                bail!("vsm 命令必须注册到全局数据目录，不能使用隔离项目目录");
            }
            let cli = Path::new(&self.vsm_exe);
            if self.paths.root.as_os_str().is_empty() || !cli.is_absolute() || !executable_file(cli)
            {
                bail!("注册 vsm 命令需要明确的数据目录和可执行的 CLI 绝对路径");
            }
            let current_cmd = cmd_activation_command(&self.paths.root)?;
            self.paths.ensure_dirs()?;
            self.generate_cli_shim()?;
            let shims = self.paths.shims().to_string_lossy().into_owned();
            let status = persist_shims_path_at(&shims, environment_key, false, &self.trace_id)?;
            persist_cmd_hook_at(&self.paths.root, cmd_key, &self.trace_id)
                .context("vsm 已加入用户 PATH，但 cmd 自动加载未完成")?;
            Ok(CommandSetup {
                status,
                cli: self.vsm_exe.clone(),
                shims,
                current_cmd,
            })
        })();
        finish(result.as_ref().err());
        result
    }
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;
    use crate::{
        cmd_profile::windows_cmd_path, env_state::quote_powershell, sysproc_windows::powershell,
        Paths,
    };
    use std::{env, fs, os::windows::process::CommandExt, process::Command};

    pub(crate) struct RegistryKey {
        _temp: tempfile::TempDir,
        pub(crate) name: String,
    }

    impl RegistryKey {
        pub(crate) fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let name = format!(
                r"Software\VSM\Tests\{}",
                temp.path().file_name().unwrap().to_string_lossy()
            );
            Self { _temp: temp, name }
        }
    }

    impl Drop for RegistryKey {
        fn drop(&mut self) {
            let _ = powershell(
                Path::new("powershell.exe"),
                &format!(
                    "[Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree({},$false)",
                    quote_powershell(&self.name)
                ),
            );
        }
    }

    pub(crate) fn run_registry_script(script: &str) -> String {
        let output = powershell(Path::new("powershell.exe"), &format!("$ErrorActionPreference='Stop'\n[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)\n{script}")).unwrap();
        String::from_utf8(output)
            .unwrap()
            .trim()
            .replace("\r\n", "\n")
    }

    #[test]
    fn command_setup_registers_unrenamed_cli_without_language_activation() {
        let home = tempfile::tempdir().unwrap();
        let cli = home.path().join("vsm-windows-amd64.exe");
        let where_exe = windows_cmd_path().with_file_name("where.exe");
        fs::copy(where_exe, &cli).unwrap();
        let root = home.path().join("home & tools");
        let a = Activator {
            paths: Paths {
                root,
                ..Paths::default()
            },
            vsm_exe: cli.to_string_lossy().into_owned(),
            ..Activator::default()
        };
        let key = RegistryKey::new();
        let environment = format!(r"{}\Environment", key.name);
        let cmd_key = format!(r"{}\Command Processor", key.name);
        let original = r"%SystemRoot%\System32;C:\kept $tools";
        run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey({});$k.SetValue('Path',{},[Microsoft.Win32.RegistryValueKind]::ExpandString);$k.Dispose()", quote_powershell(&environment), quote_powershell(original)));
        for status in ["added", "exists"] {
            let result = a
                .register_windows_command_at(&environment, &cmd_key)
                .unwrap();
            assert_eq!(result.status, status);
            assert_eq!(result.cli, a.vsm_exe);
        }
        let registry = run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey({});$k.GetValue('Path',$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames);$k.GetValueKind('Path');$k.Dispose()", quote_powershell(&environment)));
        assert_eq!(
            registry,
            format!("{};{original}\nExpandString", a.paths.shims().display())
        );
        let test = home.path().join("test.cmd");
        fs::write(&test, "@echo off\r\ncall \"%VSM_TEST_INIT%\"\r\ncall \"%VSM_TEST_INIT%\"\r\ncall vsm vsm\r\nexit /b %errorlevel%\r\n").unwrap();
        for mode in ["OFF", "ON"] {
            let output = Command::new(windows_cmd_path())
                .env("PATH", windows_cmd_path().parent().unwrap())
                .env("PATHEXT", ".EXE")
                .env("VSM_HOME", env::temp_dir())
                .env("VSM_TEST_INIT", a.paths.root.join("vsm-cmd-init.cmd"))
                .raw_arg(format!("/D /S /V:{mode} /C \"\"{}\"\"", test.display()))
                .output()
                .unwrap();
            assert!(output.status.success(), "{mode}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("vsm.cmd"));
        }
        let shims: Vec<_> = fs::read_dir(a.paths.shims())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(shims, ["vsm.cmd"]);
        assert!(!a.paths.global_tool_versions().exists());
    }

    #[test]
    fn command_setup_rejects_project_or_missing_cli_without_persisting() {
        let key = RegistryKey::new();
        let home = tempfile::tempdir().unwrap();
        for mode in ["local", "docker", ""] {
            let root = home.path().join("not-created");
            let a = Activator {
                paths: Paths {
                    root,
                    project_mode: mode.into(),
                    ..Paths::default()
                },
                ..Activator::default()
            };
            assert!(a.register_windows_command_at(&key.name, &key.name).is_err());
            assert!(!a.paths.root.exists());
        }
    }
}

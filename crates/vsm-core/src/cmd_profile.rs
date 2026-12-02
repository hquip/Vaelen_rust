//! Port of `internal/core/cmd_profile.go` (piece 7).

use std::path::Path;

use anyhow::{bail, Result};
#[cfg(windows)]
use {
    crate::{env_state::quote_powershell, sysproc_windows::powershell},
    anyhow::Context,
    serde_json::json,
    sha2::{Digest, Sha256},
    std::{env, path::PathBuf},
    vsm_config::toolversions::write_file_atomic,
    vsm_logging::{record, start, Fields},
};

pub const CMD_REGISTRY_KEY: &str = r"Software\Microsoft\Command Processor";
const HELPER: &str = "vsm-cmd-init.cmd";

pub fn cmd_activation_command(root: impl AsRef<Path>) -> Result<String> {
    let path = root.as_ref().join(HELPER);
    let path = path.to_string_lossy();
    if path.contains(['%', '!', '"', '\0', '\r', '\n']) {
        bail!("cmd 自动激活的数据路径不能包含 %、! 或引号，请使用不含这些字符的 VSM_HOME");
    }
    Ok(format!("call \"{path}\""))
}

#[cfg(any(windows, test))]
pub(crate) fn cmd_startup_script(root: &Path) -> String {
    let length = format!("{};", root.join("shims").display())
        .encode_utf16()
        .count();
    format!(concat!(
        "@rem VSM cmd activation; delete the VSM AutoRun entry to disable.\r\n",
        "@if not defined VSM_HOME set \"VSM_HOME=%~dp0\"\r\n",
        "@if not defined PATHEXT set \"PATHEXT=.COM;.EXE;.BAT;.CMD\"\r\n",
        "@set \"_VSM_CMD_TRACE_ID=%RANDOM%-%RANDOM%\"\r\n",
        "@if \"!!\"==\"\" goto vsm_delayed\r\n",
        "@call \"%~dp0shims\\vsm.cmd\" logs _capture-cmd before OFF >nul 2>nul\r\n",
        "@setlocal EnableDelayedExpansion\r\n",
        "@set \"_vsm_exts=;!PATHEXT!;\"\r\n",
        "@if /I \"!_vsm_exts:;.CMD;=;!\"==\"!_vsm_exts!\" (for /f \"delims=\" %%E in (\"!PATHEXT!;.CMD\") do (endlocal & set \"PATHEXT=%%E\")) else (endlocal)\r\n",
        "@setlocal EnableDelayedExpansion\r\n",
        "@set \"_vsm_expected=%~dp0shims;\"\r\n",
        "@if /I \"!PATH:~0,{length}!\"==\"!_vsm_expected!\" (endlocal & goto vsm_done)\r\n",
        "@set \"_vsm_nextPath=%~dp0shims;!PATH!\"\r\n",
        "@for /f \"delims=\" %%P in (\"!_vsm_nextPath!\") do (endlocal & set \"PATH=%%P\")\r\n",
        ":vsm_done\r\n",
        "@call \"%~dp0shims\\vsm.cmd\" logs _capture-cmd after OFF >nul 2>nul\r\n",
        "@set \"_VSM_CMD_TRACE_ID=\"\r\n",
        "@exit /b 0\r\n",
        ":vsm_delayed\r\n",
        "@call \"%~dp0shims\\vsm.cmd\" logs _capture-cmd before ON >nul 2>nul\r\n",
        "@set \"_VSM_CMD_EXTS=;!PATHEXT!;\"\r\n",
        "@if /I \"!_VSM_CMD_EXTS:;.CMD;=;!\"==\"!_VSM_CMD_EXTS!\" set \"PATHEXT=!PATHEXT!;.CMD\"\r\n",
        "@set \"_VSM_CMD_EXTS=\"\r\n",
        "@set \"_VSM_CMD_EXPECTED=%~dp0shims;\"\r\n",
        "@if /I \"!PATH:~0,{length}!\"==\"!_VSM_CMD_EXPECTED!\" goto vsm_delayed_done\r\n",
        "@set \"PATH=%~dp0shims;!PATH!\"\r\n",
        ":vsm_delayed_done\r\n",
        "@set \"_VSM_CMD_EXPECTED=\"\r\n",
        "@call \"%~dp0shims\\vsm.cmd\" logs _capture-cmd after ON >nul 2>nul\r\n",
        "@set \"_VSM_CMD_TRACE_ID=\"\r\n",
        "@exit /b 0\r\n"
    ), length = length)
}

pub fn persist_cmd_hook(root: impl AsRef<Path>, operation_id: &str) -> Result<String> {
    persist_cmd_hook_at(root.as_ref(), CMD_REGISTRY_KEY, operation_id)
}

#[cfg(not(windows))]
pub(crate) fn persist_cmd_hook_at(
    _root: &Path,
    _registry_key: &str,
    _operation_id: &str,
) -> Result<String> {
    bail!("cmd 自动激活仅用于 Windows");
}

#[cfg(windows)]
pub(crate) fn persist_cmd_hook_at(
    root: &Path,
    registry_key: &str,
    operation_id: &str,
) -> Result<String> {
    let operation_id = if operation_id.is_empty() {
        vsm_logging::new_operation_id()
    } else {
        operation_id.into()
    };
    let helper = root.join(HELPER);
    let common = Fields::from([
        ("operation_id".into(), json!(operation_id)),
        ("data_dir".into(), json!(root)),
        ("registry_key".into(), json!(registry_key)),
        ("helper".into(), json!(helper)),
    ]);
    let finish = start("activation", "cmd.hook.persist", common.clone());
    let result = (|| {
        let command = cmd_activation_command(root)?;
        let script = cmd_startup_script(root);
        write_file_atomic(&helper, script.as_bytes(), 0o644)?;
        let mut fields = common.clone();
        fields.insert(
            "helper_sha256".into(),
            json!(format!("{:x}", Sha256::digest(script.as_bytes()))),
        );
        fields.insert("helper_bytes".into(), json!(script.len()));
        record("info", "activation", "cmd.helper.written", fields);
        let output = powershell(
            Path::new("powershell.exe"),
            &autorun_script(registry_key, &command),
        )
        .context("配置 cmd 自动激活失败")?;
        let mut readback: Fields =
            serde_json::from_slice(&output).context("读取 cmd 激活结果失败")?;
        let status = readback
            .get("status")
            .and_then(serde_json::Value::as_str)
            .context("读取 cmd 激活结果失败")?
            .to_owned();
        if let Some(mode) = readback.remove("default_delayed_expansion") {
            readback.insert("user_default_delayed_expansion".into(), mode);
        }
        readback.extend(common);
        record("info", "activation", "cmd.hook.readback", readback);
        Ok(status)
    })();
    finish(result.as_ref().err());
    result
}

#[cfg(windows)]
fn autorun_script(registry_key: &str, command: &str) -> String {
    format!(
        r#"$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$key=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey({})
try {{
  $options=[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
  $current=$key.GetValue('AutoRun',$null,$options)
  $managed=$key.GetValue('VSM.AutoRun.Managed',$null,$options)
  if ($null -ne $current -and $current -isnot [string]) {{ throw 'cmd AutoRun is not a string; left unchanged' }}
  if ($null -ne $managed -and $current -cne $managed) {{ throw 'cmd AutoRun changed outside VSM; left unchanged. Remove VSM.AutoRun.Managed after reviewing the existing AutoRun to configure again.' }}
  if ($null -ne $managed) {{
    $original=$key.GetValue('VSM.AutoRun.Previous','',$options)
    $kind=[Microsoft.Win32.RegistryValueKind]$key.GetValue('VSM.AutoRun.Kind','String')
  }} else {{
    $original=if($null -eq $current){{''}}else{{$current}}
    $kind=if($null -eq $current){{[Microsoft.Win32.RegistryValueKind]::String}}else{{$key.GetValueKind('AutoRun')}}
  }}
  if ($kind -ne [Microsoft.Win32.RegistryValueKind]::String -and $kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) {{ throw 'Unsupported cmd AutoRun type; left unchanged' }}
  $command={}
  $next=if([string]::IsNullOrWhiteSpace($original)){{$command}}else{{$original+' & '+$command}}
  $status=if($current -ceq $next){{'exists'}}else{{'added'}}
  if($status -ne 'exists') {{
    $key.SetValue('VSM.AutoRun.Previous',$original,[Microsoft.Win32.RegistryValueKind]::String)
    $key.SetValue('VSM.AutoRun.Kind',$kind.ToString(),[Microsoft.Win32.RegistryValueKind]::String)
    $key.SetValue('AutoRun',$next,$kind)
    $key.SetValue('VSM.AutoRun.Managed',$next,[Microsoft.Win32.RegistryValueKind]::String)
  }}
  $stored=$key.GetValue('AutoRun',$null,$options)
  if ($stored -cne $next) {{ throw 'cmd AutoRun read-back does not match the saved command' }}
  $hash=[Security.Cryptography.SHA256]::Create()
  try {{ $fingerprint=[BitConverter]::ToString($hash.ComputeHash([Text.Encoding]::UTF8.GetBytes($stored))).Replace('-','').ToLowerInvariant() }}
  finally {{ $hash.Dispose() }}
  $delayed=$key.GetValue('EnableDelayedExpansion',$null,$options)
  [pscustomobject]@{{status=$status;kind=$kind.ToString();managed_matches=($stored -ceq $key.GetValue('VSM.AutoRun.Managed',$null,$options));previous_preserved=($key.GetValue('VSM.AutoRun.Previous','',$options) -ceq $original);autorun_length=$stored.Length;autorun_sha256=$fingerprint;default_delayed_expansion=$(if($null -eq $delayed){{'default'}}elseif($delayed -is [int]){{[string]$delayed}}else{{'nonstandard'}})}} | ConvertTo-Json -Compress
}} finally {{ $key.Dispose() }}
"#,
        quote_powershell(registry_key),
        quote_powershell(command)
    )
}

#[cfg(windows)]
pub(crate) fn windows_cmd_path() -> PathBuf {
    PathBuf::from(env::var_os("SystemRoot").unwrap_or_default())
        .join("System32")
        .join("cmd.exe")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_hook_rejects_expansion_before_writing() {
        let home = tempfile::tempdir().unwrap();
        for name in ["!tools!", "100% tools"] {
            let root = home.path().join(name);
            assert!(cmd_activation_command(&root).is_err());
            assert!(persist_cmd_hook(&root, "").is_err());
            assert!(!root.exists());
        }
    }

    #[test]
    fn cmd_startup_uses_ascii_and_utf16_prefix_length() {
        let root = Path::new("工具 & 😀");
        let script = cmd_startup_script(root);
        assert!(script.is_ascii());
        let count = format!("{};", root.join("shims").display())
            .encode_utf16()
            .count();
        assert_eq!(script.matches(&format!("!PATH:~0,{count}!")).count(), 2);
        assert!(script.contains("%~dp0shims;!PATH!"));
    }

    #[cfg(windows)]
    mod windows {
        use super::*;
        use crate::command_setup::tests::{run_registry_script, RegistryKey};
        use std::{fs, os::windows::process::CommandExt, process::Command};

        #[test]
        fn cmd_hook_preserves_autorun_and_refuses_external_changes() {
            let key = RegistryKey::new();
            let locator = quote_powershell(&key.name);
            let root = tempfile::tempdir().unwrap();
            let original = r#"set "ORIGINAL=%USERPROFILE%""#;
            let original_ps = quote_powershell(original);
            run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey({locator});$k.SetValue('AutoRun',{original_ps},[Microsoft.Win32.RegistryValueKind]::ExpandString);$k.Dispose()"));
            assert_eq!(
                persist_cmd_hook_at(root.path(), &key.name, "").unwrap(),
                "added"
            );
            assert_eq!(
                persist_cmd_hook_at(root.path(), &key.name, "").unwrap(),
                "exists"
            );
            let read = format!("$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey({locator});$k.GetValue('AutoRun',$null,[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames);$k.GetValue('VSM.AutoRun.Previous');$k.GetValueKind('AutoRun');$k.Dispose()");
            let result = run_registry_script(&read);
            assert_eq!(
                result,
                format!(
                    "{original} & {}\n{original}\nExpandString",
                    cmd_activation_command(root.path()).unwrap()
                )
            );
            let renamed = root.path().join("existing tools");
            assert_eq!(
                persist_cmd_hook_at(&renamed, &key.name, "").unwrap(),
                "added"
            );
            assert!(run_registry_script(&read).contains(&cmd_activation_command(&renamed).unwrap()));
            run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey({locator},$true);$k.SetValue('AutoRun','echo external');$k.Dispose()"));
            assert!(persist_cmd_hook_at(root.path(), &key.name, "").is_err());
            assert!(run_registry_script(&read).starts_with("echo external\n"));
        }

        fn startup(test: &str, mode: &str, path: &str, pathext: &str) -> String {
            let home = tempfile::tempdir().unwrap();
            let root = home.path().join("home & tools");
            fs::create_dir_all(root.join("shims")).unwrap();
            let helper = root.join(HELPER);
            let batch = home.path().join("test.cmd");
            fs::write(&helper, cmd_startup_script(&root)).unwrap();
            fs::write(&batch, test).unwrap();
            let output = Command::new(windows_cmd_path())
                .env("PATH", path)
                .env("PATHEXT", pathext)
                .env("VSM_TEST_HELPER", helper)
                .raw_arg(format!("/D /U /V:{mode} /S /C \"\"{}\"\"", batch.display()))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            let units: Vec<_> = output
                .stdout
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            String::from_utf16(&units)
                .unwrap()
                .replace(&root.to_string_lossy().to_string(), "<ROOT>")
        }

        fn startup_path(output: &str) -> Option<&str> {
            output.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                key.eq_ignore_ascii_case("PATH").then_some(value)
            })
        }

        #[test]
        fn cmd_startup_preserves_mode_and_literal_path_characters() {
            let script = "@echo off\r\ncall \"%VSM_TEST_HELPER%\"\r\ncall \"%VSM_TEST_HELPER%\"\r\nset PATH\r\nif \"!!\"==\"\" echo delayed-on\r\n";
            for mode in ["OFF", "ON"] {
                let path = r"C:\java !X! & tools;C:\100%\^bin";
                let out = startup(script, mode, path, ".EXE");
                assert_eq!(
                    startup_path(&out),
                    Some(format!("<ROOT>\\shims;{path}").as_str()),
                    "{mode}: {out}"
                );
                assert_eq!(out.contains("delayed-on"), mode == "ON", "{out}");
            }
        }

        #[test]
        fn cmd_startup_repairs_pathext_once() {
            let script = "@echo off\r\ncall \"%VSM_TEST_HELPER%\"\r\ncall \"%VSM_TEST_HELPER%\"\r\nset PATHEXT\r\n";
            for mode in ["OFF", "ON"] {
                let out = startup(script, mode, r"C:\system", ".EXE;.Bat");
                assert_eq!(out.trim(), "PATHEXT=.EXE;.Bat;.CMD");
            }
        }

        #[test]
        fn cmd_startup_logging_failure_does_not_block_activation() {
            let path = r"C:\system";
            let out = startup("@echo off\r\ncall \"%VSM_TEST_HELPER%\"\r\nif errorlevel 1 exit /b 1\r\nset PATH\r\n", "OFF", path, ".EXE");
            assert_eq!(
                startup_path(&out),
                Some(format!("<ROOT>\\shims;{path}").as_str())
            );
        }

        #[test]
        fn cmd_hook_continues_after_existing_batch_startup() {
            let home = tempfile::tempdir().unwrap();
            let existing = home.path().join("existing.cmd");
            fs::write(&existing, "@set \"EXISTING=ran\"\r\n").unwrap();
            let key = RegistryKey::new();
            let locator = quote_powershell(&key.name);
            let original = quote_powershell(&format!("call \"{}\"", existing.display()));
            run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey({locator});$k.SetValue('AutoRun',{original});$k.Dispose()"));
            assert_eq!(
                persist_cmd_hook_at(home.path(), &key.name, "").unwrap(),
                "added"
            );
            let command = run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey({locator});$k.GetValue('AutoRun');$k.Dispose()"));
            let output = Command::new(windows_cmd_path())
                .raw_arg(format!(
                    "/D /V:OFF /S /C \"{command} & set EXISTING & set PATH\""
                ))
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success()
                    && out.contains("EXISTING=ran")
                    && out.contains(&format!("PATH={}\\shims;", home.path().display())),
                "{output:?}"
            );
        }

        #[test]
        fn cmd_startup_overrides_system_path_without_code_page_or_duplicates() {
            let script = "@echo off\r\ncall \"%VSM_TEST_HELPER%\"\r\ncall \"%VSM_TEST_HELPER%\"\r\nset PATH\r\n";
            let out = startup(
                script,
                "OFF",
                r"C:\system Java\bin;C:\Windows\System32",
                ".EXE",
            );
            assert_eq!(
                startup_path(&out),
                Some(r"<ROOT>\shims;C:\system Java\bin;C:\Windows\System32")
            );
            assert_eq!(out.matches("<ROOT>").count(), 1);
        }
    }
}

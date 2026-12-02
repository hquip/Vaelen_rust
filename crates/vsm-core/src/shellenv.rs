//! Port of `internal/core/shellenv.go` (piece 7).

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Write as _,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use anyhow::Context;
use anyhow::{bail, Result};
use vsm_plugin::registry::{get, names};

use crate::{
    activation_status::same_command_file,
    activator::path_dirs,
    env_state::{
        backup_managed_var, normalize_shell, quote_cmd, quote_fish, quote_posix, quote_powershell,
        restore_managed_vars, valid_env_key,
    },
    environment::external_python_venv,
    install_root::find_executable,
    shellenv_fish::fish_path_base,
    Activator,
};

pub const SUPPORTED_SHELLS: &[&str] = &["bash", "zsh", "sh", "fish", "powershell", "pwsh", "cmd"];
const ENV_KEYS: &str = "_VSM_ENV_KEYS";
const MANAGED_VENV: &str = "_VSM_MANAGED_VIRTUAL_ENV";
pub(crate) const HOOK_BEGIN: &str = "# >>> vsm >>>";
pub(crate) const HOOK_END: &str = "# <<< vsm <<<";

fn shell_path(path: &str) -> String {
    if !cfg!(windows) {
        return path.into();
    }
    if let Some((drive, tail)) = path
        .split_once(':')
        .filter(|(drive, _)| drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic())
    {
        format!(
            "/{drive}{}",
            tail.replace('\\', "/"),
            drive = drive.to_ascii_lowercase()
        )
    } else {
        path.replace('\\', "/")
    }
}

fn posix_cmd(command: &str) -> String {
    if command.is_empty() || command == "vsm" {
        "vsm".into()
    } else {
        quote_posix(&shell_path(command))
    }
}

pub fn vsm_command(exe: &str) -> String {
    if exe.is_empty()
        || find_executable(&path_dirs(), "vsm")
            .is_some_and(|p| same_command_file(&p, Path::new(exe)))
    {
        "vsm".into()
    } else {
        exe.into()
    }
}

impl Activator {
    pub fn env_for(&self, start: impl AsRef<Path>) -> (Vec<String>, BTreeMap<String, String>) {
        let plan = self.plan_environment(start).unwrap_or_default();
        (plan.paths, plan.variables)
    }
}

pub fn env_script(
    shell: &str,
    paths: &[String],
    vars: &BTreeMap<String, String>,
) -> Result<String> {
    let sh = normalize_shell(shell)?;
    let inherited = if paths.is_empty() && vars.is_empty() {
        external_python_venv()
            .ok()
            .flatten()
            .and_then(|venv| get("python").map(|python| python.bin_paths(&venv)))
    } else {
        None
    };
    let paths = inherited.as_deref().unwrap_or(paths);
    for (key, value) in vars {
        if !valid_env_key(key) || value.contains(['\0', '\r', '\n']) {
            bail!("unsafe environment variable: {key:?}");
        }
    }
    let keys = vars.keys().cloned().collect::<Vec<_>>().join(" ");
    let managed = vars.get("VIRTUAL_ENV").map_or("", String::as_str);
    let mut script = String::new();
    match sh.as_str() {
        "bash" | "zsh" | "sh" => {
            script.push_str("if [ \"${VSM_PATH_BASE+x}\" != x ]; then export VSM_PATH_BASE=\"$PATH\"; fi\nexport PATH=");
            for path in paths {
                script.push_str(&quote_posix(&shell_path(path)));
                script.push(':');
            }
            script.push_str("\"${VSM_PATH_BASE}\"\n");
            script.push_str(&restore_managed_vars(&sh));
            for (key, value) in vars {
                script.push_str(&backup_managed_var(&sh, key));
                writeln!(script, "export {key}={}", quote_posix(value))?;
            }
            writeln!(
                script,
                "export {ENV_KEYS}={}\nexport {MANAGED_VENV}={}",
                quote_posix(&keys),
                quote_posix(managed)
            )?;
        }
        "fish" => {
            script.push_str(fish_path_base());
            script.push_str("set -gx --path PATH ");
            for path in paths {
                write!(script, "{} ", quote_fish(&shell_path(path)))?;
            }
            script.push_str("$VSM_PATH_BASE\n");
            script.push_str(&restore_managed_vars(&sh));
            for (key, value) in vars {
                script.push_str(&backup_managed_var(&sh, key));
                writeln!(script, "set -gx {key} {}", quote_fish(value))?;
            }
            writeln!(
                script,
                "set -gx {ENV_KEYS} {}\nset -gx {MANAGED_VENV} {}",
                quote_fish(&keys),
                quote_fish(managed)
            )?;
        }
        "powershell" | "pwsh" => {
            script.push_str(
                "if (-not $env:VSM_PATH_BASE) { $env:VSM_PATH_BASE = $env:PATH }\n$env:PATH = ",
            );
            if !paths.is_empty() {
                let sep = if cfg!(windows) { ";" } else { ":" };
                write!(script, "{} + ", quote_powershell(&(paths.join(sep) + sep)))?;
            }
            script.push_str("$env:VSM_PATH_BASE\n");
            script.push_str(&restore_managed_vars(&sh));
            for (key, value) in vars {
                script.push_str(&backup_managed_var(&sh, key));
                writeln!(script, "$env:{key} = {}", quote_powershell(value))?;
            }
            writeln!(
                script,
                "$env:{ENV_KEYS} = {}\n$env:{MANAGED_VENV} = {}",
                quote_powershell(&keys),
                quote_powershell(managed)
            )?;
        }
        "cmd" => {
            script
                .push_str("if not defined VSM_PATH_BASE set \"VSM_PATH_BASE=%PATH%\"\nset \"PATH=");
            if !paths.is_empty() {
                write!(script, "{};", quote_cmd(&paths.join(";")))?;
            }
            script.push_str("%VSM_PATH_BASE%\"\n");
            let mut known = BTreeSet::from(["GOROOT".to_owned(), "JAVA_HOME".into()]);
            known.extend(vars.keys().cloned());
            known.extend(
                env::var(ENV_KEYS)
                    .unwrap_or_default()
                    .split_whitespace()
                    .filter(|k| valid_env_key(k))
                    .map(str::to_owned),
            );
            for tool in names() {
                if let Some(plugin) = get(&tool) {
                    known.extend(plugin.exec_env("").into_keys().filter(|k| valid_env_key(k)));
                }
            }
            for key in known {
                if key == "VIRTUAL_ENV" {
                    script.push_str("if \"%VIRTUAL_ENV%\"==\"%_VSM_MANAGED_VIRTUAL_ENV%\" (\n");
                }
                writeln!(script, "if defined _VSM_HAD_{key} (\n  if \"%_VSM_HAD_{key}%\"==\"1\" (set \"{key}=%_VSM_ORIG_{key}%\") else (set \"{key}=\")\n  set \"_VSM_HAD_{key}=\"\n  set \"_VSM_ORIG_{key}=\"\n)")?;
                if key == "VIRTUAL_ENV" {
                    script.push_str(
                        ")\nset \"_VSM_HAD_VIRTUAL_ENV=\"\nset \"_VSM_ORIG_VIRTUAL_ENV=\"\n",
                    );
                }
            }
            for (key, value) in vars {
                script.push_str(&backup_managed_var(&sh, key));
                writeln!(script, "set \"{key}={}\"", quote_cmd(value))?;
            }
            writeln!(
                script,
                "set \"{ENV_KEYS}={keys}\"\nset \"{MANAGED_VENV}={}\"",
                quote_cmd(managed)
            )?;
            return Ok(script.replace('\n', "\r\n"));
        }
        _ => unreachable!("shell validated"),
    }
    Ok(script)
}

pub fn hook_script(shell: &str, shims_dir: &str, vsm_cmd: &str) -> Result<String> {
    let sh = normalize_shell(shell)?;
    let vsm_cmd = if vsm_cmd.is_empty() { "vsm" } else { vsm_cmd };
    let script = match sh.as_str() {
        "bash" | "zsh" | "sh" => {
            let shims = quote_posix(&shell_path(shims_dir));
            let cmd = posix_cmd(vsm_cmd);
            let mut script = format!(
                r#"case ":$PATH:" in *:{shims}:*) ;; *) export PATH={shims}:"$PATH" ;; esac
if [ "${{VSM_PATH_BASE+x}}" != x ]; then export VSM_PATH_BASE="$PATH"; fi

_vsm_hook() {{ eval "$({cmd} env {sh})"; }}
"#
            );
            match sh.as_str() {
                "bash" => script.push_str(r#"case "${PROMPT_COMMAND:-}" in *_vsm_hook*) ;; *) PROMPT_COMMAND="_vsm_hook;${PROMPT_COMMAND:-}" ;; esac
"#),
                "zsh" => script.push_str("autoload -U add-zsh-hook 2>/dev/null && { add-zsh-hook chpwd _vsm_hook; add-zsh-hook precmd _vsm_hook; }\n"),
                _ => {}
            }
            script.push_str("_vsm_hook");
            script
        }
        "fish" => {
            let cmd = if vsm_cmd == "vsm" {
                vsm_cmd.into()
            } else {
                quote_fish(&shell_path(vsm_cmd))
            };
            let dir = quote_fish(&shell_path(shims_dir));
            format!(
                r#"{base}if type -q fish_add_path
    fish_add_path --global --path --move {dir}
else
    set -l _vsm_other_paths
    for _vsm_path in $PATH
        if test "$_vsm_path" != {dir}
            set -a _vsm_other_paths "$_vsm_path"
        end
    end
    set -gx --path PATH {dir} $_vsm_other_paths
end
set -l _vsm_base_paths
for _vsm_path in $VSM_PATH_BASE
    if test "$_vsm_path" != {dir}
        set -a _vsm_base_paths "$_vsm_path"
    end
end
set -gx --path VSM_PATH_BASE {dir} $_vsm_base_paths
function _vsm_hook --on-variable PWD
    {cmd} env fish | source
    set -g _VSM_FISH_REFRESHED_PWD "$PWD"
end
function _vsm_prompt --on-event fish_prompt
    if set -q _VSM_FISH_REFRESHED_PWD; and test "$_VSM_FISH_REFRESHED_PWD" = "$PWD"
        set -e _VSM_FISH_REFRESHED_PWD
        return
    end
    _vsm_hook
    set -e _VSM_FISH_REFRESHED_PWD
end
_vsm_hook"#,
                base = fish_path_base()
            )
        }
        "powershell" | "pwsh" => {
            let cmd = if vsm_cmd == "vsm" {
                vsm_cmd.into()
            } else {
                format!("& {}", quote_powershell(vsm_cmd))
            };
            let dir = quote_powershell(shims_dir);
            let trimmed = quote_powershell(shims_dir.trim_end_matches(['\\', '/']));
            format!(
                r#"$env:PATH = (@({dir}) + @($env:PATH -split [regex]::Escape([string][IO.Path]::PathSeparator) | Where-Object {{ $_ -and $_.TrimEnd('\','/') -ine {trimmed} }})) -join [IO.Path]::PathSeparator
if (-not (Test-Path env:VSM_PATH_BASE)) {{ $env:VSM_PATH_BASE = $env:PATH }}
function global:_vsm_refresh {{
    $vsmExitCode = $global:LASTEXITCODE
    try {{ {cmd} env powershell | Out-String | ForEach-Object {{ if ($_) {{ Invoke-Expression $_ }} }} }}
    finally {{ $global:LASTEXITCODE = $vsmExitCode }}
}}
if (-not (Get-Variable _VSM_OriginalPrompt -Scope Global -ErrorAction SilentlyContinue)) {{
    $vsmPreviousPrompt = if (Test-Path Function:prompt) {{ (Get-Item Function:prompt).ScriptBlock }} else {{ $null }}
    $vsmLegacyPrompt = $vsmPreviousPrompt -and $vsmPreviousPrompt.ToString().Contains('env powershell | Out-String | Invoke-Expression') -and $vsmPreviousPrompt.ToString().Contains('PS $($executionContext.SessionState.Path.CurrentLocation)> ')
    $global:_VSM_OriginalPrompt = if ($vsmPreviousPrompt -and -not $vsmLegacyPrompt) {{ $vsmPreviousPrompt }} else {{ {{ "PS $($executionContext.SessionState.Path.CurrentLocation)> " }} }}
    Remove-Variable vsmPreviousPrompt,vsmLegacyPrompt -ErrorAction SilentlyContinue
}}
function global:prompt {{ _vsm_refresh; & $global:_VSM_OriginalPrompt }}
_vsm_refresh
"#
            )
        }
        "cmd" => format!("set \"PATH={};%PATH%\"", quote_cmd(shims_dir)),
        _ => unreachable!("shell validated"),
    };
    Ok(script)
}

pub fn default_shell() -> &'static str {
    let path = env::var_os("SHELL").unwrap_or_default();
    match Path::new(&path).file_name().and_then(|name| name.to_str()) {
        Some("bash") => "bash",
        Some("zsh") => "zsh",
        Some("fish") => "fish",
        _ if cfg!(target_os = "macos") => "zsh",
        _ => "bash",
    }
}

pub fn shell_rc_file(shell: &str, home: impl AsRef<Path>) -> Result<PathBuf> {
    let home = home.as_ref();
    Ok(match shell {
        "zsh" => env::var_os("ZDOTDIR")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.to_path_buf())
            .join(".zshrc"),
        "bash" if cfg!(target_os = "macos") => home.join(".bash_profile"),
        "bash" => home.join(".bashrc"),
        "fish" => env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
            .join("fish/config.fish"),
        _ => bail!("不支持自动写入 {shell} 的配置文件（支持 bash/zsh/fish）"),
    })
}

pub fn persist_shell_hook(shell: &str, vsm_cmd: &str) -> Result<(PathBuf, String)> {
    if cfg!(windows) {
        bail!("Windows 请使用 PersistShimsPath");
    }
    let home = crate::paths::home_dir()?;
    let path = shell_rc_file(shell, home)?;
    let status = persist_shell_hook_at(shell, vsm_cmd, &path)?;
    Ok((path, status.into()))
}

fn persist_shell_hook_at(shell: &str, vsm_cmd: &str, path: &Path) -> Result<&'static str> {
    let vsm_cmd = if vsm_cmd.is_empty() { "vsm" } else { vsm_cmd };
    let line = if shell == "fish" {
        let cmd = if vsm_cmd == "vsm" {
            vsm_cmd.into()
        } else {
            quote_fish(vsm_cmd)
        };
        format!("{cmd} activate fish | source")
    } else {
        format!("eval \"$({} activate {shell})\"", posix_cmd(vsm_cmd))
    };
    let existing = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e.into()),
    };
    if String::from_utf8_lossy(&existing).contains(HOOK_BEGIN) {
        return Ok("exists");
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    if !existing.is_empty() && !existing.ends_with(b"\n") {
        writeln!(file)?;
    }
    write!(file, "\n{HOOK_BEGIN}\n# 由 vsm 自动添加：启用 shims 与进目录自动切换版本（删除整个区块即可撤销）\n{line}\n{HOOK_END}\n")?;
    Ok("added")
}

pub fn persist_shims_path(shims_dir: &str, operation_id: &str) -> Result<String> {
    persist_shims_path_at(shims_dir, "Environment", true, operation_id)
}

#[cfg(not(windows))]
pub(crate) fn persist_shims_path_at(
    _shims_dir: &str,
    _registry_key: &str,
    _broadcast_unchanged: bool,
    _operation_id: &str,
) -> Result<String> {
    bail!("PersistShimsPath 仅用于 Windows；其它平台见 PersistShellHook");
}

#[cfg(windows)]
pub(crate) fn persist_shims_path_at(
    shims_dir: &str,
    registry_key: &str,
    broadcast_unchanged: bool,
    operation_id: &str,
) -> Result<String> {
    use serde_json::json;
    use vsm_logging::{new_operation_id, record, start, Fields};
    let operation_id = if operation_id.is_empty() {
        new_operation_id()
    } else {
        operation_id.into()
    };
    let mut fields = Fields::from([
        ("operation_id".into(), json!(operation_id)),
        ("shims_dir".into(), json!(shims_dir)),
        ("target".into(), json!("user-path")),
        ("process_path_changes".into(), json!(false)),
    ]);
    let finish = start("activation", "user-path.persist", fields.clone());
    let broadcast = if registry_key == "Environment" {
        WINDOWS_ENVIRONMENT_BROADCAST
    } else {
        ""
    };
    let script = shims_path_script(shims_dir, registry_key, broadcast_unchanged, broadcast);
    let result = crate::sysproc_windows::powershell(Path::new("powershell.exe"), &script)
        .context("写入用户 PATH 失败")
        .map(|out| String::from_utf8_lossy(&out).trim().to_owned());
    if let Ok(status) = &result {
        fields.insert("status".into(), json!(status));
        record("info", "activation", "user-path.result", fields);
    }
    finish(result.as_ref().err());
    result
}

#[cfg(windows)]
const WINDOWS_ENVIRONMENT_BROADCAST: &str = r#"Add-Type -Namespace Vsm -Name EnvironmentBroadcast -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet=System.Runtime.InteropServices.CharSet.Unicode, SetLastError=true)]
public static extern System.IntPtr SendMessageTimeout(System.IntPtr window, uint message, System.UIntPtr parameter, string name, uint flags, uint timeout, out System.UIntPtr result);
'@
$broadcastResult=[UIntPtr]::Zero
[void][Vsm.EnvironmentBroadcast]::SendMessageTimeout([IntPtr]0xffff,0x1a,[UIntPtr]::Zero,'Environment',2,2000,[ref]$broadcastResult)"#;

#[cfg(any(windows, test))]
fn shims_path_script(
    shims_dir: &str,
    registry_key: &str,
    broadcast_unchanged: bool,
    broadcast: &str,
) -> String {
    format!(
        r#"$ErrorActionPreference='Stop'
$d={}
$expected=[IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($d.Trim('"'))).TrimEnd('\','/')
$key=[Microsoft.Win32.Registry]::CurrentUser.CreateSubKey({})
try {{
$options=[Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames
$p=$key.GetValue('Path','',$options)
if ($p -isnot [string]) {{ throw 'User PATH is not a string; left unchanged' }}
$kind=if($null -eq $key.GetValue('Path',$null,$options)){{[Microsoft.Win32.RegistryValueKind]::ExpandString}}else{{$key.GetValueKind('Path')}}
$parts=@($p -split ';' | Where-Object {{ $_ -ne '' }})
$parts=@($parts | Where-Object {{
  try {{ [IO.Path]::GetFullPath([Environment]::ExpandEnvironmentVariables($_.Trim('"'))).TrimEnd('\','/') -ine $expected }}
  catch {{ $true }}
}})
$next=(@($d)+$parts) -join ';'
$changed=$next -cne $p
if ($changed) {{
  $key.SetValue('Path',$next,$kind)
  if ($key.GetValue('Path',$null,$options) -cne $next) {{ throw 'User PATH read-back mismatch' }}
}}
if ($changed -or ${}) {{
{}
}}
if ($changed) {{ 'added' }} else {{ 'exists' }}
}} finally {{ $key.Dispose() }}"#,
        quote_powershell(shims_dir),
        quote_powershell(registry_key),
        broadcast_unchanged,
        broadcast
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run(mut cmd: Command, flag: &str, script: &str) -> String {
        let out = cmd
            .env_remove("VIRTUAL_ENV")
            .env_remove("VSM_PATH_BASE")
            .env_remove(ENV_KEYS)
            .env_remove("GOROOT")
            .env_remove("JAVA_HOME")
            .args([flag, script])
            .output()
            .unwrap();
        let errors = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && errors.is_empty(),
            "{}\n{errors}",
            out.status
        );
        String::from_utf8(out.stdout).unwrap().replace("\r\n", "\n")
    }

    #[test]
    fn env_script_restores_path_when_no_tool_active() {
        for shell in SUPPORTED_SHELLS {
            assert!(env_script(shell, &[], &BTreeMap::new())
                .unwrap()
                .contains("VSM_PATH_BASE"));
        }
    }

    #[test]
    fn env_script_rejects_unknown_shell() {
        assert!(env_script("nosuchshell", &[], &BTreeMap::new()).is_err());
        assert!(hook_script("nosuchshell", "/tmp/shims", "").is_err());
        assert!(env_script(
            "bash",
            &[],
            &BTreeMap::from([("PATH".into(), "unsafe".into())])
        )
        .is_err());
    }

    #[test]
    fn posix_quotes_are_not_nested_in_double_quotes() {
        let script = env_script("bash", &["/opt/go/bin".into()], &BTreeMap::new()).unwrap();
        assert!(script.contains(r#"export PATH='/opt/go/bin':"${VSM_PATH_BASE}""#));
    }

    #[test]
    fn shell_path_converts_windows_drives() {
        assert_eq!(shell_path("/opt/go/bin"), "/opt/go/bin");
        if cfg!(windows) {
            assert_eq!(shell_path(r"D:\Tools\go\bin"), "/d/Tools/go/bin");
        }
    }

    #[test]
    fn env_script_executes_in_posix_shells() {
        let dirs = ["$tools/it's bin".into(), "another \u{60}bin".into()];
        let vars = BTreeMap::from([
            ("GOROOT".into(), "go $x 'dir'".into()),
            ("JAVA_HOME".into(), "managed".into()),
        ]);
        for name in ["bash", "sh", "zsh"] {
            let bin = if cfg!(windows) {
                let git_bash = Path::new(r"C:\Program Files\Git\bin\bash.exe");
                if name != "bash" || !git_bash.is_file() {
                    continue;
                }
                git_bash.to_path_buf()
            } else {
                let Some(bin) = find_executable(&path_dirs(), name) else {
                    continue;
                };
                bin
            };
            let enter = env_script(name, &dirs, &vars).unwrap();
            let leave = env_script(name, &[], &BTreeMap::new()).unwrap();
            let script = format!(
                r#"set -e
export VSM_PATH_BASE=/usr/bin:/bin JAVA_HOME=original
{enter}
printf '%s\n' "$PATH" "$GOROOT" "$JAVA_HOME"
{leave}
printf '%s\n' "$PATH" "${{GOROOT-unset}}" "$JAVA_HOME"
"#
            );
            assert_eq!(run(Command::new(bin), "-c", &script), "$tools/it's bin:another \u{60}bin:/usr/bin:/bin\ngo $x 'dir'\nmanaged\n/usr/bin:/bin\nunset\noriginal\n");
        }
    }

    #[test]
    fn env_script_executes_in_fish() {
        let Some(bin) = find_executable(&path_dirs(), "fish") else {
            return;
        };
        let dir = "tool ' $bin";
        let enter = env_script(
            "fish",
            &[dir.into()],
            &BTreeMap::from([("GOROOT".into(), dir.into())]),
        )
        .unwrap();
        let leave = env_script("fish", &[], &BTreeMap::new()).unwrap();
        let script = format!(
            r#"set -gx --path VSM_PATH_BASE /usr/bin /bin
{enter}
test (count $PATH) -eq 3; or exit 1
test "$PATH[1]" = {dir}; or exit 2
test "$GOROOT" = {dir}; or exit 3
{leave}
test (count $PATH) -eq 2; or exit 4
set -q GOROOT; and exit 5
echo OK
"#,
            dir = quote_fish(dir)
        );
        assert_eq!(run(Command::new(bin), "-c", &script), "OK\n");
    }

    fn powershell_for_test() -> Option<Command> {
        ["pwsh", "powershell"]
            .iter()
            .find_map(|name| find_executable(&path_dirs(), name))
            .map(|bin| {
                let mut cmd = Command::new(bin);
                cmd.args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-ExecutionPolicy",
                    "Bypass",
                ]);
                cmd
            })
    }

    #[test]
    fn env_script_executes_in_powershell() {
        let Some(shell) = powershell_for_test() else {
            return;
        };
        let dir = "tools $hi ' dir";
        let enter = env_script(
            "pwsh",
            &[dir.into()],
            &BTreeMap::from([("GOROOT".into(), dir.into())]),
        )
        .unwrap();
        let leave = env_script("pwsh", &[], &BTreeMap::new()).unwrap();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
$env:VSM_PATH_BASE='baseline'
{enter}
[Console]::WriteLine($env:PATH)
[Console]::WriteLine($env:GOROOT)
{leave}
[Console]::WriteLine($env:PATH)
[Console]::WriteLine([string]::IsNullOrEmpty($env:GOROOT))
"#
        );
        let sep = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(
            run(shell, "-Command", &script),
            format!("{dir}{sep}baseline\n{dir}\nbaseline\nTrue\n")
        );
    }

    #[test]
    fn powershell_hook_applies_immediately_and_preserves_prompt() {
        let Some(shell) = powershell_for_test() else {
            return;
        };
        let home = tempfile::tempdir().unwrap();
        let state = home.path().join("state");
        let cli = home.path().join("fake ' $cli.ps1");
        let state_path = quote_powershell(&state.to_string_lossy());
        fs::write(
            &cli,
            format!("[IO.File]::ReadAllText({state_path})\n$global:LASTEXITCODE = 99"),
        )
        .unwrap();
        let managed = |value: &str| {
            env_script(
                "powershell",
                &[],
                &BTreeMap::from([("JAVA_HOME".into(), value.into())]),
            )
            .unwrap()
        };
        fs::write(&state, managed("first")).unwrap();
        let hook = hook_script("pwsh", "some shims", &cli.to_string_lossy()).unwrap();
        let script = format!(
            r#"$ErrorActionPreference='Stop'
function global:prompt {{ 'custom> ' }}
$global:LASTEXITCODE=42
{hook}
[Console]::WriteLine($env:JAVA_HOME)
[IO.File]::WriteAllText({state_path}, {})
[Console]::WriteLine((prompt))
[Console]::WriteLine($env:JAVA_HOME)
{hook}
[Console]::WriteLine((prompt))
[Console]::WriteLine($global:LASTEXITCODE)
"#,
            quote_powershell(&managed("second"))
        );
        assert_eq!(
            run(shell, "-Command", &script),
            "first\ncustom> \nsecond\ncustom> \n42\n"
        );
    }

    #[cfg(windows)]
    #[test]
    fn env_script_executes_in_cmd() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("run.cmd");
        let code = env_script("cmd", &[r"C:\100%\bin".into()], &BTreeMap::new()).unwrap();
        fs::write(
            &path,
            format!("@echo off\r\nset \"VSM_PATH_BASE=C:\\base\"\r\n{code}echo PATH=%PATH%\r\n"),
        )
        .unwrap();
        let result = Command::new(crate::cmd_profile::windows_cmd_path())
            .args(["/D", "/V:OFF", "/C"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            result.status.success()
                && String::from_utf8_lossy(&result.stdout).contains("PATH=C:\\100%\\bin;C:\\base"),
            "{result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hook_script_runs_with_absolute_vsm_path() {
        let Some(bash) = find_executable(&path_dirs(), "bash") else {
            return;
        };
        let home = tempfile::tempdir().unwrap();
        let cli = home.path().join("my $tools 'vsm'");
        let shims = home.path().join("my shims");
        crate::activator::tests::write_executable(
            &cli,
            "#!/bin/sh\nprintf '%s\\n' 'export VSM_HOOK_RAN=yes'\n",
        );
        let hook = hook_script("bash", &shims.to_string_lossy(), &cli.to_string_lossy()).unwrap();
        let out = run(
            Command::new(bash),
            "-c",
            &format!("{hook}\nprintf '%s\\n%s\\n' \"$VSM_HOOK_RAN\" \"$PATH\""),
        );
        assert!(
            out.starts_with(&format!("yes\n{}:", shims.display())),
            "{out}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prompt_hooks_refresh_without_directory_change() {
        for sh in ["zsh", "fish"] {
            let Some(bin) = find_executable(&path_dirs(), sh) else {
                continue;
            };
            let home = tempfile::tempdir().unwrap();
            let state = home.path().join("state");
            let cli = home.path().join("fake cli");
            let shims = home.path().join("shims");
            fs::create_dir(&shims).unwrap();
            crate::activator::tests::write_executable(
                &cli,
                &format!(
                    "#!/bin/sh\n/bin/cat {}\n",
                    quote_posix(&state.to_string_lossy())
                ),
            );
            let command = if sh == "fish" {
                "set -gx JAVA_HOME"
            } else {
                "export JAVA_HOME="
            };
            let assignment = |val| {
                if sh == "fish" {
                    format!("{command} {val}")
                } else {
                    format!("{command}{val}")
                }
            };
            fs::write(&state, assignment("first") + "\n").unwrap();
            let hook = hook_script(sh, &shims.to_string_lossy(), &cli.to_string_lossy()).unwrap();
            let prompt = if sh == "fish" {
                "emit fish_prompt"
            } else {
                "for fn in $precmd_functions; do $fn; done"
            };
            let initial = if sh == "fish" { prompt } else { "" };
            let script = format!("{hook}\n{initial}\nprintf '%s\\n' \"$JAVA_HOME\"\nprintf '%s\\n' {} > {}\n{prompt}\nprintf '%s\\n' \"$JAVA_HOME\"",
                quote_posix(&assignment("second")), quote_posix(&state.to_string_lossy()));
            assert_eq!(
                run(Command::new(bin), "-c", &script)
                    .replace("\x1b[?2004h", "")
                    .replace("\x1b[?2004l", ""),
                "first\nsecond\n",
                "{sh}"
            );
        }
    }

    #[test]
    fn persist_shell_hook_is_idempotent() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(".zshrc");
        fs::write(&path, "alias ll='ls -l'").unwrap();
        assert_eq!(
            persist_shell_hook_at("zsh", "/my 'cli'", &path).unwrap(),
            "added"
        );
        assert_eq!(
            persist_shell_hook_at("zsh", "/my 'cli'", &path).unwrap(),
            "exists"
        );
        let rc = fs::read_to_string(path).unwrap();
        assert!(rc.starts_with("alias ll='ls -l'\n"));
        assert_eq!(rc.matches(HOOK_BEGIN).count(), 1);
        assert!(rc.contains(&format!(
            "eval \"$({} activate zsh)\"",
            posix_cmd("/my 'cli'")
        )));
    }

    #[test]
    fn shell_rc_file() {
        let home = tempfile::tempdir().unwrap();
        let want = if cfg!(target_os = "macos") {
            ".bash_profile"
        } else {
            ".bashrc"
        };
        assert_eq!(
            super::shell_rc_file("bash", home.path()).unwrap(),
            home.path().join(want)
        );
        assert!(super::shell_rc_file("fish", home.path())
            .unwrap()
            .ends_with("fish/config.fish"));
        assert!(super::shell_rc_file("zsh", home.path())
            .unwrap()
            .ends_with(".zshrc"));
        assert!(super::shell_rc_file("sh", home.path()).is_err());
    }

    #[test]
    fn explicit_path_activation_notifies_when_user_path_is_unchanged() {
        let explicit = shims_path_script("shims & tools", "Environment", true, "'notified'");
        let passive = shims_path_script("shims & tools", "Environment", false, "'notified'");
        assert!(explicit.contains("if ($changed -or $true) {\n'notified'\n}"));
        assert!(passive.contains("if ($changed -or $false) {\n'notified'\n}"));
        assert!(explicit.contains("if ($changed) {\n  $key.SetValue"));
        #[cfg(windows)]
        {
            use crate::command_setup::tests::{run_registry_script, RegistryKey};
            let key = RegistryKey::new();
            for (explicit, expected) in [
                (false, "notified\nadded"),
                (false, "exists"),
                (true, "notified\nexists"),
            ] {
                let script =
                    shims_path_script(r"C:\shims & tools", &key.name, explicit, "'notified'");
                assert_eq!(run_registry_script(&script), expected);
            }
            run_registry_script(&format!("$k=[Microsoft.Win32.Registry]::CurrentUser.OpenSubKey({},$true);$k.SetValue('Path',42,[Microsoft.Win32.RegistryValueKind]::DWord);$k.Dispose()", quote_powershell(&key.name)));
            let script = shims_path_script(r"C:\shims & tools", &key.name, true, "'notified'");
            assert_eq!(
                run_registry_script(&format!(
                    "try {{ {script}\n }} catch {{ $_.Exception.Message }}"
                )),
                "User PATH is not a string; left unchanged"
            );
        }
    }
}

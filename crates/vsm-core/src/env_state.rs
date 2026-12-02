//! Port of `internal/core/env_state.go` (piece 4).

use anyhow::{bail, Result};

pub fn valid_env_key(key: &str) -> bool {
    if key.is_empty()
        || key.as_bytes()[0].is_ascii_digit()
        || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    !matches!(upper.as_str(), "PATH" | "VSM_PATH_BASE") && !upper.starts_with("_VSM_")
}

pub fn normalize_shell(shell: &str) -> Result<String> {
    const SHELLS: [&str; 7] = ["bash", "zsh", "sh", "fish", "powershell", "pwsh", "cmd"];
    let normalized = shell.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok("bash".into());
    }
    if !SHELLS.contains(&normalized.as_str()) {
        bail!("不支持的 shell: {shell}（支持 {}）", SHELLS.join("/"));
    }
    Ok(normalized)
}

pub fn restore_managed_vars(shell: &str) -> String {
    match shell {
        "bash" | "sh" | "zsh" => {
            let list = if shell == "zsh" { "${=_VSM_ENV_KEYS}" } else { "${_VSM_ENV_KEYS:-}" };
            r#"if [ -n "${_VSM_ENV_KEYS:-}" ]; then
  for _vsm_k in "#.to_owned() + list + r#"; do
    case "$_vsm_k" in ''|[0-9]*|*[!a-zA-Z0-9_]*) continue ;; esac
    if [ "$_vsm_k" = VIRTUAL_ENV ] && [ "${VIRTUAL_ENV:-}" != "${_VSM_MANAGED_VIRTUAL_ENV:-}" ]; then
      unset _VSM_HAD_VIRTUAL_ENV _VSM_ORIG_VIRTUAL_ENV
      continue
    fi
    eval '_vsm_had=${_VSM_HAD_'"$_vsm_k"':-0}'
    eval '_vsm_old=${_VSM_ORIG_'"$_vsm_k"'-}'
    if [ "$_vsm_had" = 1 ]; then export "$_vsm_k=$_vsm_old"; else unset "$_vsm_k"; fi
    unset "_VSM_HAD_$_vsm_k" "_VSM_ORIG_$_vsm_k"
  done
  unset _vsm_k _vsm_had _vsm_old
fi
"#
        }
        "fish" => r#"if set -q _VSM_ENV_KEYS
    for _vsm_k in (string split ' ' -- $_VSM_ENV_KEYS)
        if not string match -rq '^[A-Za-z_][A-Za-z0-9_]*$' -- $_vsm_k; continue; end
        if test "$_vsm_k" = VIRTUAL_ENV; and test "$VIRTUAL_ENV" != "$_VSM_MANAGED_VIRTUAL_ENV"
            set -e _VSM_HAD_VIRTUAL_ENV
            set -e _VSM_ORIG_VIRTUAL_ENV
            continue
        end
        set -l _vsm_had _VSM_HAD_$_vsm_k
        set -l _vsm_orig _VSM_ORIG_$_vsm_k
        if set -q $_vsm_had; and test "$$_vsm_had" = 1
            set -gx $_vsm_k "$$_vsm_orig"
        else
            set -e $_vsm_k
        end
        set -e $_vsm_had
        set -e $_vsm_orig
    end
end
"#.into(),
        "powershell" | "pwsh" => r#"if ($env:_VSM_ENV_KEYS) {
  foreach ($_vsm_k in ($env:_VSM_ENV_KEYS -split ' ')) {
    if ($_vsm_k -notmatch '^[A-Za-z_][A-Za-z0-9_]*$') { continue }
    if ($_vsm_k -eq 'VIRTUAL_ENV' -and [string]$env:VIRTUAL_ENV -cne [string]$env:_VSM_MANAGED_VIRTUAL_ENV) {
      Remove-Item env:_VSM_HAD_VIRTUAL_ENV,env:_VSM_ORIG_VIRTUAL_ENV -ErrorAction SilentlyContinue
      continue
    }
    $_vsm_had = [Environment]::GetEnvironmentVariable("_VSM_HAD_$_vsm_k", 'Process')
    $_vsm_old = if ($_vsm_had -eq '1') { [Environment]::GetEnvironmentVariable("_VSM_ORIG_$_vsm_k", 'Process') } else { $null }
    [Environment]::SetEnvironmentVariable($_vsm_k, $_vsm_old, 'Process')
    [Environment]::SetEnvironmentVariable("_VSM_HAD_$_vsm_k", $null, 'Process')
    [Environment]::SetEnvironmentVariable("_VSM_ORIG_$_vsm_k", $null, 'Process')
  }
  Remove-Variable _vsm_k,_vsm_had,_vsm_old -ErrorAction SilentlyContinue
}
"#.into(),
        _ => String::new(),
    }
}

pub fn backup_managed_var(shell: &str, key: &str) -> String {
    if !valid_env_key(key) {
        return String::new();
    }
    match shell {
        "bash" | "sh" | "zsh" => format!("if [ \"${{{key}+x}}\" = x ]; then export _VSM_HAD_{key}=1; export _VSM_ORIG_{key}=\"${{{key}}}\"; else export _VSM_HAD_{key}=0; unset _VSM_ORIG_{key}; fi\n"),
        "fish" => format!("if set -q {key}\n    set -gx _VSM_HAD_{key} 1\n    set -gx _VSM_ORIG_{key} \"${key}\"\nelse\n    set -gx _VSM_HAD_{key} 0\nend\n"),
        "powershell" | "pwsh" => format!("if (Test-Path env:{key}) {{ $env:_VSM_HAD_{key} = '1'; $env:_VSM_ORIG_{key} = $env:{key} }} else {{ $env:_VSM_HAD_{key} = '0' }}\n"),
        "cmd" => format!("if defined {key} (set \"_VSM_HAD_{key}=1\" & set \"_VSM_ORIG_{key}=%{key}%\") else (set \"_VSM_HAD_{key}=0\")\n"),
        _ => String::new(),
    }
}

pub fn switch_notice_script(shell: &str, label: &str) -> Result<String> {
    let shell = normalize_shell(shell)?;
    let message = if label.is_empty() {
        "[vsm] 已还原基础环境".into()
    } else {
        format!("[vsm] {label}")
    };
    let script = match shell.as_str() {
        "bash" | "sh" | "zsh" => format!(
            "if [ \"${{VSM_NOTIFY:-0}}\" = 1 ] && [ \"${{_VSM_ACTIVE_VERSIONS:-}}\" != {label} ]; then printf '%s\\n' {message} >&2; fi\nexport _VSM_ACTIVE_VERSIONS={label}\n",
            label=quote_posix(label), message=quote_posix(&message)
        ),
        "fish" => format!(
            "if test \"$VSM_NOTIFY\" = 1; and test \"$_VSM_ACTIVE_VERSIONS\" != {label}\n    printf '%s\\n' {message} >&2\nend\nset -gx _VSM_ACTIVE_VERSIONS {label}\n",
            label=quote_fish(label), message=quote_fish(&message)
        ),
        "powershell" | "pwsh" => format!(
            "if ($env:VSM_NOTIFY -eq '1' -and $env:_VSM_ACTIVE_VERSIONS -ne {label}) {{ [Console]::Error.WriteLine({message}) }}\n$env:_VSM_ACTIVE_VERSIONS = {label}\n",
            label=quote_powershell(label), message=quote_powershell(&message)
        ),
        "cmd" => format!(
            "if \"%VSM_NOTIFY%\"==\"1\" if not \"%_VSM_ACTIVE_VERSIONS%\"==\"{label}\" echo {message} 1>&2\r\nset \"_VSM_ACTIVE_VERSIONS={label}\"\r\n",
            label=quote_cmd(label), message=quote_cmd(&message)
        ),
        _ => unreachable!(),
    };
    Ok(script)
}

pub fn quote_posix(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

pub fn quote_fish(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

pub fn quote_powershell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

pub fn quote_cmd(value: &str) -> String {
    value.replace('%', "%%")
}

#[cfg(test)]
mod tests {
    use std::{
        fs, io,
        process::{Command, Output},
    };

    use super::*;

    #[test]
    fn environment_invariants_in_real_shells() {
        let mut tested = 0;
        for shell in ["bash", "sh", "zsh", "fish", "powershell", "cmd"] {
            if cfg!(windows) && matches!(shell, "sh" | "zsh" | "fish") {
                continue;
            }
            let a = apply_env(shell, "version-A", Some("java-A"));
            let b = apply_env(shell, "version-B", None);
            let leave = apply_env(shell, "", None);
            let na = switch_notice_script(shell, "go@1.0").unwrap();
            let nb = switch_notice_script(shell, "go@2.0").unwrap();
            let nl = switch_notice_script(shell, "").unwrap();
            let (start, check, end) = match shell {
                "bash" | "sh" | "zsh" => (
                    "export GOROOT=original-root JAVA_HOME=original-java VSM_NOTIFY=1\nunset _VSM_ENV_KEYS _VSM_ACTIVE_VERSIONS\n",
                    "[ \"$JAVA_HOME\" = original-java ] || exit 12\n",
                    "printf 'ROOT=%s\\nJAVA=%s\\n' \"$GOROOT\" \"$JAVA_HOME\"\n",
                ),
                "fish" => (
                    "set -gx GOROOT original-root\nset -gx JAVA_HOME original-java\nset -gx VSM_NOTIFY 1\nset -e _VSM_ENV_KEYS _VSM_ACTIVE_VERSIONS\n",
                    "test $JAVA_HOME = original-java; or exit 12\n",
                    "echo ROOT=$GOROOT\necho JAVA=$JAVA_HOME\n",
                ),
                "powershell" => (
                    "$ErrorActionPreference='Stop'\n$env:GOROOT='original-root';$env:JAVA_HOME='original-java';$env:VSM_NOTIFY='1'\nRemove-Item env:_VSM_ENV_KEYS,env:_VSM_ACTIVE_VERSIONS -ErrorAction SilentlyContinue\n",
                    "if($env:JAVA_HOME -ne 'original-java'){exit 12}\n",
                    "Write-Output ('ROOT='+$env:GOROOT)\nWrite-Output ('JAVA='+$env:JAVA_HOME)\n",
                ),
                "cmd" => (
                    "@echo off\nset \"GOROOT=original-root\"\nset \"JAVA_HOME=original-java\"\nset \"VSM_NOTIFY=1\"\nset \"_VSM_ACTIVE_VERSIONS=\"\n",
                    "if not \"%JAVA_HOME%\"==\"original-java\" exit /b 12\n",
                    "echo ROOT=%GOROOT%\necho JAVA=%JAVA_HOME%\n",
                ),
                _ => unreachable!(),
            };
            let script = format!("{start}{a}{na}{a}{na}{b}{nb}{check}{leave}{nl}{end}");
            let output = match run_shell(shell, &script) {
                Ok(output) => output,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => panic!("{shell}: {e}"),
            };
            tested += 1;
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{shell}: {output:?}");
            assert!(
                stdout.contains("ROOT=original-root") && stdout.contains("JAVA=original-java"),
                "{shell}: {stdout} / {stderr}"
            );
            assert_eq!(stderr.matches("[vsm]").count(), 3, "{shell}: {stderr}");
        }
        assert!(tested > 0, "no supported shells were available");
    }

    fn apply_env(shell: &str, go: &str, java: Option<&str>) -> String {
        let mut entries = Vec::new();
        if !go.is_empty() {
            entries.push(("GOROOT", go));
        }
        if let Some(java) = java {
            entries.push(("JAVA_HOME", java));
        }
        let mut script = restore_managed_vars(shell);
        if shell == "cmd" {
            for key in ["GOROOT", "JAVA_HOME"] {
                script.push_str(&format!("if defined _VSM_HAD_{key} (\n  if \"%_VSM_HAD_{key}%\"==\"1\" (set \"{key}=%_VSM_ORIG_{key}%\") else (set \"{key}=\")\n  set \"_VSM_HAD_{key}=\"\n  set \"_VSM_ORIG_{key}=\"\n)\n"));
            }
        }
        for (key, value) in &entries {
            script.push_str(&backup_managed_var(shell, key));
            write_assignment(&mut script, shell, key, value);
        }
        let keys = entries
            .into_iter()
            .map(|(key, _)| key)
            .collect::<Vec<_>>()
            .join(" ");
        write_assignment(&mut script, shell, "_VSM_ENV_KEYS", &keys);
        script
    }

    fn write_assignment(script: &mut String, shell: &str, key: &str, value: &str) {
        use std::fmt::Write;

        match shell {
            "fish" => writeln!(script, "set -gx {key} {}", quote_fish(value)),
            "powershell" => writeln!(script, "$env:{key} = {}", quote_powershell(value)),
            "cmd" => writeln!(script, "set \"{key}={}\"", quote_cmd(value)),
            _ => writeln!(script, "export {key}={}", quote_posix(value)),
        }
        .unwrap();
    }

    fn run_shell(shell: &str, script: &str) -> io::Result<Output> {
        match shell {
            "bash" if cfg!(windows) => {
                let bash = std::env::var_os("PATH")
                    .iter()
                    .flat_map(std::env::split_paths)
                    .filter(|dir| dir.join("git.exe").is_file())
                    .flat_map(|dir| {
                        ["bash.exe", "../bin/bash.exe", "../usr/bin/bash.exe"]
                            .map(|path| dir.join(path))
                    })
                    .find(|path| path.is_file())
                    .ok_or(io::ErrorKind::NotFound)?;
                Command::new(bash).args(["-c", script]).output()
            }
            "cmd" if !cfg!(windows) => Err(io::ErrorKind::NotFound.into()),
            "cmd" => {
                let dir = tempfile::tempdir()?;
                fs::write(
                    dir.path().join("invariants.bat"),
                    script.replace("\r\n", "\n").replace('\n', "\r\n"),
                )?;
                Command::new("cmd")
                    .current_dir(dir.path())
                    .args(["/D", "/V:OFF", "/C", "invariants.bat"])
                    .output()
            }
            "powershell" => {
                let run = |exe| {
                    Command::new(exe)
                        .args(["-NoProfile", "-NonInteractive", "-Command", script])
                        .output()
                };
                match run("pwsh") {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => run("powershell"),
                    result => result,
                }
            }
            _ => Command::new(shell).args(["-c", script]).output(),
        }
    }

    #[test]
    fn environment_rejects_code_bearing_keys() {
        for sh in ["bash", "zsh", "fish", "powershell", "cmd"] {
            for key in [
                "PATH",
                "VSM_PATH_BASE",
                "_VSM_ENV_KEYS",
                "X;touch injected",
                "X\nY",
            ] {
                assert!(!valid_env_key(key));
                assert!(backup_managed_var(sh, key).is_empty());
            }
        }
    }
}

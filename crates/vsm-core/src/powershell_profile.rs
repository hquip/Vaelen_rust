//! Port of `internal/core/powershell_profile.go` (piece 7).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use vsm_config::toolversions::write_file_atomic;

use crate::{
    env_state::quote_powershell,
    shellenv::{HOOK_BEGIN, HOOK_END},
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerShellProfiles {
    pub paths: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

pub fn powershell_activation_command(vsm_cmd: &str) -> String {
    format!(
        "& {} activate powershell | Out-String | Invoke-Expression",
        quote_powershell(vsm_cmd)
    )
}

#[cfg(not(windows))]
pub fn persist_powershell_hooks(_vsm_cmd: &str) -> Result<PowerShellProfiles> {
    bail!("仅用于 Windows PowerShell 激活");
}

#[cfg(windows)]
pub fn persist_powershell_hooks(vsm_cmd: &str) -> Result<PowerShellProfiles> {
    use crate::{activator::path_dirs, install_root::find_executable, sysproc_windows::powershell};
    if vsm_cmd.is_empty() {
        bail!("未找到配套 VSM CLI");
    }
    #[derive(Deserialize)]
    struct Profile {
        path: PathBuf,
        policy: String,
    }
    let mut result = PowerShellProfiles::default();
    let dirs = path_dirs();
    for shell in ["powershell", "pwsh"] {
        let Some(bin) = find_executable(&dirs, shell) else {
            if shell == "pwsh" {
                continue;
            }
            bail!("{shell} not found on PATH");
        };
        let output = powershell(&bin, "[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false); [pscustomobject]@{path=$PROFILE.CurrentUserCurrentHost;policy=(Get-ExecutionPolicy).ToString()} | ConvertTo-Json -Compress")
            .with_context(|| format!("读取 {shell} 配置位置失败"))?;
        let profile: Profile =
            serde_json::from_slice(output.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&output))?;
        if !profile.path.is_absolute() {
            bail!("{shell} 未返回有效配置文件位置");
        }
        persist_powershell_block(&profile.path, &powershell_activation_command(vsm_cmd))?;
        result.paths.push(profile.path);
        if matches!(profile.policy.as_str(), "Restricted" | "AllSigned") {
            result.warnings.push(format!("{shell} 执行策略为 {}，可能阻止配置加载；VSM 不更改执行策略，可在当前终端手动执行激活命令", profile.policy));
        }
    }
    Ok(result)
}

pub fn persist_powershell_block(path: impl AsRef<Path>, line: &str) -> Result<&'static str> {
    let path = path.as_ref();
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    let encoding = if raw.starts_with(b"\xff\xfe") {
        Encoding::Utf16Le
    } else if raw.starts_with(b"\xfe\xff") {
        Encoding::Utf16Be
    } else if raw.is_empty() || raw.starts_with(b"\xef\xbb\xbf") {
        Encoding::Utf8Bom
    } else {
        Encoding::Utf8
    };
    let mut text = match encoding {
        Encoding::Utf8 | Encoding::Utf8Bom => {
            std::str::from_utf8(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw))
                .with_context(|| {
                    format!(
                        "配置文件不是 UTF-8/UTF-16，请手动添加 VSM 激活命令: {}",
                        path.display()
                    )
                })?
                .into()
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            if raw.len() % 2 != 0 {
                bail!("配置文件 UTF-16 内容损坏: {}", path.display());
            }
            let mut units = Vec::with_capacity((raw.len() - 2) / 2);
            for i in (2..raw.len()).step_by(2) {
                let b = [raw[i], raw[i + 1]];
                units.push(if matches!(encoding, Encoding::Utf16Be) {
                    u16::from_be_bytes(b)
                } else {
                    u16::from_le_bytes(b)
                });
            }
            String::from_utf16(&units)
                .with_context(|| format!("配置文件 UTF-16 内容损坏: {}", path.display()))?
        }
    };
    if text.contains("# SIG # Begin signature block") {
        bail!(
            "PowerShell 配置文件已签名，为保留签名未修改 {}；请在当前终端手动激活 VSM",
            path.display()
        );
    }
    let nl = if raw.is_empty() || text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let block = format!("{HOOK_BEGIN}{nl}{line}{nl}{HOOK_END}");
    let status = match (text.find(HOOK_BEGIN), text.find(HOOK_END)) {
        (Some(begin), Some(end))
            if begin < end
                && text.matches(HOOK_BEGIN).count() == 1
                && text.matches(HOOK_END).count() == 1 =>
        {
            let range = begin..end + HOOK_END.len();
            if text[range.clone()] == block {
                return Ok("exists");
            }
            text.replace_range(range, &block);
            "updated"
        }
        (None, None) => {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push_str(nl);
            }
            text.push_str(nl);
            text.push_str(&block);
            text.push_str(nl);
            "added"
        }
        _ => bail!("VSM 激活区块不完整，请手动检查 {}", path.display()),
    };
    let encoded = match encoding {
        Encoding::Utf8 => text.into_bytes(),
        Encoding::Utf8Bom => [b"\xef\xbb\xbf", text.as_bytes()].concat(),
        Encoding::Utf16Le => [
            b"\xff\xfe".as_slice(),
            &text
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>(),
        ]
        .concat(),
        Encoding::Utf16Be => [
            b"\xfe\xff".as_slice(),
            &text
                .encode_utf16()
                .flat_map(u16::to_be_bytes)
                .collect::<Vec<_>>(),
        ]
        .concat(),
    };
    write_file_atomic(path, &encoded, 0o644)?;
    Ok(status)
}

enum Encoding {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(text: &str, kind: u8) -> Vec<u8> {
        match kind {
            0 => text.as_bytes().to_vec(),
            1 => [b"\xef\xbb\xbf", text.as_bytes()].concat(),
            2 => [
                vec![255, 254],
                text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
            ]
            .concat(),
            _ => [
                vec![254, 255],
                text.encode_utf16().flat_map(u16::to_be_bytes).collect(),
            ]
            .concat(),
        }
    }

    #[test]
    fn powershell_profile_preserves_encoding_and_customizations() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("profile.ps1");
        let prefix = "# 我的终端 😀\r\nfunction prompt { 'dev> ' }\r\n";
        let suffix = "\r\nSet-Alias ll Get-ChildItem\r\n";
        let line = powershell_activation_command("it's $work/vsm.exe");
        assert!(line.starts_with("& 'it''s $work/vsm.exe'"));
        for kind in 0..4 {
            fs::write(
                &path,
                encode(
                    &format!("{prefix}{HOOK_BEGIN}\r\nold stuff\r\n{HOOK_END}{suffix}"),
                    kind,
                ),
            )
            .unwrap();
            assert_eq!(persist_powershell_block(&path, &line).unwrap(), "updated");
            assert_eq!(
                fs::read(&path).unwrap(),
                encode(
                    &format!("{prefix}{HOOK_BEGIN}\r\n{line}\r\n{HOOK_END}{suffix}"),
                    kind
                )
            );
            assert_eq!(persist_powershell_block(&path, &line).unwrap(), "exists");
        }
    }

    #[test]
    fn powershell_profile_new_file_and_append() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("redirected/profile.ps1");
        assert_eq!(
            persist_powershell_block(&path, "activate").unwrap(),
            "added"
        );
        assert!(fs::read(&path).unwrap().starts_with(b"\xef\xbb\xbf\r\n"));
        let original = b"# custom\nWrite-Output 'hello'";
        fs::write(&path, original).unwrap();
        assert_eq!(
            persist_powershell_block(&path, "activate").unwrap(),
            "added"
        );
        assert!(fs::read(&path).unwrap().starts_with(original));
    }

    #[test]
    fn powershell_profile_rejects_unsafe_edits() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("profile.ps1");
        for bad in [
            HOOK_BEGIN.as_bytes(),
            format!("{HOOK_END}\n{HOOK_BEGIN}").as_bytes(),
            format!("{HOOK_BEGIN}{HOOK_BEGIN}{HOOK_END}").as_bytes(),
            b"# SIG # Begin signature block\n# signed content",
            b"\xff\xfe\x01",
            b"\xff\xfe\0\xd8",
            b"\xff\xfe\0\xdc",
            b"\xff\x80",
        ] {
            fs::write(&path, bad).unwrap();
            assert!(
                persist_powershell_block(&path, "activate").is_err(),
                "{bad:?}"
            );
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
    }
}

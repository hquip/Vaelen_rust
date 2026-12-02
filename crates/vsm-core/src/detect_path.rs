//! Port of `internal/core/detect_path.go` (piece 6).

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use crate::detect::{executable_exts, file_name, probe_version, SystemVersion};
use crate::detect_conda::describe_runtime;
use crate::install_root::find_executable;
use crate::safety::{absolute_path, validate_install};

/// Validates a user-selected executable or installation directory. It never
/// guesses a language from an unrelated executable's numeric output.
pub fn inspect_tool_path(tool: &str, path: &str) -> Result<SystemVersion> {
    inspect_tool_path_labeled(tool, path, "")
}

pub fn inspect_tool_path_labeled(tool: &str, path: &str, label: &str) -> Result<SystemVersion> {
    static PYTHON_NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^python[0-9]+(?:\.[0-9]+)*(?:\.exe)?$").unwrap());
    let p = vsm_plugin::registry::get(tool).ok_or_else(|| anyhow!("不支持的工具: {tool}"))?;
    let manual = vsm_plugin::support::version_mode(tool) == "label";
    if manual {
        if label.is_empty() {
            bail!("{tool} 需要手动提供版本标识；仅检查命令路径，不自动读取软件版本");
        }
        validate_install(tool, label)?;
    }
    let path = path.trim();
    if path.is_empty() {
        bail!("请选择安装目录或可执行文件");
    }
    let abs = absolute_path(Path::new(path))?;
    let info = fs::metadata(&abs)?;
    let mut names = if tool == "j" || manual {
        vsm_plugin::registry::detect_commands().remove(tool)
    } else {
        vsm_plugin::registry::probe_commands().remove(tool)
    }
    .unwrap_or_default();
    if names.is_empty() {
        names = vec![tool.to_owned()];
    }
    let abs_text = abs.to_string_lossy().into_owned();
    let base = file_name(&abs_text);
    let regular = info.is_file() && info.len() > 0;
    let mut bin = String::new();
    if info.is_dir() {
        let mut dirs = vec![
            abs_text.clone(),
            abs.join("bin").to_string_lossy().into_owned(),
        ];
        dirs.extend(p.bin_paths(&abs_text));
        if let Some(found) = names.iter().find_map(|name| find_executable(&dirs, name)) {
            bin = found.to_string_lossy().into_owned();
        }
    } else if regular {
        for name in &names {
            for ext in executable_exts() {
                let want = format!("{name}{ext}");
                if base == want || cfg!(windows) && base.eq_ignore_ascii_case(&want) {
                    bin = abs_text.clone();
                }
            }
        }
    }
    if regular && tool == "python" && PYTHON_NAME.is_match(&base) {
        bin = abs_text.clone();
    }
    if bin.is_empty() {
        bail!("路径中找不到 {tool} 的主命令（{}）", names.join(" / "));
    }
    let command = file_name(&bin);
    if manual {
        let mut result = describe_runtime(tool, &command, &bin, label);
        result.version_origin = "label".into();
        return Ok(result);
    }
    match probe_version(tool, &bin) {
        Ok(version) if !version.is_empty() => Ok(describe_runtime(tool, &command, &bin, &version)),
        Ok(_) => bail!("无法读取 {tool} 版本: <nil>"),
        Err(e) => bail!("无法读取 {tool} 版本: {e}"),
    }
}

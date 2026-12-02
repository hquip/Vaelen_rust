//! Port of `internal/core/adopt.go` (piece 6).

use anyhow::{anyhow, bail, Result};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

use crate::detect::{file_exists, real_path, SystemVersion};
use crate::detect_conda::python_root;
use crate::detect_path::inspect_tool_path_labeled;
use crate::installer::Installer;
use crate::receipt::owned_receipt;
use crate::safety::{absolute_path, path_within, same_dir, validate_install};
use vsm_plugin::{Plugin, Target};

const DOCKER_HOST_INSTALL: &str = "Docker 项目的工具由镜像提供；请配置匹配镜像后用 vsm run 执行";

impl Installer {
    /// Inspects a user-selected runtime path and adopts it under `alias` (or
    /// its detected version).
    pub fn adopt_path(&self, tool: &str, path: &str, alias: &str) -> Result<SystemVersion> {
        let support = vsm_plugin::support::support(tool, &Target::current());
        if support.mode == "unavailable" {
            bail!("{}", support.notes);
        }
        if self.paths.project_mode == "docker" {
            bail!(DOCKER_HOST_INSTALL);
        }
        if self.paths.project_mode == "local" {
            bail!("本地隔离模式不链接共享工具，请使用 versions 模式");
        }
        let mut s = inspect_tool_path_labeled(tool, path, alias)?;
        if !alias.is_empty() {
            validate_install(tool, alias)?;
            s.managed_version = alias.to_owned();
        }
        let p = vsm_plugin::registry::get(tool)
            .ok_or_else(|| anyhow!("工具定义 {tool} 已变更，请重试"))?;
        self.adopt(p.as_ref(), s.registry_version(), &s.path)?;
        Ok(s)
    }

    /// Adopts a runtime that already exists on the system: links
    /// `installs/<tool>/<version>` to its real install root (a junction on
    /// Windows, a symlink elsewhere). Uninstalling removes only the link and
    /// never touches the external directory.
    ///
    /// `exec_path` is the detected main executable, e.g. `C:\Java\jdk-21\bin\java.exe`.
    pub fn adopt(&self, p: &dyn Plugin, version: &str, exec_path: &str) -> Result<()> {
        let mut exec_path = exec_path.to_owned();
        if vsm_plugin::support::version_mode(p.name()) == "label" {
            exec_path = inspect_tool_path_labeled(p.name(), &exec_path, version)?.path;
        }
        let support = vsm_plugin::support::support(p.name(), &Target::current());
        if support.mode == "unavailable" {
            bail!("{}", support.notes);
        }
        let mut fields = vsm_logging::Fields::new();
        fields.insert("tool".into(), json!(p.name()));
        fields.insert("version".into(), json!(version));
        fields.insert("mode".into(), json!(self.paths.project_mode));
        fields.insert(
            "version_mode".into(),
            json!(vsm_plugin::support::version_mode(p.name())),
        );
        let finish = vsm_logging::start("core", "adopt", fields);
        let result = self.adopt_checked(p, version, &exec_path);
        finish(result.as_ref().err());
        result
    }

    fn adopt_checked(&self, p: &dyn Plugin, version: &str, exec_path: &str) -> Result<()> {
        if self.paths.project_mode == "docker" {
            bail!(DOCKER_HOST_INSTALL);
        }
        if self.paths.project_mode == "local" {
            bail!("本地隔离模式不链接共享工具；请在项目中独立安装，或使用 versions 模式");
        }
        validate_install(p.name(), version)?;
        if version.is_empty() {
            bail!("纳管 {} 需要版本号", p.name());
        }
        let root = infer_install_root(p, exec_path)?;
        if !fs::metadata(exec_path)?.is_file() {
            bail!("adopt requires a regular executable file");
        }
        let root = absolute_path(Path::new(&root))?;
        drop(self.paths.open_installs(p.name(), true)?);
        if path_within(&self.paths.root, &root)
            || path_within(&root, &self.paths.root)
            || path_within(self.paths.installs(), &root)
        {
            bail!("adopt target overlaps vsm directories");
        }
        self.paths.ensure_dirs()?;
        let dest = self.paths.install_dir(p.name(), version);
        if path_exists(&dest) {
            bail!("{} {} 已存在于 vsm，无需纳管", p.name(), version);
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        link_dir(&root, &dest)
    }
}

/// Infers a version's install root from its executable so that
/// `plugin.bin_paths(root)` covers the executable's directory (`bin` in the
/// root or under `<root>/bin`).
pub(crate) fn infer_install_root(p: &dyn Plugin, exec_path: &str) -> Result<String> {
    if exec_path.is_empty() {
        bail!("缺少可执行文件路径");
    }
    // System package managers often link /usr/bin/java or mvn to another root.
    // Python venv launchers are the exception: their surrounding environment is
    // significant even when the executable links to a shared base interpreter.
    let mut keep_python_prefix = false;
    if p.name() == "python" {
        let root = python_root(exec_path);
        keep_python_prefix = !vsm_plugin::python::conda_prefix(&root).is_empty()
            || file_exists(&Path::new(&root).join("pyvenv.cfg"));
    }
    let exec_path = if keep_python_prefix {
        exec_path.to_owned()
    } else {
        real_path(exec_path)
    };
    let root = vsm_plugin::sdk_metadata::sdk_install_root(p.name(), &exec_path);
    if !root.is_empty() {
        return Ok(root);
    }
    let bin_dir = Path::new(&exec_path).parent().unwrap_or(Path::new(""));
    let parent = bin_dir.parent().unwrap_or(Path::new(""));
    let mut candidates = [bin_dir, parent];
    if bin_dir
        .file_name()
        .is_some_and(|b| b.eq_ignore_ascii_case("bin") || b.eq_ignore_ascii_case("Scripts"))
    {
        candidates = [parent, bin_dir];
    }
    for cand in candidates {
        let cand = cand.to_string_lossy();
        if p.bin_paths(&cand).iter().any(|bp| same_dir(bp, bin_dir)) {
            return Ok(cand.into_owned());
        }
    }
    // Fallback for plugins whose bin path is the root itself.
    Ok(bin_dir.to_string_lossy().into_owned())
}

/// Creates the directory link `link -> target` (a junction on Windows, made
/// through the native API so shell metacharacters are never interpreted).
pub fn link_dir(target: &Path, link: &Path) -> Result<()> {
    let target = absolute_path(target)?;
    #[cfg(windows)]
    junction::create(&target, link)?;
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(&target, link)?;
    Ok(())
}

/// Whether `path` is a symlink or Windows junction (reparse point). Uninstall
/// uses this to remove only the link of an adopted external version.
pub fn is_link(path: &Path) -> bool {
    let Ok(info) = fs::symlink_metadata(path) else {
        return false;
    };
    info.file_type().is_symlink() || fs::read_link(path).is_ok()
}

/// The real location of a version directory and whether vsm owns it:
/// vsm-installed directories and `--path` installs with a matching receipt are
/// owned; adopted system versions (links without a receipt) are not.
pub fn install_target(dir: &Path) -> (PathBuf, bool) {
    if !is_link(dir) {
        return (dir.to_path_buf(), true);
    }
    let mut target = fs::read_link(dir)
        .ok()
        .or_else(|| fs::canonicalize(dir).ok())
        .unwrap_or_default();
    if target.as_os_str().is_empty() {
        return (dir.to_path_buf(), false);
    }
    if !target.is_absolute() {
        target = dir.parent().unwrap_or(Path::new("")).join(target);
    }
    let name = |p: Option<&Path>| {
        p.and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let tool = name(dir.parent());
    let version = name(Some(dir));
    let owned = matches!(owned_receipt(dir, &target, &tool, &version), Ok(Some(_)));
    (target, owned)
}

pub fn path_exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

#[cfg(test)]
#[path = "adopt_tests.rs"]
mod tests;

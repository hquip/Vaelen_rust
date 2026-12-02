//! Port of `internal/core/install_root.go` (piece 4).

use anyhow::{bail, Context, Result};
use serde_json::json;
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use vsm_config::{toolversions::write_file_atomic, ToolVersions};
use vsm_logging::{record, start, Fields};
use vsm_plugin::registry::{detect_commands, get, is_service_tool};

use crate::{
    environment::external_python_venv,
    resolution_scan::optional,
    safety::{absolute_path, same_dir, validate_component},
    Paths, Registry, Resolver,
};

impl Paths {
    pub fn set_install_root(&self, directory: &str) -> Result<Self> {
        let finish = start(
            "activation",
            "install-root.change",
            Fields::from([
                (
                    "old_install_root".into(),
                    json!(self.installs().to_string_lossy()),
                ),
                ("requested_root".into(), json!(directory)),
            ]),
        );
        let result = self.set_install_root_inner(directory);
        finish(result.as_ref().err());
        result
    }

    fn set_install_root_inner(&self, directory: &str) -> Result<Self> {
        if matches!(self.project_mode.as_str(), "local" | "docker") {
            bail!("项目隔离环境使用固定目录，不修改全局安装根目录");
        }
        let directory = directory.trim();
        let mut next = self.clone();
        next.installs_root = if directory.is_empty() {
            None
        } else {
            Some(absolute_path(Path::new(directory))?)
        };
        next.validate_install_root(next.installs())?;
        self.check_install_root_change(&next)?;
        self.ensure_dirs()?;
        next.ensure_dirs()?;
        let file = self.install_root_file();
        if let Some(root) = &next.installs_root {
            write_file_atomic(&file, format!("{}\n", root.display()).as_bytes(), 0o644)?;
        } else if let Err(err) = fs::remove_file(&file) {
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err).context("恢复默认安装目录失败");
            }
        }
        record(
            "info",
            "activation",
            "install-root.changed",
            self.install_root_change_fields(&next),
        );
        Ok(next)
    }

    fn install_root_change_fields(&self, next: &Self) -> Fields {
        Fields::from([
            (
                "old_install_root".into(),
                json!(self.installs().to_string_lossy()),
            ),
            (
                "install_root".into(),
                json!(next.installs().to_string_lossy()),
            ),
            ("files_migrated".into(), json!(false)),
        ])
    }

    fn check_install_root_change(&self, next: &Self) -> Result<()> {
        if same_dir(self.installs(), next.installs()) {
            return Ok(());
        }
        let Some(global) = optional(ToolVersions::load(self.global_tool_versions()))? else {
            return Ok(());
        };
        let current = resolver(self);
        let target = resolver(next);
        let commands = detect_commands();
        let mut missing = Vec::new();
        for tool in global.tools() {
            let tool: &str = tool.as_ref();
            let Some(plugin) = get(tool) else { continue };
            if is_service_tool(tool) {
                continue;
            }
            if tool == "python" && !matches!(external_python_venv(), Ok(None)) {
                continue;
            }
            let spec = global.get(tool).unwrap_or_default();
            let available = |resolver: &Resolver| {
                let resolution = resolver.match_version(tool, spec, "vsm.lock");
                if resolution.version.is_empty() {
                    return false;
                }
                let install = resolver.paths.install_dir(tool, &resolution.version);
                let bins = plugin.bin_paths(&install.to_string_lossy());
                commands.get(tool).is_some_and(|names| {
                    names
                        .iter()
                        .any(|name| find_executable(&bins, name).is_some())
                })
            };
            if available(&current) && !available(&target) {
                missing.push(format!("{tool} {spec}"));
            }
        }
        if !missing.is_empty() {
            let mut fields = self.install_root_change_fields(next);
            fields.insert("missing_global_versions".into(), json!(missing));
            record("warn", "activation", "install-root.change.blocked", fields);
            bail!(
                "安装目录未更改：目标目录缺少当前全局版本 {}。原目录：{}；目标目录：{}。更改查找目录不会迁移已有安装，请先在目标目录准备对应版本，或继续使用原目录",
                missing.join("、"), self.installs().display(), next.installs().display()
            );
        }
        Ok(())
    }
}

fn resolver(paths: &Paths) -> Resolver {
    Resolver {
        paths: paths.clone(),
        registry: Registry {
            paths: paths.clone(),
        },
        ..Default::default()
    }
}

pub(crate) fn find_executable(directories: &[String], name: &str) -> Option<PathBuf> {
    validate_component(name).ok()?;
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    directories
        .iter()
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| Path::new(dir).join(format!("{name}{ext}")))
        })
        .find(|file| executable_file(file))
}

fn executable_file(file: &Path) -> bool {
    let Ok(metadata) = fs::metadata(file) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Activator;

    fn fake_java(paths: &Paths, version: &str, contents: &str) -> PathBuf {
        let exe = paths
            .install_dir("java", version)
            .join("bin")
            .join(if cfg!(windows) { "java.exe" } else { "java" });
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, contents).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        }
        exe
    }

    #[test]
    fn install_root_change_allows_prepared_target_and_broken_root_recovery() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: home.path().into(),
            ..Paths::default()
        };
        fs::write(paths.global_tool_versions(), "java 17.0.12\n").unwrap();
        let original = fake_java(&paths, "17.0.12", "fixture");
        let prepared = tempfile::tempdir().unwrap();
        let root = prepared.path().join("prepared-target");
        let target = Paths {
            installs_root: Some(root.clone()),
            ..paths.clone()
        };
        fake_java(&target, "17.0.12", "target runtime");
        assert!(same_dir(
            paths
                .set_install_root(root.to_str().unwrap())
                .unwrap()
                .installs(),
            &root
        ));
        assert_eq!(Paths::load(paths.root.clone()).unwrap().installs(), root);
        assert_eq!(fs::read_to_string(original).unwrap(), "fixture");
        fs::write(
            paths.install_root_file(),
            prepared.path().join("empty-root").to_str().unwrap(),
        )
        .unwrap();
        let restored = Paths::load(paths.root.clone())
            .unwrap()
            .set_install_root("")
            .unwrap();
        assert_eq!(restored.installs_root, None);
        assert!(same_dir(restored.installs(), paths.installs()));
        assert!(!paths.install_root_file().exists());
    }

    #[test]
    fn install_root_change_rejects_empty_default_and_isolation() {
        let home = tempfile::tempdir().unwrap();
        let current = tempfile::tempdir().unwrap();
        let mut paths = Paths {
            root: home.path().into(),
            installs_root: Some(current.path().into()),
            ..Paths::default()
        };
        fs::write(paths.global_tool_versions(), "java 17.0.12\n").unwrap();
        fake_java(&paths, "17.0.12", "fixture");
        assert!(paths
            .set_install_root("")
            .unwrap_err()
            .to_string()
            .contains("java 17.0.12"));
        for mode in ["local", "docker"] {
            paths.project_mode = mode.into();
            assert!(paths
                .set_install_root(current.path().to_str().unwrap())
                .is_err());
        }
    }

    #[test]
    fn unavailable_version_includes_requirement_root_and_visible_versions() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: home.path().into(),
            ..Paths::default()
        };
        fake_java(&paths, "17.0.12", "fixture");
        fake_java(&paths, "21.0.1", "fixture");
        fs::write(paths.global_tool_versions(), "java 99.0.0\n").unwrap();
        let project = tempfile::tempdir().unwrap();
        let mut resolver = resolver(&paths);
        resolver.boundary = Some(project.path().into());
        let resolution = resolver.resolve_with_env("java", project.path(), |_| None);
        let a = Activator {
            registry: resolver.registry.clone(),
            paths: paths.clone(),
            resolver,
            ..Activator::default()
        };
        let error = a.unavailable_version("java", &resolution);
        assert_eq!(error.spec, "99.0.0");
        assert_eq!(error.source, "全局");
        assert_eq!(error.install_root, paths.installs());
        assert_eq!(error.installed, ["17.0.12", "21.0.1"]);
        for want in [
            "99.0.0",
            paths.installs().to_str().unwrap(),
            "17.0.12",
            "21.0.1",
        ] {
            assert!(error.to_string().contains(want));
        }
    }
}

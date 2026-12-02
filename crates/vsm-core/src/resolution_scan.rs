//! Port of `internal/core/resolution_scan.go` (piece 4).

use anyhow::{bail, Result};
use regex::Regex;
use std::{
    collections::HashMap,
    hash::Hash,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};
use vsm_config::{
    workspace::{load_workspace, WORKSPACE_NAME},
    ToolVersions, Workspace,
};

use crate::{
    resolver_files::project_version_checked,
    safety::{absolute_path, not_found, open_root, path_within, same_dir},
    Project, Resolver,
};

type Cached<T> = std::result::Result<T, Arc<anyhow::Error>>;
type Entries<K, V> = Mutex<HashMap<K, Cached<V>>>;

#[derive(Debug)]
pub struct ResolutionScan {
    start: PathBuf,
    boundary: Option<PathBuf>,
    project: OnceLock<Cached<Option<Project>>>,
    versions: Entries<PathBuf, Option<ToolVersions>>,
    workspaces: Entries<PathBuf, Option<Workspace>>,
    installed: Entries<String, Vec<String>>,
}

impl Resolver {
    pub fn snapshot(&self, start: impl AsRef<Path>) -> Self {
        Self {
            scan: Some(Arc::new(ResolutionScan::new(
                start.as_ref(),
                self.boundary(),
            ))),
            ..self.clone()
        }
    }

    pub fn installed(&self, tool: &str) -> Result<Vec<String>> {
        if let Some(scan) = &self.scan {
            return cached(&scan.installed, tool.to_owned(), || {
                self.registry.installed(tool)
            });
        }
        self.registry.installed(tool)
    }

    pub(crate) fn load_tool_versions(&self, file: &Path) -> Result<Option<ToolVersions>> {
        if let Some(scan) = &self.scan {
            return scan.versions(file);
        }
        optional(ToolVersions::load(file))
    }

    pub fn project_requirement(
        &self,
        tool: &str,
        start: &Path,
    ) -> Result<Option<(String, PathBuf)>> {
        let boundary = self.boundary();
        if let Some(scan) = &self.scan {
            if same_dir(start, &scan.start) && boundary == scan.boundary {
                return scan.find(tool);
            }
        }
        ResolutionScan::new(start, boundary).find(tool)
    }
}

impl ResolutionScan {
    pub(crate) fn new(start: &Path, boundary: Option<PathBuf>) -> Self {
        Self {
            start: start.to_path_buf(),
            boundary,
            project: OnceLock::new(),
            versions: Mutex::default(),
            workspaces: Mutex::default(),
            installed: Mutex::default(),
        }
    }

    pub(crate) fn project(&self) -> Result<Option<Project>> {
        self.project
            .get_or_init(|| {
                find_project_bounded(&self.start, self.boundary.as_deref()).map_err(Arc::new)
            })
            .clone()
            .map_err(anyhow::Error::msg)
    }

    fn versions(&self, file: &Path) -> Result<Option<ToolVersions>> {
        cached(&self.versions, file.to_path_buf(), || {
            optional(ToolVersions::load(file))
        })
    }

    fn workspace(&self, file: &Path) -> Result<Option<Workspace>> {
        cached(&self.workspaces, file.to_path_buf(), || {
            optional(load_workspace(file))
        })
    }

    pub(crate) fn find(&self, tool: &str) -> Result<Option<(String, PathBuf)>> {
        let project = self.project()?;
        let start = absolute_path(&self.start)?;
        for dir in start.ancestors() {
            let path = dir.join(WORKSPACE_NAME);
            if let Some(workspace) = self.workspace(&path)? {
                if let Some(spec) = workspace.tools.get(tool) {
                    return Ok(Some((spec.clone(), path)));
                }
            }
            let path = dir.join(".tool-versions");
            if let Some(versions) = self
                .versions(&path)
                .map_err(|err| anyhow::anyhow!("read {}: {err}", path.display()))?
            {
                if let Some(spec) = versions.get(tool) {
                    return Ok(Some((spec.into(), path)));
                }
                let warnings = versions.warnings();
                if !warnings.is_empty() {
                    bail!(
                        "invalid version declaration in {}: {}",
                        path.display(),
                        warnings.join(", ")
                    );
                }
            }
            if let Some(found) = project_version_checked(tool, dir)? {
                return Ok(Some(found));
            }
            if self.at_boundary(dir, project.as_ref()) {
                break;
            }
        }
        Ok(None)
    }

    pub(crate) fn find_workspace(&self) -> Result<Option<(PathBuf, Workspace)>> {
        let project = self.project()?;
        let start = absolute_path(&self.start)?;
        for dir in start.ancestors() {
            let file = dir.join(WORKSPACE_NAME);
            if let Some(workspace) = self.workspace(&file)? {
                for tool in workspace.tools.keys() {
                    if vsm_plugin::registry::get(tool).is_none() {
                        bail!("vsm.json contains unsupported tool {tool}");
                    }
                }
                return Ok(Some((file, workspace)));
            }
            if self.at_boundary(dir, project.as_ref()) {
                break;
            }
        }
        Ok(None)
    }

    fn at_boundary(&self, dir: &Path, project: Option<&Project>) -> bool {
        project.is_some_and(|p| same_dir(&p.root, dir))
            || self
                .boundary
                .as_ref()
                .is_some_and(|boundary| same_dir(boundary, dir))
    }
}

fn cached<K: Eq + Hash, V: Clone>(
    map: &Entries<K, V>,
    key: K,
    load: impl FnOnce() -> Result<V>,
) -> Result<V> {
    map.lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry(key)
        .or_insert_with(|| load().map_err(Arc::new))
        .clone()
        .map_err(anyhow::Error::msg)
}

pub(crate) fn optional<T>(value: Result<T>) -> Result<Option<T>> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(err) if not_found(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

pub fn find_project_bounded(start: &Path, boundary: Option<&Path>) -> Result<Option<Project>> {
    let start = absolute_path(start)?;
    if boundary.is_some_and(|boundary| !path_within(boundary, &start)) {
        bail!("directory outside bound project");
    }
    for dir in start.ancestors() {
        let result =
            open_root(dir).and_then(|root| root.open(Path::new(".vsm").join("project.json")));
        match result {
            Ok(file) => {
                const LIMIT: usize = 64 * 1024;
                let mut bytes = Vec::new();
                file.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
                if bytes.len() > LIMIT {
                    bail!("project config too large");
                }
                let mut project: Project = serde_json::from_slice(&bytes)?;
                project.validate()?;
                project.root = dir.to_string_lossy().into_owned();
                return Ok(Some(project));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        if boundary.is_some_and(|boundary| same_dir(boundary, dir)) {
            break;
        }
    }
    Ok(None)
}

impl Project {
    pub fn validate(&self) -> Result<()> {
        static IMAGE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/:@-]*$").unwrap());
        if self.schema != 1 {
            bail!("unsupported project environment schema");
        }
        match self.mode.as_str() {
            "versions" | "local" if !self.image.is_empty() => {
                bail!("image is only valid for docker mode")
            }
            "docker" if !IMAGE.is_match(&self.image) => {
                bail!("docker mode needs an explicit --image (for example golang:1.25.11)")
            }
            "versions" | "local" | "docker" => Ok(()),
            mode => bail!("unknown project mode {mode:?} (versions/local/docker)"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Paths, Registry};
    use std::fs;

    #[test]
    fn resolution_snapshot_is_consistent_and_next_operation_sees_changes() {
        let home = tempfile::tempdir().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let paths = Paths {
            root: home.path().into(),
            ..Paths::default()
        };
        for tool in ["go", "java"] {
            for version in ["1.0", "2.0"] {
                fs::create_dir_all(paths.install_dir(tool, version)).unwrap();
            }
        }
        let file = dir.join(".tool-versions");
        fs::write(&file, "go 1.0\njava 1.0\n").unwrap();
        let resolver = Resolver {
            registry: Registry {
                paths: paths.clone(),
            },
            paths,
            ..Resolver::default()
        };
        let snapshot = resolver.snapshot(dir);
        assert_eq!(
            snapshot.resolve_with_env("go", dir, |_| None).version,
            "1.0"
        );
        fs::write(file, "go 1.0\njava 2.0\n").unwrap();
        assert_eq!(
            snapshot.resolve_with_env("java", dir, |_| None).version,
            "1.0"
        );
        assert_eq!(
            resolver
                .snapshot(dir)
                .resolve_with_env("java", dir, |_| None)
                .version,
            "2.0"
        );
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join(".tool-versions"), "java 2.0\n").unwrap();
        assert_eq!(
            snapshot
                .resolve_with_env("java", other.path(), |_| None)
                .version,
            "2.0"
        );
    }

    #[test]
    fn resolution_snapshot_keeps_priority_and_boundary() {
        let home = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("child");
        fs::create_dir(&dir).unwrap();
        let paths = Paths {
            root: home.path().into(),
            ..Paths::default()
        };
        for version in ["1.0", "2.0", "3.0"] {
            fs::create_dir_all(paths.install_dir("go", version)).unwrap();
        }
        fs::write(paths.global_tool_versions(), "go 1.0\n").unwrap();
        fs::write(root.path().join(".tool-versions"), "go 2.0\n").unwrap();
        let mut resolver = Resolver {
            registry: Registry {
                paths: paths.clone(),
            },
            paths,
            boundary: Some(dir.clone()),
            ..Resolver::default()
        };
        assert_eq!(
            resolver
                .snapshot(&dir)
                .resolve_with_env("go", &dir, |_| None)
                .version,
            "1.0"
        );
        assert_eq!(
            resolver
                .snapshot(&dir)
                .resolve_with_env("go", &dir, |name| (name == "VSM_GO_VERSION")
                    .then(|| "3.0".into()))
                .version,
            "3.0"
        );
        resolver.pinned.insert("go".into(), "2.0".into());
        assert_eq!(
            resolver
                .snapshot(&dir)
                .resolve_with_env("go", &dir, |_| Some("3.0".into()))
                .version,
            "2.0"
        );
    }
}

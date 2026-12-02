//! Port of `internal/core/registry.go` (piece 4). `Registry` is a cross-crate contract.

use anyhow::Result;
use cap_std::fs::Dir;
use std::collections::HashSet;
use std::io;
use std::path::Component;

use crate::paths::Paths;
use crate::receipt::owned_receipt;
use crate::safety::{canonical_path, not_found, open_root, relative_within};

/// Index of installed versions under `Paths::installs()`.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    pub paths: Paths,
}

impl Registry {
    pub fn installed(&self, tool: &str) -> Result<Vec<String>> {
        let dir = match self.paths.open_installs(tool, false) {
            Ok(dir) => dir,
            Err(err) if not_found(&err) => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut names = dir_names(&dir, &self.paths.tool_installs(tool))?;
        let containers = self.install_storage_containers(tool, &dir, &names);
        names.retain(|name| !containers.contains(name));
        Ok(names)
    }

    fn install_storage_containers(
        &self,
        tool: &str,
        dir: &Dir,
        names: &[String],
    ) -> HashSet<String> {
        let mut containers = HashSet::new();
        let Ok(root) = canonical_path(self.paths.tool_installs(tool)) else {
            return containers;
        };
        for version in names {
            let Ok(linked) = dir.read_link_contents(version) else {
                continue;
            };
            let linked = self.paths.tool_installs(tool).join(linked);
            let entry = self.paths.install_dir(tool, version);
            if !matches!(owned_receipt(&entry, &linked, tool, version), Ok(Some(_))) {
                continue;
            }
            if let Ok(target) = canonical_path(linked) {
                if let Some(relative) = relative_within(&root, &target) {
                    let mut components = relative.components();
                    if let (Some(Component::Normal(container)), Some(_)) =
                        (components.next(), components.next())
                    {
                        containers.insert(container.to_string_lossy().into_owned());
                    }
                }
            }
        }
        containers
    }

    pub fn is_installed(&self, tool: &str, version: &str) -> bool {
        self.installed(tool)
            .is_ok_and(|names| names.iter().any(|name| name == version))
    }

    pub fn tools(&self) -> Result<Vec<String>> {
        let path = self.paths.installs();
        match open_root(&path) {
            Ok(dir) => Ok(dir_names(&dir, &path)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }
}

fn dir_names(dir: &Dir, path: &std::path::Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in dir.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if !text.starts_with('.') && (entry.file_type()?.is_dir() || path.join(&name).is_dir()) {
            names.push(text.into_owned());
        }
    }
    names.sort_unstable();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_ignores_partial_dirs() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: temp.path().into(),
            ..Default::default()
        };
        for version in ["1.22.0", ".1.23.0.partial"] {
            let bin = paths.install_dir("go", version).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            std::fs::write(bin.join("go"), "x").unwrap();
        }
        assert_eq!(Registry { paths }.installed("go").unwrap(), ["1.22.0"]);
    }
}

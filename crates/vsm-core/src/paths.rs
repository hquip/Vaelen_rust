//! Port of `internal/core/paths.go` (piece 4). `Paths` is a cross-crate contract;
//! piece 4 adds `default_paths`, `ensure_dirs`, `validate_install_root`, etc.

use anyhow::{bail, Result};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use crate::safety::{
    absolute_path, canonical_path, create_dir, open_root, path_within, relative_within,
};

/// Default data directory name under the user's home.
pub const DIR_NAME: &str = ".vsm";

/// VSM on-disk layout; every version lives isolated in `installs/<tool>/<version>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Paths {
    pub root: PathBuf,
    pub project_root: PathBuf,
    pub project_mode: String,
    /// Optional custom global install root (default `root/installs`).
    pub installs_root: Option<PathBuf>,
}

impl Paths {
    pub fn default_paths() -> Result<Self> {
        let root = match env::var_os("VSM_HOME").filter(|value| !value.is_empty()) {
            Some(root) => PathBuf::from(root),
            None => home_dir()?.join(DIR_NAME),
        };
        Self::load(absolute_path(&root)?)
    }

    pub fn load(root: PathBuf) -> Result<Self> {
        let mut paths = Self {
            root,
            ..Self::default()
        };
        match fs::read(paths.install_root_file()) {
            Ok(data) => {
                let text = String::from_utf8_lossy(&data);
                let dir = text.trim();
                if !dir.is_empty() {
                    paths.installs_root = Some(crate::safety::clean_path(&paths.root.join(dir)));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        paths.validate_install_root(paths.installs())?;
        Ok(paths)
    }

    pub fn install_root_file(&self) -> PathBuf {
        self.root.join("install-root")
    }
    pub fn installs(&self) -> PathBuf {
        self.installs_root
            .clone()
            .unwrap_or_else(|| self.root.join("installs"))
    }
    pub fn tool_installs(&self, tool: &str) -> PathBuf {
        self.installs().join(tool)
    }
    pub fn install_dir(&self, tool: &str, version: &str) -> PathBuf {
        self.tool_installs(tool).join(version)
    }
    pub fn shims(&self) -> PathBuf {
        self.root.join("shims")
    }
    pub fn downloads(&self) -> PathBuf {
        self.root.join("downloads")
    }
    pub fn config_file(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn global_tool_versions(&self) -> PathBuf {
        self.root.join(".tool-versions")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        let installs = self.installs();
        self.validate_install_root(&installs)?;
        fs::create_dir_all(&self.root)?;
        let root = open_root(&self.root)?;
        for name in ["shims", "downloads"] {
            create_dir(&root, name)?;
            let metadata = root.symlink_metadata(name)?;
            if !metadata.is_dir() || metadata.is_symlink() {
                bail!("{name} must be an isolated directory, not a link");
            }
            if root.read_link_contents(name).is_ok() {
                bail!("{name} cannot be a junction");
            }
        }
        if let Some(rel) = relative_within(&self.root, &installs) {
            root.create_dir_all(&rel)?;
            let metadata = root.symlink_metadata(&rel)?;
            if !metadata.is_dir() || metadata.is_symlink() {
                bail!("install root cannot be a link");
            }
            if root.read_link_contents(&rel).is_ok() {
                bail!("install root cannot be a junction");
            }
        } else {
            fs::create_dir_all(installs)?;
        }
        Ok(())
    }

    pub fn validate_install_root(&self, dir: impl AsRef<Path>) -> Result<()> {
        let installs = canonical_path(dir)?;
        let root = canonical_path(&self.root)?;
        if installs.parent().is_none() || path_within(&installs, &root) {
            bail!("install root must not be a filesystem root or contain VSM_HOME");
        }
        for name in ["shims", "downloads", "plugins", "logs"] {
            let reserved = root.join(name);
            if path_within(&reserved, &installs) || path_within(&installs, &reserved) {
                bail!("install root overlaps vsm {name} directory");
            }
        }
        Ok(())
    }
}

pub fn default_paths() -> Result<Paths> {
    Paths::default_paths()
}

pub(crate) fn home_dir() -> Result<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    Ok(PathBuf::from(
        env::var_os(key)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow::anyhow!("${key} is not defined"))?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_honours_custom_install_root() {
        let mut p = Paths {
            root: PathBuf::from("/h/.vsm"),
            ..Default::default()
        };
        assert_eq!(
            p.install_dir("go", "1.22.0"),
            PathBuf::from("/h/.vsm/installs/go/1.22.0")
        );
        p.installs_root = Some(PathBuf::from("/d/installs"));
        assert_eq!(p.tool_installs("node"), PathBuf::from("/d/installs/node"));
        assert_eq!(p.shims(), PathBuf::from("/h/.vsm/shims"));
    }

    #[test]
    fn install_root_cannot_alias_shims() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: home.path().into(),
            ..Paths::default()
        };
        paths.ensure_dirs().unwrap();
        let other = tempfile::tempdir().unwrap();
        let alias = other.path().join("alias");
        if !crate::safety::tests::link_dir(&paths.shims(), &alias) {
            return;
        }
        assert!(paths
            .validate_install_root(alias)
            .unwrap_err()
            .to_string()
            .contains("overlaps vsm shims"));
    }
}

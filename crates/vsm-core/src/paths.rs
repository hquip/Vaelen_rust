//! Port of `internal/core/paths.go` (piece 4). `Paths` is a cross-crate contract;
//! piece 4 adds `default_paths`, `ensure_dirs`, `validate_install_root`, etc.

use std::path::PathBuf;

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
}

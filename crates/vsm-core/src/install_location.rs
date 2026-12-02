//! Port of `internal/core/install_location.go` (piece 4).

use anyhow::{bail, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::{
    safety::{canonical_path, path_within, same_dir, validate_component},
    Paths,
};

impl Paths {
    pub fn normalize_install_base(&self, tool: &str, custom_dir: &str) -> Result<Option<PathBuf>> {
        validate_component(tool)?;
        let custom_dir = custom_dir.trim();
        if custom_dir.is_empty() {
            return Ok(None);
        }
        let base = canonical_path(custom_dir)?;
        if !self.root.as_os_str().is_empty()
            && path_within(canonical_path(self.downloads())?, &base)
        {
            bail!("安装位置不能位于下载缓存中");
        }
        let installs = canonical_path(self.installs())?;
        if same_dir(&base, &installs) || same_dir(&base, installs.join(tool)) {
            return Ok(None);
        }
        if path_within(&installs, &base) {
            bail!("安装位置不能嵌套在版本目录中；请选择安装根目录 {}、工具目录 {}，或其它安装父目录（自动创建 {tool}/<版本>）", self.installs().display(), self.tool_installs(tool).display());
        }
        Ok(Some(base))
    }
}

pub fn remove_empty_install_parents(target: &Path, tool_dir: &Path) {
    for parent in target.ancestors().skip(1) {
        if !path_within(tool_dir, parent)
            || same_dir(parent, tool_dir)
            || fs::remove_dir(parent).is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{safety::tests::link_dir, Registry};

    #[test]
    fn install_location_resolves_directory_aliases_and_keeps_named_versions() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths {
            root: home.path().into(),
            ..Default::default()
        };
        fs::create_dir_all(paths.tool_installs("go")).unwrap();
        let custom = tempfile::tempdir().unwrap();
        let alias = custom.path().join("sdk-alias");
        if !link_dir(&paths.installs(), &alias) {
            return;
        }
        for selection in [alias.clone(), alias.join("go")] {
            assert_eq!(
                paths
                    .normalize_install_base("go", selection.to_str().unwrap())
                    .unwrap(),
                None
            );
        }
        let nested = alias.join("go").join("nested");
        assert!(paths
            .normalize_install_base("go", nested.to_str().unwrap())
            .is_err());
        assert!(link_dir(custom.path(), &paths.install_dir("go", "go")));
        assert_eq!(Registry { paths }.installed("go").unwrap(), ["go"]);
    }
}

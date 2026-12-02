//! Port of `internal/plugin/maven.go` (piece 3).

use crate::util::joined;
use std::path::Path;

pub(crate) fn maven_bin_paths(root: &str) -> Vec<String> {
    let mut paths = vec![joined(root, &["bin"])];
    if ["mvn", "mvn.cmd", "mvn.bat"].iter().any(|name| {
        Path::new(root)
            .join(name)
            .metadata()
            .is_ok_and(|m| !m.is_dir())
    }) {
        paths.push(root.into());
    }
    paths
}

pub(crate) fn maven_root(root: &str) -> String {
    Path::new(root)
        .canonicalize()
        .ok()
        .filter(|p| {
            p.file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        })
        .and_then(|p| {
            p.parent()
                .filter(|p| p.join("lib").is_dir())
                .map(Path::to_path_buf)
        })
        .map_or_else(
            || root.into(),
            |p| {
                #[cfg(windows)]
                if let Some(path) = p.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
                    return if let Some(unc) = path.strip_prefix("UNC\\") {
                        format!(r"\\{unc}")
                    } else {
                        path.into()
                    };
                }
                p.to_string_lossy().into_owned()
            },
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures::path_text, registry::get};
    #[test]
    fn maven_legacy_bin_directory_remains_usable() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::create_dir(tmp.path().join("lib")).unwrap();
        std::fs::write(
            bin.join(if cfg!(windows) { "mvn.cmd" } else { "mvn" }),
            "fixture",
        )
        .unwrap();
        let plugin = get("maven").unwrap();
        assert_eq!(
            plugin.bin_paths(path_text(&bin)).last().unwrap(),
            path_text(&bin)
        );
        assert_eq!(
            plugin.exec_env(path_text(&bin))["MAVEN_HOME"],
            normalized_temp_root(tmp.path())
        );
    }
    fn normalized_temp_root(path: &Path) -> String {
        let physical = path.canonicalize().unwrap();
        let text = path_text(&physical);
        if cfg!(windows) {
            text.strip_prefix(r"\\?\").unwrap_or(text).into()
        } else {
            text.into()
        }
    }
}

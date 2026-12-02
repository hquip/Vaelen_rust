//! Port of `internal/core/safety.go` (piece 4).

use anyhow::{bail, Result};
use cap_std::{ambient_authority, fs::Dir};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::Paths;

pub fn validate_component(value: &str) -> Result<()> {
    if value.is_empty()
        || matches!(value, "." | "..")
        || value.ends_with(['.', ' '])
        || value.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
    {
        bail!("unsafe path component: {value:?}");
    }
    if value.chars().any(char::is_control) {
        bail!("unsafe control character in {value:?}");
    }
    let base = value.split('.').next().unwrap_or_default().to_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || matches!(
        base.as_bytes(),
        [b'C', b'O', b'M', b'1'..=b'9'] | [b'L', b'P', b'T', b'1'..=b'9']
    ) {
        bail!("reserved device name: {value:?}");
    }
    Ok(())
}

pub fn validate_install(tool: &str, version: &str) -> Result<()> {
    if tool.starts_with('.') || version.starts_with('.') {
        bail!("tool and version cannot start with a dot");
    }
    for value in [tool, version] {
        if !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
        {
            bail!("invalid tool/version identifier: {value:?}");
        }
    }
    validate_component(tool)?;
    validate_component(version)
}

impl Paths {
    pub fn open_installs(&self, tool: &str, create: bool) -> Result<Dir> {
        validate_component(tool)?;
        if create {
            fs::create_dir_all(self.installs())?;
        }
        let root = open_root(self.installs())?;
        if create {
            create_dir(&root, tool)?;
        }
        let metadata = root.symlink_metadata(tool)?;
        if !metadata.is_dir() || metadata.is_symlink() {
            bail!("tool directory must be a real directory: {tool}");
        }
        if root.read_link_contents(tool).is_ok() {
            bail!("tool directory cannot be a junction");
        }
        Ok(root.open_dir(tool)?)
    }
}

pub(crate) fn open_root(path: impl AsRef<Path>) -> io::Result<Dir> {
    Dir::open_ambient_dir(path, ambient_authority())
}

pub(crate) fn create_dir(root: &Dir, name: impl AsRef<Path>) -> io::Result<()> {
    match root.create_dir(name) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

pub(crate) fn not_found(err: &anyhow::Error) -> bool {
    err.downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

pub fn clean_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(result.components().next_back(), Some(Component::Normal(_))) {
                    result.pop();
                } else if !result.has_root() {
                    result.push(component);
                }
            }
            _ => result.push(component),
        }
    }
    result
}

pub(crate) fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    let input = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    Ok(clean_path(&std::path::absolute(input)?))
}

pub fn same_dir(a: impl AsRef<Path>, b: impl AsRef<Path>) -> bool {
    let (Ok(a), Ok(b)) = (absolute_path(a.as_ref()), absolute_path(b.as_ref())) else {
        return false;
    };
    if cfg!(windows) {
        return platform_path(a).to_string_lossy().to_lowercase()
            == platform_path(b).to_string_lossy().to_lowercase();
    }
    a == b
}

pub fn path_within(root: impl AsRef<Path>, target: impl AsRef<Path>) -> bool {
    relative_within(root.as_ref(), target.as_ref()).is_some()
}

pub(crate) fn relative_within(root: &Path, target: &Path) -> Option<PathBuf> {
    let root = absolute_path(root).ok()?;
    let target = absolute_path(target).ok()?;
    let mut children = target.components();
    for parent in root.components() {
        let child = children.next()?;
        let same = if cfg!(any(windows, target_os = "macos")) {
            parent.as_os_str().to_string_lossy().to_lowercase()
                == child.as_os_str().to_string_lossy().to_lowercase()
        } else {
            parent == child
        };
        if !same {
            return None;
        }
    }
    Some(children.collect())
}

pub fn canonical_path(path: impl AsRef<Path>) -> Result<PathBuf> {
    let absolute = absolute_path(path.as_ref())?;
    for ancestor in absolute.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::canonicalize(ancestor) {
            Ok(real) => {
                let suffix = absolute.strip_prefix(ancestor)?;
                let real = platform_path(real);
                return Ok(if suffix.as_os_str().is_empty() {
                    real
                } else {
                    real.join(suffix)
                });
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && ancestor.parent().is_some() => {}
            Err(e) => return Err(e.into()),
        }
    }
    unreachable!("absolute paths have a filesystem root")
}

#[cfg(not(windows))]
fn platform_path(path: PathBuf) -> PathBuf {
    path
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        if let Err(error) = std::os::windows::fs::symlink_dir(target, link) {
            if error.raw_os_error() == Some(1314) {
                return false;
            }
            panic!("{error}");
        }
        true
    }
}

#[cfg(windows)]
fn platform_path(path: PathBuf) -> PathBuf {
    use std::path::Prefix;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return path;
    };
    let root = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:\\", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut root = std::ffi::OsString::from(r"\\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            root.push(r"\");
            PathBuf::from(root)
        }
        _ => return path,
    };
    root.join(
        parts
            .filter(|part| *part != Component::RootDir)
            .collect::<PathBuf>(),
    )
}

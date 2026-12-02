//! Port of `internal/config/root_write.go` (piece 2).

use anyhow::{bail, Result};
use cap_std::fs::{Dir, Permissions};
use cap_tempfile::TempFile;
use std::io::{self, Write};
use std::path::{Component, Path};

pub(crate) fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) fn file_name(path: &Path) -> io::Result<&std::ffi::OsStr> {
    path.file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "expected a file name"))
}

pub(crate) fn is_local(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let mut depth = 0;
    for part in path.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    #[cfg(windows)]
    {
        let path = path.to_string_lossy();
        if path.contains(':') || path.split(['/', '\\']).any(is_windows_device) {
            return false;
        }
    }
    true
}

#[cfg(windows)]
fn is_windows_device(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or("").trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

pub fn write_root_atomic(root: &Dir, name: impl AsRef<Path>, data: &[u8], mode: u32) -> Result<()> {
    let name = name.as_ref();
    if !is_local(name) {
        bail!("file escapes root");
    }
    let parent = parent(name);
    root.create_dir_all(parent)?;
    let dir = root.open_dir(parent)?;
    let name = file_name(name)?;
    let permissions = match dir.symlink_metadata(name) {
        Ok(meta) if meta.is_file() => Some(meta.permissions()),
        Ok(_) => bail!("refusing to replace linked or special configuration"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    #[cfg(unix)]
    if permissions.is_none() {
        return replace_with_creation_mode(&dir, name, data, mode);
    }
    replace(&dir, name, data, permissions, mode)?;
    Ok(())
}

#[cfg(unix)]
fn replace_with_creation_mode(
    dir: &Dir,
    name: &std::ffi::OsStr,
    data: &[u8],
    mode: u32,
) -> Result<()> {
    use cap_std::fs::{OpenOptions, OpenOptionsExt};

    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(mode & 0o777);
    loop {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|err| anyhow::anyhow!("generate temporary name: {err}"))?;
        let temp = format!(".vsm-write-{:032x}", u128::from_ne_bytes(bytes));
        let mut file = match dir.open_with(&temp, &options) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let result = file.write_all(data).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| dir.rename(&temp, dir, name));
        if result.is_err() {
            let _ = dir.remove_file(&temp);
        }
        return result.map_err(Into::into);
    }
}

pub(crate) fn replace(
    dir: &Dir,
    name: &std::ffi::OsStr,
    data: &[u8],
    existing: Option<Permissions>,
    mode: u32,
) -> Result<()> {
    let mut tmp = TempFile::new(dir)?;
    #[cfg(unix)]
    let permissions = {
        use cap_std::fs::PermissionsExt;
        Permissions::from_mode(existing.map_or(mode, |p| p.mode()) & 0o777)
    };
    #[cfg(windows)]
    let permissions = if let Some(permissions) = existing {
        permissions
    } else {
        let mut permissions = tmp.as_file().metadata()?.permissions();
        permissions.set_readonly(mode & 0o200 == 0);
        permissions
    };
    tmp.as_file().set_permissions(permissions)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.replace(name)?;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::os::unix::fs::symlink;

    #[test]
    fn new_workspace_file_honors_umask() {
        const CHILD: &str = "VSM_WORKSPACE_UMASK_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "root_write::tests::new_workspace_file_honors_umask",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            return;
        }

        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("vsm.json");
        let workspace = crate::Workspace {
            schema: 1,
            ..Default::default()
        };
        let previous = rustix::process::umask(rustix::fs::Mode::from_bits_truncate(0o077));
        let result = workspace.save(&path);
        rustix::process::umask(previous);
        result.unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn rooted_writes_reject_escaping_or_final_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(root.path(), ambient_authority()).unwrap();
        dir.create_dir("inside").unwrap();
        symlink("inside", root.path().join("alias")).unwrap();
        symlink(outside.path(), root.path().join("outside")).unwrap();
        symlink("inside/vsm.json", root.path().join("linked.json")).unwrap();
        write_root_atomic(&dir, "alias/vsm.json", b"inside", 0o644).unwrap();
        assert!(write_root_atomic(&dir, "linked.json", b"changed", 0o644).is_err());
        assert!(write_root_atomic(&dir, "outside/vsm.json", b"outside", 0o644).is_err());
        assert_eq!(dir.read("inside/vsm.json").unwrap(), b"inside");
        assert!(!outside.path().join("vsm.json").exists());
    }
}

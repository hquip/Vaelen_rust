//! Port of `internal/core/archive.go` (piece 5).

use anyhow::{anyhow, bail, Context, Result};
use cap_std::fs::{Dir, OpenOptions};
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use tar::{Archive, EntryType};
use xz2::read::XzDecoder;
use zip::ZipArchive;

use crate::safety::{open_root, validate_component};

/// Bounds expansion before writing file contents to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
}

pub const DEFAULT_ARCHIVE_LIMITS: ArchiveLimits = ArchiveLimits {
    max_files: 100_000,
    max_file_bytes: 4 << 30,
    max_total_bytes: 16 << 30,
};

/// Confines every filesystem operation to `dst`, including symlink traversal.
pub fn extract(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<()> {
    extract_with_limits(src, dst, DEFAULT_ARCHIVE_LIMITS)
}

pub fn extract_with_limits(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    limits: ArchiveLimits,
) -> Result<()> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    if limits.max_files == 0 || limits.max_file_bytes == 0 || limits.max_total_bytes == 0 {
        bail!("invalid archive limits");
    }
    fs::create_dir_all(dst)?;
    let root = open_root(dst)?;
    let mut budget = ArchiveBudget::new(limits);
    let lower = src.to_string_lossy().to_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let f = File::open(src)?;
        let mut gz = GzDecoder::new(f);
        {
            let mut tr = Archive::new(&mut gz);
            extract_tar(&mut tr, &root, &mut budget)?;
        }
        // Read through the trailer so a corrupt gzip checksum cannot be ignored.
        io::copy(&mut gz.take(1 << 20), &mut io::sink())?;
        Ok(())
    } else if lower.ends_with(".zip") {
        extract_zip_root(src, &root, &mut budget)
    } else if lower.ends_with(".tar.xz") {
        let f = File::open(src)?;
        let mut xz = XzDecoder::new(f);
        {
            let mut tr = Archive::new(&mut xz);
            extract_tar(&mut tr, &root, &mut budget)?;
        }
        io::copy(&mut xz.take(1 << 20), &mut io::sink())?;
        Ok(())
    } else {
        bail!("不支持的压缩格式: {}", src.display());
    }
}

struct ArchiveBudget {
    limits: ArchiveLimits,
    files: usize,
    bytes: u64,
}

impl ArchiveBudget {
    fn new(limits: ArchiveLimits) -> Self {
        Self {
            limits,
            files: 0,
            bytes: 0,
        }
    }

    fn add(&mut self, size: u64) -> Result<()> {
        self.files += 1;
        if self.files > self.limits.max_files
            || size > self.limits.max_file_bytes
            || size > self.limits.max_total_bytes.saturating_sub(self.bytes)
        {
            bail!("archive exceeds file count or expanded size limits");
        }
        self.bytes += size;
        Ok(())
    }
}

pub(crate) fn archive_name(name: &str) -> Result<PathBuf> {
    if name.contains(['\\', ':', '\0']) || name.starts_with('/') {
        bail!("非法归档路径: {name:?}");
    }
    let mut parts = Vec::new();
    for component in name.split('/') {
        if component == ".." {
            bail!("归档路径越界: {name:?}");
        }
        if !component.is_empty() && component != "." {
            validate_component(component)?;
            parts.push(component);
        }
    }
    if parts.is_empty() {
        return Ok(PathBuf::from("."));
    }
    let rel: PathBuf = parts.into_iter().collect();
    if !is_local_path(&rel) {
        bail!("非法归档路径: {name:?}");
    }
    Ok(rel)
}

fn is_local_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let mut depth = 0usize;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    true
}

fn extract_tar<R: Read>(
    archive: &mut Archive<R>,
    root: &Dir,
    budget: &mut ArchiveBudget,
) -> Result<()> {
    for entry in archive.entries()? {
        let entry = entry?;
        let raw_bytes = entry.path_bytes();
        let raw_name = std::str::from_utf8(&raw_bytes)
            .map_err(|_| anyhow!("非法归档路径: non-UTF-8 entry name"))?
            .to_owned();
        let name = archive_name(&raw_name)?;
        let size = entry.header().size()?;
        let mode = entry.header().mode().unwrap_or(0o644);
        let entry_type = entry.header().entry_type();
        budget.add(size)?;

        match entry_type {
            EntryType::Directory => {
                if name != Path::new(".") {
                    root.create_dir_all(&name)?;
                }
            }
            EntryType::Regular | EntryType::Continuous => {
                write_archive_file(root, &name, entry, mode, size)?;
            }
            EntryType::Symlink => {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| anyhow!("missing symlink target for {raw_name}"))?;
                let target_str = target
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 symlink target for {raw_name}"))?;
                archive_symlink(root, &name, target_str)?;
            }
            EntryType::Link => {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| anyhow!("missing hard link target for {raw_name}"))?;
                let target_str = target
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 hard link target for {raw_name}"))?;
                let target_path = archive_name(target_str)?;
                let fi = root.symlink_metadata(&target_path)?;
                if !fi.is_file() {
                    bail!("hard link target must be a regular file");
                }
                if let Some(parent) = name.parent().filter(|p| !p.as_os_str().is_empty()) {
                    root.create_dir_all(parent)?;
                }
                root.hard_link(&target_path, root, &name)?;
            }
            _ => {
                bail!(
                    "unsupported archive entry type {}: {raw_name}",
                    entry_type.as_byte()
                );
            }
        }
    }
    Ok(())
}

pub(crate) fn archive_symlink(root: &Dir, name: &Path, target: &str) -> Result<()> {
    let link_dir = name.parent().unwrap_or_else(|| Path::new("."));
    if target.contains(['\\', ':', '\0'])
        || target.starts_with('/')
        || !link_target_inside(link_dir, target)
    {
        bail!("压缩包内存在越界符号链接: {} -> {target}", name.display());
    }
    if let Some(parent) = name.parent().filter(|p| !p.as_os_str().is_empty()) {
        root.create_dir_all(parent)?;
    }
    let target_path: PathBuf = target.split('/').collect();
    // Never replace existing entries, and never silently discard a failed link.
    #[cfg(unix)]
    root.symlink_contents(&target_path, name)?;
    #[cfg(windows)]
    {
        let resolved = link_dir.join(&target_path);
        if root.symlink_metadata(&resolved).is_ok_and(|m| m.is_dir()) {
            root.symlink_dir(&target_path, name)?;
        } else {
            root.symlink_file(&target_path, name)?;
        }
    }
    Ok(())
}

fn extract_zip_root(src: &Path, root: &Dir, budget: &mut ArchiveBudget) -> Result<()> {
    let file = File::open(src)?;
    let mut archive = ZipArchive::new(file)?;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.name().to_owned();
        let name = archive_name(&raw_name)?;
        let size = entry.size();
        if size > budget.limits.max_file_bytes {
            bail!("archive file too large: {raw_name}");
        }
        budget.add(size)?;
        if entry.is_dir() {
            if name != Path::new(".") {
                root.create_dir_all(&name)?;
            }
            continue;
        }
        let unix_mode = entry.unix_mode().unwrap_or(0o644);
        let file_type = unix_mode & 0o170000;
        let is_symlink = file_type == 0o120000;
        if file_type != 0 && file_type != 0o100000 && !is_symlink {
            bail!("unsupported zip entry: {raw_name}");
        }
        if is_symlink {
            let mut target_bytes = Vec::new();
            entry.by_ref().take(4097).read_to_end(&mut target_bytes)?;
            if target_bytes.len() > 4096 {
                bail!("symlink target too long");
            }
            let target = String::from_utf8(target_bytes).context("invalid zip symlink target")?;
            archive_symlink(root, &name, &target)?;
        } else {
            let perm = if entry.unix_mode().is_some() {
                unix_mode & 0o777
            } else {
                0o644
            };
            write_archive_file(root, &name, &mut entry, perm, size)?;
        }
    }
    Ok(())
}

pub(crate) fn write_archive_file(
    root: &Dir,
    name: &Path,
    r: impl Read,
    mode: u32,
    size: u64,
) -> Result<()> {
    if let Some(parent) = name.parent().filter(|p| !p.as_os_str().is_empty()) {
        root.create_dir_all(parent)?;
    }
    // create_new (O_EXCL) prevents duplicate entries and writes through existing links/hard links.
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.mode(mode & 0o755);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = root.open_with(name, &opts)?;
    let n = io::copy(&mut r.take(size + 1), &mut f)?;
    drop(f);
    if n != size {
        bail!(
            "archive size mismatch for {}: got {n} want {size}",
            name.display()
        );
    }
    Ok(())
}

fn link_target_inside(link_dir: &Path, target: &str) -> bool {
    if target.starts_with('/') || Path::new(target).is_absolute() {
        return false;
    }
    let mut depth = 0usize;
    for comp in link_dir.components() {
        match comp {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir if depth > 0 => depth -= 1,
            _ => return false,
        }
    }
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};
    use xz2::write::XzEncoder;
    use zip::write::SimpleFileOptions;

    pub(crate) fn test_tar_mode(dir: &Path, mode: u32, names: &[&str]) -> PathBuf {
        let path = dir.join("test.tar.gz");
        let f = File::create(&path).unwrap();
        let gz = GzEncoder::new(f, Compression::default());
        let mut tw = tar::Builder::new(gz);
        for name in names {
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(mode);
            header.set_cksum();
            // Write raw header name bytes directly so traversal paths like `../victim`
            // are encoded verbatim without tar::Builder rejecting them.
            let raw = header.as_gnu_mut().unwrap();
            let bytes = name.as_bytes();
            let len = bytes.len().min(raw.name.len());
            raw.name[..len].copy_from_slice(&bytes[..len]);
            header.set_cksum();
            tw.append(&header, &b"x"[..]).unwrap();
        }
        let gz = tw.into_inner().unwrap();
        gz.finish().unwrap();
        path
    }

    fn test_tar(dir: &Path, names: &[&str]) -> PathBuf {
        test_tar_mode(dir, 0o644, names)
    }

    #[test]
    fn extract_tar_xz() {
        let dir = tempfile::tempdir().unwrap();
        let xz_path = dir.path().join("t.tar.xz");
        {
            let f = File::create(&xz_path).unwrap();
            let xz = XzEncoder::new(f, 6);
            let mut tw = tar::Builder::new(xz);
            let data = b"hello xz";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tw.append_data(&mut header, "src/a.txt", &data[..]).unwrap();
            let xz = tw.into_inner().unwrap();
            xz.finish().unwrap();
        }
        let out = dir.path().join("out");
        extract(&xz_path, &out).unwrap();
        let b = fs::read_to_string(out.join("src").join("a.txt")).unwrap();
        assert_eq!(b, "hello xz");
    }

    #[test]
    fn extraction_rejects_portable_traversal() {
        for name in [
            "../victim",
            "/absolute",
            r"C:\victim",
            r"a\..\victim",
            "a:stream",
            "NUL",
            "COM1.txt",
            "trailing. ",
            "a/../../victim",
        ] {
            let td = tempfile::tempdir().unwrap();
            let archive = test_tar(td.path(), &[name]);
            let out = tempfile::tempdir().unwrap();
            assert!(
                extract(&archive, out.path()).is_err(),
                "unsafe path accepted: {name:?}"
            );
        }
    }

    #[test]
    fn extraction_cannot_traverse_existing_directory_link() {
        let out = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let redirect = out.path().join("redirect");
        if !crate::safety::tests::link_dir(outside.path(), &redirect) {
            return;
        }
        let td = tempfile::tempdir().unwrap();
        let archive = test_tar(td.path(), &["redirect/victim"]);
        assert!(extract(&archive, out.path()).is_err());
        assert!(!outside.path().join("victim").exists());
    }

    #[test]
    fn extraction_rejects_duplicates_and_expansion_limits() {
        let td = tempfile::tempdir().unwrap();
        let dup = test_tar(td.path(), &["a", "a"]);
        assert!(extract(&dup, tempfile::tempdir().unwrap().path()).is_err());

        let td2 = tempfile::tempdir().unwrap();
        let two = test_tar(td2.path(), &["a", "b"]);
        assert!(extract_with_limits(
            &two,
            tempfile::tempdir().unwrap().path(),
            ArchiveLimits {
                max_files: 1,
                max_file_bytes: 100,
                max_total_bytes: 100,
            }
        )
        .is_err());
        assert!(extract_with_limits(
            &two,
            tempfile::tempdir().unwrap().path(),
            ArchiveLimits {
                max_files: 10,
                max_file_bytes: 100,
                max_total_bytes: 1,
            }
        )
        .is_err());

        let td3 = tempfile::tempdir().unwrap();
        let dotfile = test_tar(td3.path(), &[".config"]);
        extract(&dotfile, tempfile::tempdir().unwrap().path()).unwrap();
    }

    #[test]
    fn zip_symlink_escape_rejected() {
        let td = tempfile::tempdir().unwrap();
        let zip_path = td.path().join("test.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.add_symlink("escape", "../outside", SimpleFileOptions::default())
                .unwrap();
            zw.finish().unwrap();
        }
        assert!(extract(&zip_path, tempfile::tempdir().unwrap().path()).is_err());
    }
}

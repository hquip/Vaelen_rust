//! Port of `internal/config/toolversions.go` (piece 2). `ToolVersions` is a cross-crate
//! contract; piece 2 implements load/get/set/remove/save while keeping comments,
//! blank lines, order and a UTF-8 BOM intact.

use crate::root_write::{file_name, parent, replace};
use anyhow::{bail, Context, Result};
use cap_std::{ambient_authority, fs::Dir};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

pub const BOM: &[u8] = b"\xef\xbb\xbf";
const BOM_CHAR: char = '\u{feff}';

/// Parsed `.tool-versions` file that round-trips its original text.
#[derive(Debug, Clone, Default)]
pub struct ToolVersions {
    /// Original lines (including blanks and comments) without newlines.
    pub(crate) lines: Vec<String>,
    /// Tool name -> index in `lines`.
    pub(crate) index: HashMap<String, usize>,
    /// Tool name -> version spec.
    pub(crate) specs: HashMap<String, String>,
    /// Tool names in first-seen order.
    pub(crate) order: Vec<String>,
    pub(crate) had_bom: bool,
    /// Lines that could not be parsed (reported through `warnings`).
    pub(crate) missing: Vec<String>,
    raw_lines: HashMap<usize, Vec<u8>>,
}

impl ToolVersions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let dir = Dir::open_ambient_dir(parent(path), ambient_authority())?;
        let mut raw = Vec::new();
        dir.open(file_name(path)?)?
            .take((4 << 20) + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > 4 << 20 {
            bail!(
                "version declaration file exceeds 4 MiB limit: {}",
                path.display()
            );
        }
        let had_bom = raw.starts_with(BOM);
        let raw = raw.strip_prefix(BOM).unwrap_or(&raw);
        let mut tv = Self {
            had_bom,
            ..Self::new()
        };
        for raw_line in raw.split_inclusive(|b| *b == b'\n') {
            if raw_line.len() > 1 << 20 || (raw_line.len() == 1 << 20 && !raw_line.ends_with(b"\n"))
            {
                bail!("bufio.Scanner: token too long");
            }
            let raw_line = raw_line.strip_suffix(b"\n").unwrap_or(raw_line);
            let raw_line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if let Ok(line) = std::str::from_utf8(raw_line) {
                tv.add_line(line);
            } else {
                tv.raw_lines.insert(tv.lines.len(), raw_line.to_vec());
                tv.add_line(&String::from_utf8_lossy(raw_line));
            }
        }
        Ok(tv)
    }

    pub fn load_or_new(path: impl AsRef<Path>) -> Result<Self> {
        match Self::load(path) {
            Err(e) if not_found(&e) => Ok(Self::new()),
            result => result,
        }
    }

    fn add_line(&mut self, line: &str) {
        let idx = self.lines.len();
        self.lines.push(line.to_owned());

        let trimmed = line.trim();
        let trimmed = trimmed.strip_prefix(BOM_CHAR).unwrap_or(trimmed);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return;
        }
        let mut fields = trimmed.split_whitespace();
        if let (Some(tool), Some(spec)) = (fields.next(), fields.next()) {
            if self.index.insert(tool.to_owned(), idx).is_none() {
                self.order.push(tool.to_owned());
            }
            self.specs.insert(tool.to_owned(), spec.to_owned());
        } else {
            self.missing.push(trimmed.to_owned());
        }
    }

    pub fn warnings(&self) -> &[String] {
        &self.missing
    }

    pub fn get(&self, tool: &str) -> Option<&str> {
        self.specs.get(tool).map(String::as_str)
    }

    pub fn set(&mut self, tool: &str, version: &str) {
        if let Some(&idx) = self.index.get(tool) {
            let line = &self.lines[idx];
            let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
            self.lines[idx] = format!("{}{tool} {version}", &line[..indent]);
            self.raw_lines.remove(&idx);
        } else {
            self.index.insert(tool.to_owned(), self.lines.len());
            self.lines.push(format!("{tool} {version}"));
            self.order.push(tool.to_owned());
        }
        self.specs.insert(tool.to_owned(), version.to_owned());
    }

    pub fn remove(&mut self, tool: &str) -> bool {
        if !self.index.contains_key(tool) {
            return false;
        }
        let mut updated = Self {
            had_bom: self.had_bom,
            ..Self::new()
        };
        for (i, line) in self.lines.iter().enumerate() {
            let trimmed = line.trim();
            let mut fields = trimmed
                .strip_prefix(BOM_CHAR)
                .unwrap_or(trimmed)
                .split_whitespace();
            if fields.next() == Some(tool) && fields.next().is_some() {
                continue;
            }
            if let Some(raw) = self.raw_lines.get(&i) {
                updated.raw_lines.insert(updated.lines.len(), raw.clone());
            }
            updated.add_line(line);
        }
        *self = updated;
        true
    }

    pub fn tools(&self) -> &[String] {
        &self.order
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.bytes())
            .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
    }

    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        write_file_atomic(path, &self.bytes(), 0o644)
    }

    fn bytes(&self) -> Vec<u8> {
        let mut data = Vec::new();
        if self.had_bom {
            data.extend_from_slice(BOM);
        }
        for (i, line) in self.lines.iter().enumerate() {
            data.extend_from_slice(
                self.raw_lines
                    .get(&i)
                    .map_or(line.as_bytes(), Vec::as_slice),
            );
            if i + 1 < self.lines.len() || !line.is_empty() {
                data.push(b'\n');
            }
        }
        data
    }
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    fs::metadata(path).is_ok()
}

pub fn write_file_atomic(path: impl AsRef<Path>, data: &[u8], mode: u32) -> Result<()> {
    let path = path.as_ref();
    fs::create_dir_all(parent(path))?;
    let permissions = fs::metadata(path)
        .ok()
        .map(|m| cap_std::fs::Permissions::from_std(m.permissions()));
    let dir = Dir::open_ambient_dir(parent(path), ambient_authority())?;
    replace(&dir, file_name(path)?, data, permissions, mode)
        .with_context(|| format!("写入 {} 失败", path.display()))
}

pub fn set_in(path: impl AsRef<Path>, tool: &str, version: &str) -> Result<()> {
    let path = path.as_ref();
    let mut tv = ToolVersions::load_or_new(path)?;
    tv.set(tool, version);
    tv.save(path)
}

pub fn write_private_file_atomic(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    let path = path.as_ref();
    let dir = Dir::open_ambient_dir(parent(path), ambient_authority())?;
    replace(&dir, file_name(path)?, data, None, 0o600)
        .with_context(|| format!("写入 {} 失败", path.display()))
}

pub fn unset_in(path: impl AsRef<Path>, tool: &str) -> Result<()> {
    let path = path.as_ref();
    let mut tv = match ToolVersions::load(path) {
        Ok(tv) => tv,
        Err(e) if not_found(&e) => return Ok(()),
        Err(e) => return Err(e),
    };
    if tv.remove(tool) {
        tv.save(path)?;
    }
    Ok(())
}

fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::{tempdir, TempDir};

    fn fixture(content: &str) -> (TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".tool-versions");
        fs::write(&path, content).unwrap();
        (dir, path)
    }

    #[test]
    fn save_preserves_comments_and_blank_lines() {
        let orig = "# 团队约定：勿改\ngo 1.22.0\n\nnode 20.11.1\n# 需要 JDK 17 编译\njava 17\n";
        let (_dir, path) = fixture(orig);
        let mut tv = ToolVersions::load(&path).unwrap();
        tv.set("go", "1.23.0");
        tv.save(&path).unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            orig.replacen("go 1.22.0", "go 1.23.0", 1)
        );
    }

    #[test]
    fn save_preserves_unedited_non_utf8_bytes() {
        let (_dir, path) = fixture("");
        fs::write(&path, b"# \xff\ngo 1\nnode 2\n").unwrap();
        set_in(&path, "node", "3").unwrap();
        unset_in(&path, "go").unwrap();
        assert_eq!(fs::read(path).unwrap(), b"# \xff\nnode 3\n");
    }

    #[test]
    fn bom_is_stripped_and_not_duplicated() {
        let (_dir, path) = fixture("\u{feff}go 1.22.0\nnode 20.11.1\n");
        let mut tv = ToolVersions::load(&path).unwrap();
        assert_eq!(tv.get("go"), Some("1.22.0"));
        tv.set("go", "1.23.0");
        tv.save(&path).unwrap();
        let got = fs::read_to_string(path).unwrap();
        assert_eq!(got.matches("go ").count(), 1);
        assert!(got.contains("go 1.23.0"));
        assert!(got.as_bytes().starts_with(BOM));
    }

    #[test]
    fn add_new_tool_appends_without_clobbering() {
        let (_dir, path) = fixture("# 头注释\ngo 1.22.0\n");
        let mut tv = ToolVersions::load_or_new(&path).unwrap();
        tv.set("python", "3.12.4");
        tv.save(&path).unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            "# 头注释\ngo 1.22.0\npython 3.12.4\n"
        );
    }

    #[test]
    fn malformed_line_is_reported_not_silently_dropped() {
        let (_dir, path) = fixture("go\nnode 20.11.1\n");
        let tv = ToolVersions::load(path).unwrap();
        assert_eq!(tv.warnings(), ["go"]);
    }

    #[test]
    fn remove_tears_down_only_that_tool() {
        let (_dir, path) = fixture("# c\ngo 1.22.0\nnode 20.11.1\njava 17\n");
        let mut tv = ToolVersions::load_or_new(&path).unwrap();
        assert!(tv.remove("node"));
        tv.save(&path).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "# c\ngo 1.22.0\njava 17\n"
        );
        assert_eq!(ToolVersions::load(path).unwrap().get("java"), Some("17"));
    }

    #[test]
    fn save_is_atomic_leaves_no_temp_files() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".tool-versions");
        let mut tv = ToolVersions::new();
        tv.set("go", "1.22.0");
        tv.save(&path).unwrap();
        let entries: Vec<_> = dir
            .path()
            .read_dir()
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [path]);
    }

    #[cfg(unix)]
    #[test]
    fn save_preserves_file_mode() {
        use std::os::unix::fs::PermissionsExt;

        let (_dir, path) = fixture("go 1.22.0\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut tv = ToolVersions::load_or_new(&path).unwrap();
        tv.set("go", "1.23.0");
        tv.save(&path).unwrap();
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn order_and_dup_keys() {
        let (_dir, path) = fixture("go 1.21.0\nnode 20.11.1\ngo 1.22.0\n");
        let tv = ToolVersions::load(path).unwrap();
        assert_eq!(tv.tools(), ["go", "node"]);
        assert_eq!(tv.get("go"), Some("1.22.0"));
    }

    #[test]
    fn duplicate_tool_can_be_updated_and_removed() {
        let (_dir, path) = fixture("# keep\ngo 1.21.0\nnode 20.11.1\ngo 1.22.0\n");
        unset_in(&path, "node").unwrap();
        set_in(&path, "go", "1.23.0").unwrap();
        assert_eq!(ToolVersions::load(&path).unwrap().get("go"), Some("1.23.0"));
        unset_in(&path, "go").unwrap();
        let tv = ToolVersions::load(path).unwrap();
        assert_eq!(tv.get("go"), None);
        assert_eq!(tv.text(), "# keep\n");
    }

    #[test]
    fn set_in_preserves_file_on_read_failure() {
        let before = format!("#{}\ngo 1.22.0\n", "x".repeat(1024 * 1024));
        let (_dir, path) = fixture(&before);
        assert!(set_in(&path, "go", "1.23.0").is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), before);
    }

    #[test]
    fn version_config_cannot_read_external_symlink() {
        let (_outside_dir, outside_path) = fixture("sensitive-value");
        let dir = tempdir().unwrap();
        let path = dir.path().join(".tool-versions");
        #[cfg(windows)]
        if let Err(err) = std::os::windows::fs::symlink_file(&outside_path, &path) {
            if err.raw_os_error() == Some(1314) {
                return;
            }
            panic!("symlink: {err}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside_path, &path).unwrap();
        assert!(ToolVersions::load(&path).is_err());
        assert!(set_in(&path, "go", "1.23.0").is_err());
        assert_eq!(fs::read_to_string(outside_path).unwrap(), "sensitive-value");
    }

    #[test]
    fn set_in_unset_in() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".tool-versions");
        set_in(&path, "go", "1.22.0").unwrap();
        set_in(&path, "node", "20").unwrap();
        unset_in(&path, "go").unwrap();
        let tv = ToolVersions::load(&path).unwrap();
        assert_eq!(tv.get("go"), None);
        assert_eq!(tv.get("node"), Some("20"));
        assert!(unset_in(dir.path().join("nope"), "go").is_ok());
    }
}

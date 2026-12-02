//! Port of `internal/plugin/sdk_metadata.go` (piece 3).

use anyhow::{bail, Result};
use regex::Regex;
use std::{
    fs::{self, File},
    io::Read,
    path::{self, Path, PathBuf},
    sync::LazyLock,
};
use zip::ZipArchive;

use crate::{registry::get, util::joined, Target};

static SDK_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+){1,3}$").unwrap());

pub fn metadata_kind(tool: &str) -> String {
    get(tool)
        .and_then(|p| p.manifest().map(|m| m.version_metadata.clone()))
        .unwrap_or_default()
}

fn bounded_sdk_file(file: &Path) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(file)?
        .take((1 << 20) + 1)
        .read_to_end(&mut data)?;
    if data.len() > 1 << 20 {
        bail!("SDK metadata exceeds 1 MiB");
    }
    Ok(data)
}

fn executable_path(executable: &str) -> Result<PathBuf> {
    let full = path::absolute(executable)?;
    let Ok(real) = full.canonicalize() else {
        return Ok(full);
    };
    #[cfg(windows)]
    if let Some(path) = real.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        return Ok(path.strip_prefix("UNC\\").map_or_else(
            || PathBuf::from(path),
            |unc| PathBuf::from(format!(r"\\{unc}")),
        ));
    }
    Ok(real)
}

pub fn read_sdk_metadata(tool: &str, executable: &str) -> Result<(String, String)> {
    let kind = metadata_kind(tool);
    if kind.is_empty() {
        bail!("{tool} does not define SDK version metadata");
    }
    let full = executable_path(executable)?;
    for dir in full.ancestors().skip(1).take(7) {
        let version = match kind.as_str() {
            "matlab" => matlab_version(dir),
            "netlogo" => netlogo_version(dir),
            _ => None,
        };
        if let Some(version) = version {
            return Ok((dir.to_string_lossy().into_owned(), version));
        }
    }
    bail!("未找到有效的 {tool} SDK 版本元数据；请选择完整安装目录，不会自动启动宿主读取版本")
}

fn matlab_version(dir: &Path) -> Option<String> {
    let data = bounded_sdk_file(&dir.join("VersionInfo.xml")).ok()?;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&data).ok()?).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name("MathWorks_version_info") {
        return None;
    }
    let node = root.children().find(|node| node.has_tag_name("version"))?;
    let version: String = node
        .children()
        .filter(|n| n.is_text())
        .filter_map(|n| n.text())
        .collect();
    SDK_VERSION
        .is_match(version.trim())
        .then(|| version.trim().into())
}

fn netlogo_version(dir: &Path) -> Option<String> {
    for sub in ["app", "lib/app", "Contents/app", "."] {
        let base = dir.join(sub);
        for name in ["NetLogo.cfg", "NetLogo_Console.cfg"] {
            if let Ok(data) = bounded_sdk_file(&base.join(name)) {
                let data = String::from_utf8_lossy(&data);
                let mut section = "";
                for line in data.lines().map(str::trim) {
                    if line.starts_with('[') {
                        section = line;
                    }
                    if let Some((key, value)) = line.split_once('=') {
                        let value = value.trim();
                        if section == "[Application]"
                            && key.trim() == "app.version"
                            && SDK_VERSION.is_match(value)
                        {
                            return Some(value.into());
                        }
                    }
                }
            }
        }
        if let Ok(entries) = fs::read_dir(&base) {
            let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries.into_iter().take(128) {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if !entry.file_type().is_ok_and(|t| t.is_dir())
                    && name.starts_with("netlogo")
                    && name.ends_with(".jar")
                {
                    if let Some(version) = netlogo_jar_version(&entry.path()) {
                        return Some(version);
                    }
                }
            }
        }
    }
    None
}

fn netlogo_jar_version(file: &Path) -> Option<String> {
    let mut zip = ZipArchive::new(File::open(file).ok()?).ok()?;
    let entry = zip.by_name("META-INF/MANIFEST.MF").ok()?;
    if entry.size() > 64 << 10 {
        return None;
    }
    let mut data = Vec::new();
    entry.take((64 << 10) + 1).read_to_end(&mut data).ok()?;
    if data.len() > 64 << 10 {
        return None;
    }
    let mut title = "";
    let mut version = "";
    let data = String::from_utf8_lossy(&data);
    for (key, value) in data
        .lines()
        .map(str::trim)
        .filter_map(|line| line.split_once(':'))
    {
        match key {
            "Implementation-Title" => title = value.trim(),
            "Implementation-Version" => version = value.trim(),
            _ => {}
        }
    }
    (title.eq_ignore_ascii_case("NetLogo") && SDK_VERSION.is_match(version)).then(|| version.into())
}

pub(crate) fn eiffel_platform(t: &Target) -> &'static str {
    match (t.os.as_str(), t.arch.as_str()) {
        ("windows", "amd64" | "arm64") => "win64",
        ("linux", "amd64") => "linux-x86-64",
        ("linux", "arm64") => "linux-armv8",
        ("darwin", "amd64") => "macosx-x86-64",
        ("darwin", "arm64") => "macosx-armv8",
        _ => "",
    }
}

pub(crate) fn eiffel_bin_paths(root: &str, t: &Target) -> Vec<String> {
    vec![joined(root, &["studio", "spec", eiffel_platform(t), "bin"])]
}

pub fn sdk_install_root(tool: &str, executable: &str) -> String {
    if !metadata_kind(tool).is_empty() {
        return read_sdk_metadata(tool, executable)
            .map_or_else(|_| String::new(), |(root, _)| root);
    }
    if !matches!(tool, "eiffel" | "pharo" | "squeak") {
        return String::new();
    }
    let Ok(full) = executable_path(executable) else {
        return String::new();
    };
    let Some(bin) = full.parent().and_then(|p| p.canonicalize().ok()) else {
        return String::new();
    };
    for root in full.ancestors().skip(1).take(7) {
        let root_string = root.to_string_lossy();
        let candidates = if tool == "eiffel" {
            eiffel_bin_paths(&root_string, &Target::current())
        } else if root_string.to_lowercase().ends_with(".app") {
            vec![joined(&root_string, &["Contents", "MacOS"])]
        } else {
            continue;
        };
        if candidates
            .iter()
            .any(|p| Path::new(p).canonicalize().is_ok_and(|p| p == bin))
        {
            return root_string.into_owned();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::path_text;
    #[test]
    fn sdk_metadata_readers_validate_schema_and_do_not_guess_from_other_files() {
        for (tool, file, body, expected) in [
            ("matlab", "VersionInfo.xml", "<MathWorks_version_info><version>25.1.0.123456</version><release>R2025a</release></MathWorks_version_info>", "25.1.0.123456"),
            ("netlogo", "app/NetLogo.cfg", "[Application]\napp.name=NetLogo\napp.version=7.0.4\n", "7.0.4"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let file = root.path().join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, body).unwrap();
            let bin = root.path().join("bin").join(tool);
            let (dir, version) = read_sdk_metadata(tool, path_text(&bin)).unwrap();
            assert_eq!(dir, path_text(root.path()));
            assert_eq!(version, expected);
            fs::write(&file, "<different><version>99.0</version></different>").unwrap();
            assert!(read_sdk_metadata(tool, path_text(&bin)).is_err());
            fs::write(&file, vec![b'a'; (1 << 20) + 1]).unwrap();
            assert!(read_sdk_metadata(tool, path_text(&bin)).is_err());
        }
    }
}

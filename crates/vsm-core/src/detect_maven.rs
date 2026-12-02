//! Port of `internal/core/detect_maven.go` (piece 6).

use anyhow::{bail, Result};
use regex::Regex;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::sync::LazyLock;

use crate::detect::real_path;

static MAVEN_METADATA_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$").unwrap());

const POM_PROPERTIES: &str = "META-INF/maven/org.apache.maven/maven-core/pom.properties";
const POM_LIMIT: u64 = 16 << 10;

/// Reads Maven's version from the core JAR metadata instead of running Maven,
/// which would depend on Java and the project's settings.
pub(crate) fn probe_maven_metadata(bin: &str) -> Result<String> {
    let bin = real_path(bin);
    let mut root = Path::new(&bin).parent().unwrap_or(Path::new(""));
    if root
        .file_name()
        .is_some_and(|b| b.eq_ignore_ascii_case("bin"))
    {
        root = root.parent().unwrap_or(Path::new(""));
    }
    let mut jars: Vec<_> = fs::read_dir(root.join("lib"))
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("maven-core-") && name.ends_with(".jar"))
                .collect()
        })
        .unwrap_or_default();
    jars.sort();
    let mut version = String::new();
    for (i, jar) in jars.iter().enumerate() {
        if i >= 8 {
            bail!("Maven core jars 超过限制");
        }
        let Ok(file) = File::open(root.join("lib").join(jar)) else {
            continue;
        };
        let Ok(mut archive) = zip::ZipArchive::new(file) else {
            continue;
        };
        let Ok(entry) = archive.by_name(POM_PROPERTIES) else {
            continue;
        };
        if entry.size() > POM_LIMIT {
            continue;
        }
        let mut data = Vec::new();
        if entry.take(POM_LIMIT + 1).read_to_end(&mut data).is_err()
            || data.len() as u64 > POM_LIMIT
        {
            continue;
        }
        for line in String::from_utf8_lossy(&data).split('\n') {
            let Some((key, value)) = line.trim().split_once('=') else {
                continue;
            };
            let value = value.trim();
            if key.trim() != "version" || !MAVEN_METADATA_VERSION.is_match(value) {
                continue;
            }
            if !version.is_empty() && version != value {
                bail!("安装中存在多个 Maven core 版本");
            }
            version = value.to_owned();
        }
    }
    if version.is_empty() {
        bail!("未找到有效 Maven core 版本元数据");
    }
    Ok(version)
}

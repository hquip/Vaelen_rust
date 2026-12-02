//! Port of `internal/plugin/java.go` (piece 3).

use crate::{
    checksum::valid_hex,
    java_mirror::temurin_mirror_path,
    java_zulu::zulu_artifact,
    util::{fetch_json, fetch_json_with_timeout, joined},
    Artifact, ArtifactProvider, Checksummer, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use reqwest::Url;
use serde::Deserialize;
use std::{cmp::Reverse, collections::BTreeMap, path::Path, sync::LazyLock, time::Duration};

pub struct JavaPlugin;

static VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)*(?:\+[0-9]+(?:\.[0-9]+)*)?$").unwrap());

#[derive(Deserialize, Default)]
#[serde(default)]
struct AdoptiumReleases {
    available_releases: Vec<i32>,
    most_recent_lts: i32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AdoptiumRelease {
    release_type: String,
    release_name: String,
    version_data: VersionData,
    binaries: Vec<Binary>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct VersionData {
    semver: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Binary {
    architecture: String,
    os: String,
    image_type: String,
    jvm_impl: String,
    heap_size: String,
    package: Package,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Package {
    name: String,
    link: String,
    checksum: String,
    size: i64,
}

fn fetch_releases() -> Result<AdoptiumReleases> {
    fetch_json("https://api.adoptium.net/v3/info/available_releases")
}

impl Plugin for JavaPlugin {
    fn name(&self) -> &str {
        "java"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        let mut majors = fetch_releases()?.available_releases;
        majors.sort_unstable_by_key(|&v| Reverse(v));
        Ok(majors
            .into_iter()
            .flat_map(|v| [v.to_string(), format!("temurin-{v}"), format!("zulu-{v}")])
            .collect())
    }
    fn latest_stable(&self) -> Result<String> {
        let lts = fetch_releases()?.most_recent_lts;
        if lts == 0 {
            bail!("未获取到 Java LTS 版本");
        }
        Ok(lts.to_string())
    }
    fn download_url(&self, version: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(version, t)?.url)
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![
            joined(root, &["bin"]),
            joined(root, &["Contents", "Home", "bin"]),
        ]
    }
    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        let home = joined(root, &["Contents", "Home"]);
        BTreeMap::from([(
            "JAVA_HOME".into(),
            if Path::new(&home).is_dir() {
                home
            } else {
                root.into()
            },
        )])
    }
    fn as_checksummer(&self) -> Option<&dyn Checksummer> {
        Some(self)
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

impl Checksummer for JavaPlugin {
    fn checksum(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.sha256)
    }
}

impl ArtifactProvider for JavaPlugin {
    fn artifact(&self, original: &str, t: &Target) -> Result<Artifact> {
        if let Some(v) = original.strip_prefix("zulu-") {
            return zulu_artifact(v, t);
        }
        let version = original.strip_prefix("temurin-").unwrap_or(original);
        let major_text = version.split('.').next().unwrap_or_default();
        let major = major_text
            .parse::<i32>()
            .ok()
            .filter(|m| (1..=9999).contains(m) && m.to_string() == major_text)
            .filter(|_| VERSION.is_match(version))
            .ok_or_else(|| anyhow!("Java 安装版本需要大版本号，如 17 或 21"))?;
        let os = match t.os.as_str() {
            "windows" | "linux" => &t.os,
            "darwin" => "mac",
            _ => bail!("java 不支持的系统: {}", t.os),
        };
        let arch = match t.arch.as_str() {
            "amd64" => "x64",
            "arm64" => "aarch64",
            "386" => "x86",
            _ => bail!("java 不支持的架构: {}", t.arch),
        };
        let query_url = |page: usize| -> Result<Url> {
            Ok(Url::parse_with_params(
                &format!("https://api.adoptium.net/v3/assets/feature_releases/{major}/ga"),
                [
                    ("architecture", arch),
                    ("heap_size", "normal"),
                    ("image_type", "jdk"),
                    ("jvm_impl", "hotspot"),
                    ("os", os),
                    ("page", &page.to_string()),
                    ("page_size", if version == major_text { "1" } else { "20" }),
                    ("project", "jdk"),
                    ("sort_order", "DESC"),
                    ("vendor", "eclipse"),
                ],
            )?)
        };
        let mut releases = Vec::<AdoptiumRelease>::new();
        for page in 0..10 {
            releases = fetch_json_with_timeout(query_url(page)?.as_str(), Duration::from_secs(30))?;
            if version == major_text
                || releases.len() < 20
                || releases.iter().any(|r| {
                    java_release_identity(&r.release_name, &r.version_data.semver) == version
                })
            {
                break;
            }
        }
        let mut selected = None;
        for release in releases {
            if release.release_type != "ga" {
                continue;
            }
            let resolved =
                java_release_identity(&release.release_name, &release.version_data.semver);
            if version != major_text && resolved != version {
                continue;
            }
            for b in release.binaries {
                if b.architecture != arch
                    || b.os != os
                    || b.image_type != "jdk"
                    || b.jvm_impl != "hotspot"
                    || b.heap_size != "normal"
                {
                    continue;
                }
                let p = b.package;
                if temurin_mirror_path(&p.link)
                    != Some(format!("{major}/jdk/{arch}/{os}/{}", p.name))
                {
                    bail!("官方 Java 元数据返回了不匹配的包地址");
                }
                if !valid_hex(&p.checksum, 64) || !(1..=8 << 30).contains(&p.size) {
                    bail!("官方 Java 元数据缺少有效 SHA256 或包大小");
                }
                let mut artifact = Artifact {
                    url: p.link,
                    size: p.size,
                    sha256: p.checksum.to_ascii_lowercase(),
                    ..Artifact::default()
                };
                if !resolved.is_empty() {
                    if !VERSION.is_match(&resolved) {
                        bail!("invalid Java release identity");
                    }
                    artifact.version = if original.starts_with("temurin-") {
                        format!("temurin-{resolved}")
                    } else {
                        resolved.clone()
                    };
                }
                if selected
                    .as_ref()
                    .is_some_and(|previous| previous != &artifact)
                {
                    bail!("官方 Java 元数据包含多个不一致的安装包");
                }
                selected = Some(artifact);
            }
        }
        selected.ok_or_else(|| anyhow!("没有适用于 {}/{} 的 Java {version} JDK 包", t.os, t.arch))
    }
}

fn java_release_identity(name: &str, semver: &str) -> String {
    static JDK8: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^jdk8u([0-9]+)-b([0-9]+)$").unwrap());
    let canonical = name.strip_prefix("jdk-").unwrap_or(name);
    if VERSION.is_match(canonical) {
        return canonical.into();
    }
    if let Some(caps) = JDK8.captures(name) {
        let build = caps[2].parse::<i64>().unwrap_or_default();
        return format!("8.0.{}+{build}", &caps[1]);
    }
    semver.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::{environment, fixture, path_text, set_env},
        java_mirror::JAVA_CHINA_MIRROR,
        mirror::mirror_url,
    };
    use serde_json::{json, Value};
    use std::{cell::Cell, fs, rc::Rc};
    fn java_fixture(mut mutate: impl FnMut(&mut Value) + 'static) -> Rc<Cell<u32>> {
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        fixture(move |url, _| {
            count.set(count.get() + 1);
            assert_eq!(url.host_str(), Some("api.adoptium.net"));
            assert_eq!(url.path(), "/v3/assets/feature_releases/21/ga");
            let query: BTreeMap<_, _> = url.query_pairs().collect();
            assert_eq!(query["image_type"], "jdk");
            assert_eq!(query["vendor"], "eclipse");
            let (arch, os) = (&query["architecture"], &query["os"]);
            let ext = if os == "windows" { ".zip" } else { ".tar.gz" };
            let name = format!("OpenJDK21U-jdk_{arch}_{os}_hotspot_21.0.12_1{ext}");
            let mut b = json!({
                "architecture": arch, "os": os, "image_type": "jdk", "jvm_impl": "hotspot", "heap_size": "normal",
                "package": {
                    "name": name,
                    "link": format!("https://github.com/adoptium/temurin21-binaries/releases/download/jdk-21.0.12%2B1/{name}"),
                    "checksum": "a".repeat(64), "size": 205073461
                }
            });
            mutate(&mut b);
            (
                200,
                json!([{"binaries":[b], "release_type":"ga"}]).to_string(),
            )
        });
        calls
    }
    #[test]
    fn java_artifact_pins_official_url_size_and_sha() {
        let _home = environment();
        set_env("VSM_MIRROR", "cn");
        let calls = java_fixture(|_| {});
        for os in ["windows", "linux", "darwin"] {
            for arch in ["amd64", "arm64"] {
                let a = JavaPlugin.artifact("21", &Target::new(os, arch)).unwrap();
                assert_eq!(a.size, 205073461);
                assert_eq!(a.sha256, "a".repeat(64));
                assert!(a
                    .url
                    .starts_with("https://github.com/adoptium/temurin21-binaries/"));
                assert!(mirror_url(&a.url).starts_with(JAVA_CHINA_MIRROR));
            }
        }
        assert_eq!(calls.get(), 6);
        for version in ["../21", "21.invalid", "-1", "0"] {
            assert!(JavaPlugin
                .artifact(version, &Target::new("windows", "amd64"))
                .is_err());
        }
        assert_eq!(calls.get(), 6);
    }
    #[test]
    fn java_rejects_missing_digest_wrong_platform_and_foreign_url() {
        for mode in ["digest", "size", "platform", "url", "filename"] {
            java_fixture(move |b| match mode {
                "digest" => b["package"]["checksum"] = json!(""),
                "size" => b["package"]["size"] = json!(0),
                "platform" => b["architecture"] = json!("aarch64"),
                "url" => b["package"]["link"] = json!("https://evil.example/installer.zip"),
                "filename" => b["package"]["name"] = json!("different.zip"),
                _ => unreachable!(),
            });
            assert!(
                JavaPlugin
                    .artifact("21", &Target::new("windows", "amd64"))
                    .is_err(),
                "{mode}"
            );
        }
    }
    #[test]
    fn java_home_and_bin_paths_handle_mac_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let root = path_text(tmp.path());
        assert_eq!(JavaPlugin.exec_env(root)["JAVA_HOME"], root);
        let home = tmp.path().join("Contents").join("Home");
        let bin = home.join("bin");
        fs::create_dir_all(&bin).unwrap();
        assert_eq!(JavaPlugin.exec_env(root)["JAVA_HOME"], path_text(&home));
        assert!(JavaPlugin
            .bin_paths(root)
            .contains(&path_text(&bin).to_owned()));
    }
    #[test]
    fn java_does_not_install_early_access_as_stable() {
        fixture(|_, _| {
            (
                200,
                r#"[{"release_type":"ea","binaries":[{"architecture":"x64","os":"windows","image_type":"jdk","jvm_impl":"hotspot","heap_size":"normal"}]}]"#,
            )
        });
        assert!(JavaPlugin
            .artifact("21", &Target::new("windows", "amd64"))
            .is_err());
    }
    #[test]
    fn java_release_identity_keeps_exact_build() {
        for (name, semver, want) in [
            ("jdk-21.0.12.1+1", "21.0.12+101.0.LTS", "21.0.12.1+1"),
            ("jdk8u482-b08", "8.0.482+8", "8.0.482+8"),
            ("jdk-17.0.16+8", "17.0.16+8.LTS", "17.0.16+8"),
        ] {
            assert_eq!(java_release_identity(name, semver), want);
        }
    }
}

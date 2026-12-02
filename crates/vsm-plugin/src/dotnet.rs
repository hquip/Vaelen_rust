//! Port of `internal/plugin/dotnet.go` (piece 3).

use crate::{
    checksum::{fetch_json_official, valid_hex},
    util::{compare_ver, ext_for},
    Artifact, ArtifactProvider, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use reqwest::Url;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

pub struct DotnetPlugin;

pub(crate) static SDK_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$").unwrap());
const METADATA: &str = "https://builds.dotnet.microsoft.com/dotnet/release-metadata/";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Channel {
    #[serde(rename = "channel-version")]
    name: String,
    #[serde(rename = "latest-sdk")]
    latest: String,
    #[serde(rename = "support-phase")]
    phase: String,
}
impl Channel {
    fn supported(&self) -> bool {
        matches!(self.phase.as_str(), "active" | "maintenance")
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Release {
    sdk: Option<Sdk>,
    sdks: Vec<Sdk>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Sdk {
    version: String,
    files: Vec<Package>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Package {
    rid: String,
    url: String,
    hash: String,
}

fn channels() -> Result<Vec<Channel>> {
    #[derive(Deserialize)]
    struct Index {
        #[serde(rename = "releases-index", default)]
        channels: Vec<Channel>,
    }
    Ok(fetch_json_official::<Index>(&format!("{METADATA}releases-index.json"))?.channels)
}

fn releases(channel: &str) -> Result<Vec<Release>> {
    #[derive(Deserialize)]
    struct Releases {
        #[serde(default)]
        releases: Vec<Release>,
    }
    Ok(fetch_json_official::<Releases>(&format!("{METADATA}{channel}/releases.json"))?.releases)
}

fn sdk_entries(releases: Vec<Release>) -> impl Iterator<Item = Sdk> {
    releases
        .into_iter()
        .flat_map(|r| r.sdks.into_iter().chain(r.sdk))
}

impl Plugin for DotnetPlugin {
    fn name(&self) -> &str {
        "dotnet"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        static CHANNEL: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[0-9]+\.[0-9]+$").unwrap());
        let mut versions = BTreeSet::new();
        for channel in channels()?
            .into_iter()
            .filter(|c| c.supported() && CHANNEL.is_match(&c.name))
        {
            versions.extend(
                sdk_entries(releases(&channel.name)?)
                    .map(|sdk| sdk.version)
                    .filter(|v| SDK_VERSION.is_match(v)),
            );
        }
        let mut versions: Vec<_> = versions.into_iter().collect();
        versions.sort_by(|a, b| compare_ver(b, a));
        Ok(versions)
    }
    fn latest_stable(&self) -> Result<String> {
        channels()?
            .into_iter()
            .filter(|c| c.supported() && SDK_VERSION.is_match(&c.latest))
            .map(|c| c.latest)
            .max_by(|a, b| compare_ver(a, b))
            .ok_or_else(|| anyhow!("未找到受支持的 .NET 稳定 SDK"))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.url)
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![root.into()]
    }
    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("DOTNET_ROOT".into(), root.into()),
            ("DOTNET_ROOT_X64".into(), root.into()),
            ("DOTNET_ROOT_ARM64".into(), root.into()),
            ("DOTNET_MULTILEVEL_LOOKUP".into(), "0".into()),
        ])
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

impl ArtifactProvider for DotnetPlugin {
    fn artifact(&self, v: &str, t: &Target) -> Result<Artifact> {
        if !SDK_VERSION.is_match(v) {
            bail!(".NET SDK 版本需要完整版本号，如 8.0.408");
        }
        let os = match t.os.as_str() {
            "windows" => "win",
            "linux" => "linux",
            "darwin" => "osx",
            _ => "",
        };
        let arch = match t.arch.as_str() {
            "amd64" => "x64",
            "arm64" => "arm64",
            _ => "",
        };
        if os.is_empty() || arch.is_empty() {
            bail!(".NET 不支持 {}/{}", t.os, t.arch);
        }
        let (channel, _) = v.rsplit_once('.').unwrap();
        let rid = format!("{os}-{arch}");
        select_dotnet_artifact(v, &rid, ext_for(&t.os), releases(channel)?)
    }
}

fn select_dotnet_artifact(
    v: &str,
    rid: &str,
    ext: &str,
    releases: Vec<Release>,
) -> Result<Artifact> {
    for f in sdk_entries(releases)
        .filter(|sdk| sdk.version == v)
        .flat_map(|sdk| sdk.files)
    {
        if f.rid != rid || !f.url.ends_with(ext) {
            continue;
        }
        let official = Url::parse(&f.url).is_ok_and(|u| {
            u.scheme() == "https"
                && u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && matches!(
                    u.host_str(),
                    Some(
                        "builds.dotnet.microsoft.com"
                            | "download.visualstudio.microsoft.com"
                            | "dotnetcli.azureedge.net"
                    )
                )
        });
        if !official {
            bail!("无效 .NET 官方下载地址");
        }
        if !valid_hex(&f.hash, 128) {
            bail!("无效 .NET 官方 SHA512");
        }
        return Ok(Artifact {
            version: v.into(),
            url: f.url,
            sha512: f.hash.to_ascii_lowercase(),
            format: ext[1..].into(),
            ..Artifact::default()
        });
    }
    bail!("未找到 .NET SDK {v} 的 {rid} 安装包")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{fixtures::fixture, registry::get};
    use serde_json::json;
    use std::{cell::Cell, rc::Rc};
    #[test]
    fn dotnet_official_sdk_uses_publisher_sha512_for_six_targets() {
        let bad = Rc::new(Cell::new(false));
        let bad_hash = bad.clone();
        fixture(move |url, _| {
            assert_eq!(url.host_str(), Some("builds.dotnet.microsoft.com"));
            if url.path().ends_with("releases-index.json") {
                return (200, r#"{"releases-index":[{"channel-version":"11.0","latest-sdk":"11.0.100-preview.1","support-phase":"preview"},{"channel-version":"8.0","latest-sdk":"8.0.408","support-phase":"active"}]}"#.into());
            }
            assert_eq!(url.path(), "/dotnet/release-metadata/8.0/releases.json");
            let files: Vec<_> = ["win-x64", "win-arm64", "linux-x64", "linux-arm64", "osx-x64", "osx-arm64"].into_iter()
                .map(|rid| {
                    let ext = if rid.starts_with("win") { "zip" } else { "tar.gz" };
                    let hash = if bad_hash.get() { "invalid".into() } else { "a".repeat(128) };
                    json!({"rid":rid,"url":format!("https://builds.dotnet.microsoft.com/dotnet/Sdk/8.0.408/dotnet-sdk-8.0.408-{rid}.{ext}"),"hash":hash})
                }).collect();
            (
                200,
                json!({"releases":[{"sdk":{"version":"8.0.408","files":files}}]}).to_string(),
            )
        });
        let p = get("dotnet").unwrap();
        assert_eq!(p.latest_stable().unwrap(), "8.0.408");
        assert_eq!(p.list_all().unwrap(), ["8.0.408"]);
        let provider = p.as_artifact_provider().unwrap();
        for os in ["windows", "linux", "darwin"] {
            for arch in ["amd64", "arm64"] {
                let a = provider
                    .artifact("8.0.408", &Target::new(os, arch))
                    .unwrap();
                assert_eq!(a.sha512, "a".repeat(128));
                assert!(a.sha256.is_empty());
            }
        }
        bad.set(true);
        assert!(provider
            .artifact("8.0.408", &Target::new("windows", "amd64"))
            .is_err());
    }
}

//! Port of `internal/plugin/official_sdks.go` (piece 3).

use crate::{
    checksum::{fetch_json_official, fetch_official, valid_hex},
    dotnet::SDK_VERSION,
    github_backend::asset_format,
    language_sources::sorted_language_versions,
    manifest::is_local_bin,
    util::{ext_for, joined},
    Artifact, ArtifactProvider, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use reqwest::Url;
use serde::Deserialize;
use std::collections::BTreeMap;

pub enum OfficialSdk {
    Dart,
    Julia,
    Flutter,
}

const DART: &str = "https://storage.googleapis.com/dart-archive/channels/stable/release/";
const FLUTTER: &str = "https://storage.googleapis.com/flutter_infra_release/";

impl Plugin for OfficialSdk {
    fn name(&self) -> &str {
        match self {
            Self::Dart => "dart",
            Self::Julia => "julia",
            Self::Flutter => "flutter",
        }
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        let mut paths = vec![joined(root, &["bin"])];
        if matches!(self, Self::Julia) {
            paths.push(joined(root, &["Contents", "Resources", "julia", "bin"]));
        }
        paths
    }
    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        if matches!(self, Self::Flutter) {
            BTreeMap::from([("FLUTTER_ROOT".into(), root.into())])
        } else {
            BTreeMap::new()
        }
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.url)
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("{} 无稳定版本", self.name()))
    }
    fn list_all(&self) -> Result<Vec<String>> {
        let versions: Vec<String> = match self {
            Self::Dart => {
                #[derive(Deserialize)]
                struct Version {
                    #[serde(default)]
                    version: String,
                }
                vec![fetch_json_official::<Version>(&format!("{DART}latest/VERSION"))?.version]
            }
            Self::Julia => julia_versions()?
                .into_iter()
                .filter(|(_, r)| r.stable)
                .map(|(v, _)| v)
                .collect(),
            Self::Flutter => flutter_versions(&Target::current().os)?
                .into_iter()
                .filter(|r| r.channel == "stable")
                .map(|r| r.version)
                .collect(),
        };
        Ok(sorted_language_versions(
            versions.into_iter().filter(|v| SDK_VERSION.is_match(v)),
        ))
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct JuliaRelease {
    stable: bool,
    files: Vec<JuliaFile>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct JuliaFile {
    url: String,
    triplet: String,
    sha256: String,
    size: i64,
    os: String,
    arch: String,
    extension: String,
}
fn julia_versions() -> Result<BTreeMap<String, JuliaRelease>> {
    fetch_json_official("https://julialang-s3.julialang.org/bin/versions.json")
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlutterRelease {
    version: String,
    channel: String,
    #[serde(rename = "dart_sdk_arch")]
    arch: String,
    archive: String,
    sha256: String,
}

fn flutter_versions(os: &str) -> Result<Vec<FlutterRelease>> {
    #[derive(Deserialize)]
    struct Index {
        #[serde(default)]
        releases: Vec<FlutterRelease>,
    }
    let platform = match os {
        "windows" | "linux" => os,
        "darwin" => "macos",
        _ => bail!("Flutter 不支持 {os}"),
    };
    Ok(
        fetch_json_official::<Index>(&format!("{FLUTTER}releases/releases_{platform}.json"))?
            .releases,
    )
}

impl ArtifactProvider for OfficialSdk {
    fn artifact(&self, v: &str, t: &Target) -> Result<Artifact> {
        if !SDK_VERSION.is_match(v) {
            bail!("{} 需要完整稳定版本号", self.name());
        }
        let arch = match t.arch.as_str() {
            "amd64" => "x64",
            "arm64" => "arm64",
            _ => bail!("不支持架构 {}", t.arch),
        };
        match self {
            Self::Dart => {
                let os = match t.os.as_str() {
                    "windows" | "linux" => &t.os,
                    "darwin" => "macos",
                    _ => bail!("Dart 不支持 {}", t.os),
                };
                let url = format!("{DART}{v}/sdk/dartsdk-{os}-{arch}-release.zip");
                let data = fetch_official(&format!("{url}.sha256sum"))?;
                let data = String::from_utf8_lossy(&data);
                let checksum = data
                    .split_whitespace()
                    .next()
                    .filter(|sum| valid_hex(sum, 64))
                    .ok_or_else(|| anyhow!("Dart 官方 SHA256 无效"))?;
                return Ok(Artifact {
                    version: v.into(),
                    url,
                    sha256: checksum.to_ascii_lowercase(),
                    format: "zip".into(),
                    ..Artifact::default()
                });
            }
            Self::Julia => {
                let releases = julia_versions()?;
                let os = match t.os.as_str() {
                    "windows" => "winnt",
                    "linux" => "linux",
                    "darwin" => "mac",
                    _ => "",
                };
                let arch = if arch == "x64" { "x86_64" } else { "aarch64" };
                let format = &ext_for(&t.os)[1..];
                for f in releases
                    .get(v)
                    .into_iter()
                    .flat_map(|release| &release.files)
                {
                    if f.os != os
                        || f.arch != arch
                        || f.extension != format
                        || f.triplet.contains("musl")
                    {
                        continue;
                    }
                    if !Url::parse(&f.url).is_ok_and(|u| {
                        u.scheme() == "https"
                            && u.port().is_none()
                            && u.host_str() == Some("julialang-s3.julialang.org")
                    }) {
                        bail!("Julia 官方地址无效");
                    }
                    return Ok(Artifact {
                        version: v.into(),
                        url: f.url.clone(),
                        sha256: f.sha256.clone(),
                        size: f.size,
                        format: format.into(),
                        ..Artifact::default()
                    });
                }
            }
            Self::Flutter => {
                for r in flutter_versions(&t.os)? {
                    if r.version != v
                        || r.channel != "stable"
                        || !(r.arch == arch || r.arch.is_empty() && arch == "x64")
                    {
                        continue;
                    }
                    if r.archive.is_empty()
                        || !is_local_bin(&r.archive)
                        || r.archive.contains(['\\', ':', '?', '#'])
                    {
                        bail!("Flutter 官方归档路径无效");
                    }
                    let format = asset_format(&r.archive);
                    if format == Some("binary") {
                        continue;
                    }
                    return Ok(Artifact {
                        version: v.into(),
                        url: format!("{FLUTTER}flutter/{}", r.archive),
                        sha256: r.sha256,
                        format: format.unwrap_or_default().into(),
                        ..Artifact::default()
                    });
                }
            }
        }
        bail!(
            "{} {v} 没有 {}/{} 的可用归档；可纳管官方本机安装",
            self.name(),
            t.os,
            t.arch
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::fixture,
        github_backend::catalog,
        registry::{detect_commands, get},
        support::support,
    };
    use serde_json::json;
    #[test]
    fn official_dart_julia_flutter_select_exact_platform_and_digest() {
        fixture(|url, _| {
            let path = url.path();
            let body = if path.ends_with("latest/VERSION") {
                r#"{"version":"3.8.1"}"#.into()
            } else if path.ends_with(".sha256sum") {
                format!("{}  sdk.zip", "b".repeat(64))
            } else if path.ends_with("versions.json") {
                json!({"1.11.5":{"stable":true,"files":[{"url":"https://julialang-s3.julialang.org/bin/linux/x64/1.11/julia.tar.gz","os":"linux","arch":"x86_64","extension":"tar.gz","triplet":"x86_64-linux-gnu","sha256":"c".repeat(64),"size":123}]}}).to_string()
            } else if path.ends_with("releases_macos.json") {
                json!({"releases":[{"version":"3.32.0","channel":"stable","dart_sdk_arch":"arm64","archive":"stable/macos/flutter_macos_arm64_3.32.0-stable.zip","sha256":"d".repeat(64)},{"version":"3.33.0","channel":"beta","dart_sdk_arch":"arm64","archive":"beta.zip","sha256":"e".repeat(64)}]}).to_string()
            } else {
                panic!("unexpected path {path}");
            };
            (200, body)
        });
        for (name, v, os, arch, suffix, sum) in [
            (
                "dart",
                "3.8.1",
                "windows",
                "amd64",
                "dartsdk-windows-x64-release.zip",
                "b",
            ),
            ("julia", "1.11.5", "linux", "amd64", "julia.tar.gz", "c"),
            (
                "flutter",
                "3.32.0",
                "darwin",
                "arm64",
                "flutter_macos_arm64_3.32.0-stable.zip",
                "d",
            ),
        ] {
            let p = get(name).unwrap();
            let a = p
                .as_artifact_provider()
                .unwrap()
                .artifact(v, &Target::new(os, arch))
                .unwrap();
            assert!(a.url.ends_with(suffix));
            assert_eq!(a.sha256, sum.repeat(64));
        }
        assert!(OfficialSdk::Flutter
            .artifact("3.32.0", &Target::new("darwin", "amd64"))
            .is_err());
    }
    #[test]
    fn language_catalog_contains_requested_families_and_real_commands() {
        for (query, tool) in [
            ("C#", "dotnet"),
            ("VB.NET", "dotnet"),
            ("C++", "gcc"),
            ("Objective-C", "clang"),
            ("Fortran", "gfortran"),
            ("Ada", "gnat"),
            ("COBOL", "cobol"),
            ("PowerShell", "powershell"),
            ("Assembly", "nasm"),
            ("VHDL", "ghdl"),
            ("TypeScript", "typescript"),
        ] {
            assert!(
                catalog(query).iter().any(|r| r.name == tool),
                "{query}: {tool}"
            );
        }
        let cmds = detect_commands();
        for (tool, wanted) in [
            ("gcc", "gcc"),
            ("clang", "clang"),
            ("msvc", "cl"),
            ("dotnet", "dotnet"),
            ("purescript", "purs"),
            ("solidity", "solc"),
            ("erlang", "erl"),
            ("ldc", "ldc2"),
        ] {
            assert!(cmds[tool].contains(&wanted.into()), "{tool}: {wanted}");
        }
        assert_eq!(
            support("msvc", &Target::new("linux", "amd64")).mode,
            "unavailable"
        );
        assert_eq!(
            support("gcc", &Target::new("windows", "amd64")).mode,
            "adopt"
        );
    }
}

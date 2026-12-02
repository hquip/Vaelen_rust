//! Port of `internal/plugin/java_zulu.go` (piece 3).

use crate::{
    checksum::valid_hex,
    util::{ext_for, fetch_json_with_timeout, path_unescape},
    Artifact, Target,
};
use anyhow::{anyhow, bail, Result};
use regex::Regex;
use reqwest::Url;
use serde::Deserialize;
use std::{sync::LazyLock, time::Duration};

const PACKAGES: &str = "https://api.azul.com/metadata/v1/zulu/packages/";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Package {
    package_uuid: String,
    name: String,
    java_version: Vec<i32>,
    distro_version: Vec<i32>,
    openjdk_build_number: i32,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Detail {
    download_url: String,
    sha256_hash: String,
    size: i64,
    os: String,
    arch: String,
    hw_bitness: i32,
    release_status: String,
    java_package_type: String,
    package_uuid: String,
}

pub(crate) fn zulu_artifact(version: &str, target: &Target) -> Result<Artifact> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[0-9]+(?:\.[0-9]+)*(?:\+[0-9]+)?$").unwrap());
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-f0-9-]{36}$").unwrap());
    if !VERSION.is_match(version) {
        bail!("Zulu 版本格式无效");
    }
    let platform = match target.os.as_str() {
        "linux" | "windows" => &target.os,
        "darwin" => "macos",
        _ => bail!("Zulu 不支持此平台"),
    };
    let arch = match target.arch.as_str() {
        "amd64" => "x86",
        "arm64" => "arm",
        _ => bail!("Zulu 不支持此平台"),
    };
    let (java_version, build) = version.split_once('+').unwrap_or((version, ""));
    let exact = java_version.contains('.');
    let mut params = vec![
        ("arch", arch),
        ("archive_type", &ext_for(&target.os)[1..]),
        ("availability_types", "CA"),
        ("hw_bitness", "64"),
        ("java_package_type", "jdk"),
        ("java_version", java_version),
        ("javafx_bundled", "false"),
    ];
    if !exact {
        params.push(("latest", "true"));
    }
    params.extend([("os", platform), ("release_status", "ga")]);
    let query = Url::parse_with_params(PACKAGES, params)?;
    let packages: Vec<Package> = fetch_json_with_timeout(query.as_str(), Duration::from_secs(30))?;
    let mut selected: Option<(Package, String)> = None;
    for p in packages {
        if ["-crac-", "-fx-", "-musl-"]
            .iter()
            .any(|kind| p.name.contains(kind))
            || !ID.is_match(&p.package_uuid)
            || p.java_version.is_empty()
        {
            continue;
        }
        let resolved = p
            .java_version
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(".");
        if exact && resolved != java_version
            || !build.is_empty() && p.openjdk_build_number.to_string() != build
        {
            continue;
        }
        if selected.as_ref().is_none_or(|(prev, _)| {
            p.distro_version
                .iter()
                .zip(&prev.distro_version)
                .find(|(a, b)| a != b)
                .is_some_and(|(a, b)| a > b)
        }) {
            let version = format!("zulu-{resolved}+{}", p.openjdk_build_number);
            selected = Some((p, version));
        }
    }
    let (package, version) = selected.ok_or_else(|| anyhow!("没有匹配的 Zulu GA JDK 包"))?;
    let detail: Detail = fetch_json_with_timeout(
        &format!("{PACKAGES}{}", package.package_uuid),
        Duration::from_secs(30),
    )?;
    let valid = detail.download_url.starts_with("https://cdn.azul.com/")
        && Url::parse(&detail.download_url).is_ok_and(|url| {
            !url.query().is_some_and(|q| !q.is_empty())
                && !url.fragment().is_some_and(|f| !f.is_empty())
                && path_unescape(url.path()).starts_with("/zulu/bin/")
        });
    if !valid {
        bail!("Zulu 返回了非官方包地址");
    }
    if !valid_hex(&detail.sha256_hash, 64)
        || !(1..=8 << 30).contains(&detail.size)
        || detail.os != platform
        || detail.arch != arch
        || detail.hw_bitness != 64
        || detail.release_status != "ga"
        || detail.java_package_type != "jdk"
        || detail.package_uuid != package.package_uuid
    {
        bail!("Zulu 包身份、平台或摘要不匹配");
    }
    Ok(Artifact {
        version,
        url: detail.download_url,
        sha256: detail.sha256_hash.to_ascii_lowercase(),
        size: detail.size,
        ..Artifact::default()
    })
}

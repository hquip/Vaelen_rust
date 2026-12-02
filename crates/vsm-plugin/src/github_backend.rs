//! Port of `internal/plugin/github_backend.go` (piece 3).

use anyhow::{bail, Result};
use regex::Regex;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, sync::LazyLock};

use crate::{
    checksum::{fetch_json_official, valid_hex},
    host_guides::guide_ids,
    manifest::{validate_manifest, Manifest, ManifestSource},
    registry::{active_registry, command_names, Registry},
    support::{matches_support, support_for, ToolSupport},
    util::{path_escape, path_unescape, GhRelease},
    Artifact, Plugin, Target,
};

pub fn definition_id(plugin: &dyn Plugin) -> String {
    let version = format!("native-v1:{}", plugin.name());
    let definition = plugin.manifest_definition().unwrap_or(&version);
    format!("{:x}", Sha256::digest(definition))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogTool {
    pub name: String,
    pub installable: bool,
    pub source: String,
    pub commands: Vec<String>,
    pub support: ToolSupport,
}

pub fn catalog(query: &str) -> Vec<CatalogTool> {
    catalog_for(active_registry(), query)
}

pub(crate) fn catalog_for(registry: &Registry, query: &str) -> Vec<CatalogTool> {
    let query = query.to_lowercase();
    let target = Target::current();
    registry.with_plugins(|plugins| {
        let mut names: BTreeSet<&str> = plugins.keys().copied().collect();
        for id in guide_ids() {
            names.insert(id);
        }
        names
            .into_iter()
            .filter_map(|name| {
                let plugin = plugins.get(name).map(|p| p.as_ref());
                let details = support_for(name, &target, plugin);
                let (source, installable) = match plugin.map(Plugin::manifest) {
                    None => (details.mode.clone(), false),
                    Some(None) => ("native".into(), true),
                    Some(Some(m)) => (
                        format!("{}:{}", m.source.kind, m.source.repo),
                        m.source.kind == "github-auto" || !m.assets.is_empty(),
                    ),
                };
                if !matches_support(name, &query, &details)
                    && (plugin.is_none() || !source.to_lowercase().contains(&query))
                {
                    return None;
                }
                let installable =
                    installable && matches!(details.mode.as_str(), "install" | "release");
                let commands = plugin.map_or_else(Vec::new, |p| command_names(name, p));
                Some(CatalogTool {
                    commands,
                    name: name.into(),
                    installable,
                    source,
                    support: details,
                })
            })
            .collect()
    })
}

pub fn github_manifest(
    name: &str,
    repo: &str,
    command: &str,
    bin: &str,
    pattern: &str,
) -> Result<Manifest> {
    static REPO: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$").unwrap());
    if !REPO.is_match(repo) {
        bail!("GitHub source requires owner/repo");
    }
    let m = Manifest {
        name: name.into(),
        source: ManifestSource {
            kind: "github-auto".into(),
            repo: repo.into(),
            ..ManifestSource::default()
        },
        bin: bin.into(),
        commands: vec![if command.is_empty() {
            name.into()
        } else {
            command.into()
        }],
        match_: pattern.into(),
        ..Manifest::default()
    };
    validate_manifest(&m)?;
    Ok(m)
}

pub(crate) fn github_artifact(m: &Manifest, version: &str, target: &Target) -> Result<Artifact> {
    let endpoint = |tag: &str| {
        format!(
            "https://api.github.com/repos/{}/releases/tags/{}",
            m.source.repo,
            path_escape(tag)
        )
    };
    let release: GhRelease = match fetch_json_official(&endpoint(version)) {
        Err(err) if !version.starts_with('v') && err.to_string().contains("HTTP 404") => {
            fetch_json_official(&endpoint(&format!("v{version}")))?
        }
        result => result?,
    };
    select_github_artifact(m, version, target, release)
}

fn select_github_artifact(
    m: &Manifest,
    version: &str,
    target: &Target,
    release: GhRelease,
) -> Result<Artifact> {
    if release.draft
        || release
            .tag_name
            .strip_prefix('v')
            .unwrap_or(&release.tag_name)
            != version.strip_prefix('v').unwrap_or(version)
    {
        bail!("GitHub returned a different or draft release");
    }
    let prefix = format!("/{}/releases/download/{}/", m.source.repo, release.tag_name);
    let mut selected: Vec<_> = release
        .assets
        .into_iter()
        .filter_map(|asset| {
            if !matches_release_platform(&asset.name, target) || !asset.name.contains(&m.match_) {
                return None;
            }
            let format = asset_format(&asset.name)?;
            let digest = asset.digest.as_deref()?.strip_prefix("sha256:")?;
            if !valid_hex(digest, 64) || !(1..=8 << 30).contains(&asset.size) {
                return None;
            }
            let url = Url::parse(&asset.url).ok()?;
            if !asset.url.starts_with("https://github.com/")
                || url.query().is_some_and(|q| !q.is_empty())
                || url.fragment().is_some_and(|f| !f.is_empty())
                || path_unescape(url.path()).strip_prefix(&prefix) != Some(asset.name.as_str())
            {
                return None;
            }
            Some(Artifact {
                url: asset.url,
                sha256: digest.to_ascii_lowercase(),
                size: asset.size,
                format: format.into(),
                version: release.tag_name.clone(),
                ..Artifact::default()
            })
        })
        .collect();
    if selected.len() != 1 {
        bail!(
            "{} {}/{} 匹配到 {} 个具有官方摘要的包；请用 --match 明确筛选，或配置 assets",
            m.name,
            target.os,
            target.arch,
            selected.len()
        );
    }
    Ok(selected.remove(0))
}

pub(crate) fn asset_format(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    for format in ["tar.gz", "tar.xz", "zip", "tgz"] {
        if lower.ends_with(&format!(".{format}")) {
            return Some(format);
        }
    }
    if [".tar.bz2", ".bz2", ".7z", ".rar", ".zst"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return None;
    }
    Some("binary")
}

fn matches_release_platform(name: &str, target: &Target) -> bool {
    let lower = name.to_ascii_lowercase();
    if [
        "checksum", "sha256", "sha512", ".asc", ".sig", ".json", ".txt", ".deb", ".rpm", ".msi",
        ".pkg", ".dmg", "android", "freebsd", "musl", "debug", "symbols",
    ]
    .iter()
    .any(|bad| lower.contains(bad))
    {
        return false;
    }
    let has = |token| {
        lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| part == token)
    };
    let os_match = match target.os.as_str() {
        "windows" => ["windows", "win", "win64", "mingw"].into_iter().any(has),
        "darwin" => ["darwin", "macos", "mac", "osx", "apple"]
            .into_iter()
            .any(has),
        "linux" => has("linux"),
        _ => false,
    };
    let arch_match = match target.arch.as_str() {
        "amd64" => {
            has("amd64") || has("x64") || lower.contains("x86_64") || lower.contains("x86-64")
        }
        "arm64" => has("arm64") || has("aarch64"),
        _ => false,
    };
    os_match && arch_match
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::fixture;
    use serde_json::json;
    #[test]
    fn github_backend_selects_one_verified_platform_asset() {
        for mode in ["valid", "ambiguous", "digest", "foreign"] {
            fixture(move |url, _| {
                assert_eq!(url.host_str(), Some("api.github.com"));
                if !url.path().ends_with("/v1.2.3") {
                    return (404, String::new());
                }
                let asset = |name| {
                    json!({"name":name,"size":100,"digest":format!("sha256:{}", "a".repeat(64)),
                    "browser_download_url":format!("https://github.com/example/tool/releases/download/v1.2.3/{name}")})
                };
                let mut chosen = asset("tool-x86_64-pc-windows-msvc.zip");
                match mode {
                    "digest" => chosen["digest"] = json!(""),
                    "foreign" => {
                        chosen["browser_download_url"] = json!("https://evil.example/tool.zip")
                    }
                    _ => {}
                }
                let mut assets = vec![
                    chosen,
                    asset("tool-aarch64-apple-darwin.tar.gz"),
                    asset("tool-x86_64-unknown-linux-gnu.tar.gz"),
                    asset("tool-x86_64-unknown-linux-musl.tar.gz"),
                ];
                if mode == "ambiguous" {
                    assets.push(asset("tool-amd64-windows.zip"));
                }
                (
                    200,
                    json!({"tag_name":"v1.2.3","assets":assets}).to_string(),
                )
            });
            let m = github_manifest("tool", "example/tool", "tool", "", "").unwrap();
            let a = github_artifact(&m, "1.2.3", &Target::new("windows", "amd64"));
            if mode == "valid" {
                let a = a.unwrap();
                assert_eq!(
                    (a.format.as_str(), a.version.as_str(), a.size),
                    ("zip", "v1.2.3", 100)
                );
            } else {
                assert!(a.is_err(), "{mode}: {a:?}");
            }
        }
    }
    #[test]
    fn generic_platform_matching_does_not_cross_architectures() {
        for (name, os, arch, wanted) in [
            (
                "tool-x86_64-unknown-linux-gnu.tar.gz",
                "linux",
                "amd64",
                true,
            ),
            (
                "tool-x86_64-unknown-linux-musl.tar.gz",
                "linux",
                "amd64",
                false,
            ),
            ("tool-aarch64-apple-darwin.tar.gz", "darwin", "arm64", true),
            ("tool-aarch64-apple-darwin.tar.gz", "darwin", "amd64", false),
            ("tool-linux-amd64.sha256", "linux", "amd64", false),
        ] {
            assert_eq!(
                matches_release_platform(name, &Target::new(os, arch)),
                wanted
            );
        }
    }
}

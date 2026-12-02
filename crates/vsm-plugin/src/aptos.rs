//! Port of `internal/plugin/aptos.go` (piece 3).

use crate::{
    checksum::fetch_json_official,
    dotnet::SDK_VERSION,
    language_sources::{publisher_release_artifact, sorted_language_versions},
    util::joined,
    Artifact, ArtifactProvider, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

pub struct AptosPlugin;

impl Plugin for AptosPlugin {
    fn name(&self) -> &str {
        "aptos"
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![root.into(), joined(root, &["bin"])]
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn list_all(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Ref {
            #[serde(rename = "ref")]
            name: String,
        }
        let refs: Vec<Ref> = fetch_json_official(
            "https://api.github.com/repos/aptos-labs/aptos-core/git/matching-refs/tags/aptos-cli-v",
        )?;
        Ok(sorted_language_versions(refs.into_iter().filter_map(|r| {
            let v = r
                .name
                .strip_prefix("refs/tags/aptos-cli-v")
                .unwrap_or(&r.name);
            SDK_VERSION.is_match(v).then(|| v.into())
        })))
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("未找到 Aptos CLI 稳定版本"))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        Ok(self.artifact(v, t)?.url)
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

impl ArtifactProvider for AptosPlugin {
    fn artifact(&self, v: &str, t: &Target) -> Result<Artifact> {
        if !SDK_VERSION.is_match(v) {
            bail!("Aptos CLI 需要完整稳定版本号");
        }
        let platform = match (t.os.as_str(), t.arch.as_str()) {
            ("windows", "amd64") => "Windows-x86_64",
            ("linux", "amd64") => "Linux-x86_64",
            ("linux", "arm64") => "Linux-aarch64",
            ("darwin", "amd64") => "macOS-x86_64",
            ("darwin", "arm64") => "macOS-arm64",
            _ => bail!("Aptos CLI 暂无 {}/{} 安装包", t.os, t.arch),
        };
        let want = format!("aptos-cli-{v}-{platform}.zip");
        publisher_release_artifact(
            "aptos-labs/aptos-core",
            &format!("aptos-cli-v{v}"),
            "zip",
            |name| name == want,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fixtures::fixture,
        github_backend::catalog,
        registry::get,
        support::{support, version_mode},
    };
    use serde_json::json;
    #[test]
    fn aptos_uses_cli_tags_and_publisher_digest_for_exact_platform() {
        fixture(|u, _| {
            if u.path().contains("matching-refs") {
                return (200, r#"[{"ref":"refs/tags/aptos-cli-v9.6.0"},{"ref":"refs/tags/aptos-cli-v9.5.1"},{"ref":"refs/tags/aptos-cli-v99.0.0-rc.1"},{"ref":"refs/tags/aptos-node-v99.0.0"}]"#.into());
            }
            let assets: Vec<_> = ["Windows-x86_64", "Linux-x86_64", "Linux-aarch64", "macOS-x86_64", "macOS-arm64"].into_iter()
                .map(|platform| {
                    let name = format!("aptos-cli-9.6.0-{platform}.zip");
                    json!({"name":name,"browser_download_url":format!("https://github.com/aptos-labs/aptos-core/releases/download/aptos-cli-v9.6.0/{name}"),
                        "size":123,"digest":format!("sha256:{}", "c".repeat(64))})
                }).collect();
            (
                200,
                json!({"tag_name":"aptos-cli-v9.6.0","assets":assets}).to_string(),
            )
        });
        let p = get("aptos").unwrap();
        assert_eq!(p.list_all().unwrap(), ["9.6.0", "9.5.1"]);
        let provider = p.as_artifact_provider().unwrap();
        for (os, arch) in [
            ("windows", "amd64"),
            ("linux", "amd64"),
            ("linux", "arm64"),
            ("darwin", "amd64"),
            ("darwin", "arm64"),
        ] {
            let a = provider.artifact("9.6.0", &Target::new(os, arch)).unwrap();
            assert_eq!(a.sha256, "c".repeat(64));
            assert_eq!(a.format, "zip");
        }
        assert!(provider
            .artifact("9.6.0", &Target::new("windows", "arm64"))
            .is_err());
        for query in [
            "Cairo", "Move", "J", "BQN", "Rebol", "Hare", "Hylo", "Eiffel", "Pharo", "Squeak",
            "MATLAB", "Delphi", "NetLogo",
        ] {
            assert!(!catalog(query).is_empty(), "{query}");
        }
        for name in ["red", "vale", "kona", "ucblogo"] {
            assert!(get(name).is_some());
            assert_eq!(version_mode(name), "label", "{name}");
            assert_eq!(support(name, &Target::new("linux", "amd64")).mode, "adopt");
        }
    }
}

//! Port of `internal/plugin/bun.go` (piece 3).

use crate::{
    util::{github_latest, github_releases},
    Plugin, Target,
};
use anyhow::{bail, Result};
use std::collections::BTreeMap;

pub struct BunPlugin;

impl Plugin for BunPlugin {
    fn name(&self) -> &str {
        "bun"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        Ok(github_releases("oven-sh", "bun")?
            .into_iter()
            .filter_map(|r| r.tag_name.strip_prefix("bun-v").map(str::to_owned))
            .collect())
    }
    fn latest_stable(&self) -> Result<String> {
        let tag = github_latest("oven-sh", "bun")?.tag_name;
        match tag.strip_prefix("bun-v") {
            Some(version) => Ok(version.into()),
            None => bail!("无法解析 bun 版本: {tag}"),
        }
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        let asset = match (t.os.as_str(), t.arch.as_str()) {
            ("windows", "amd64") => "windows-x64",
            ("linux", "amd64") => "linux-x64",
            ("linux", "arm64") => "linux-aarch64",
            ("darwin", "amd64") => "darwin-x64",
            ("darwin", "arm64") => "darwin-aarch64",
            _ => bail!("bun 不支持的平台: {}/{}", t.os, t.arch),
        };
        Ok(format!(
            "https://github.com/oven-sh/bun/releases/download/bun-v{v}/bun-{asset}.zip"
        ))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![root.into()]
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

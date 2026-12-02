//! Port of `internal/plugin/deno.go` (piece 3).

use crate::{
    util::{github_latest, github_releases},
    Plugin, Target,
};
use anyhow::{bail, Result};
use std::collections::BTreeMap;

pub struct DenoPlugin;

impl Plugin for DenoPlugin {
    fn name(&self) -> &str {
        "deno"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        Ok(github_releases("denoland", "deno")?
            .into_iter()
            .filter_map(|r| {
                r.tag_name
                    .strip_prefix('v')
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
            })
            .collect())
    }
    fn latest_stable(&self) -> Result<String> {
        let tag = github_latest("denoland", "deno")?.tag_name;
        match tag.strip_prefix('v').filter(|v| !v.is_empty()) {
            Some(version) => Ok(version.into()),
            None => bail!("无法解析 deno 版本: {tag}"),
        }
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        let asset = match (t.os.as_str(), t.arch.as_str()) {
            ("windows", "amd64") => "x86_64-pc-windows-msvc",
            ("linux", "amd64") => "x86_64-unknown-linux-gnu",
            ("linux", "arm64") => "aarch64-unknown-linux-gnu",
            ("darwin", "amd64") => "x86_64-apple-darwin",
            ("darwin", "arm64") => "aarch64-apple-darwin",
            _ => bail!("deno 不支持的平台: {}/{}", t.os, t.arch),
        };
        Ok(format!(
            "https://github.com/denoland/deno/releases/download/v{v}/deno-{asset}.zip"
        ))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![root.into()]
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

//! Port of `internal/plugin/node.go` (piece 3).

use crate::{
    checksum::{checksum_line, fetch_official},
    util::{ext_for, fetch_json, joined},
    Checksummer, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

pub struct NodePlugin;

impl Plugin for NodePlugin {
    fn name(&self) -> &str {
        "node"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Release {
            version: String,
        }
        let releases: Vec<Release> = fetch_json("https://nodejs.org/dist/index.json")?;
        Ok(releases
            .into_iter()
            .map(|r| r.version.strip_prefix('v').unwrap_or(&r.version).into())
            .collect())
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("未找到 node 版本"))
    }
    fn download_url(&self, v: &str, t: &Target) -> Result<String> {
        let os = match t.os.as_str() {
            "windows" => "win",
            "linux" | "darwin" => &t.os,
            _ => bail!("node 不支持的系统: {}", t.os),
        };
        let arch = match t.arch.as_str() {
            "amd64" => "x64",
            "arm64" => "arm64",
            "386" => "x86",
            _ => bail!("node 不支持的架构: {}", t.arch),
        };
        Ok(format!(
            "https://nodejs.org/dist/v{v}/node-v{v}-{os}-{arch}{}",
            ext_for(&t.os)
        ))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        if cfg!(windows) {
            vec![root.into()]
        } else {
            vec![joined(root, &["bin"])]
        }
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn as_checksummer(&self) -> Option<&dyn Checksummer> {
        Some(self)
    }
}

impl Checksummer for NodePlugin {
    fn checksum(&self, v: &str, t: &Target) -> Result<String> {
        let raw = self.download_url(v, t)?;
        let file = raw.rsplit('/').next().unwrap_or_default();
        let data = fetch_official(&format!("https://nodejs.org/dist/v{v}/SHASUMS256.txt"))?;
        checksum_line(&String::from_utf8_lossy(&data), file)
    }
}

//! Port of `internal/plugin/zig.go` (piece 3).

use crate::{
    util::{compare_ver, fetch_json},
    ArtifactProvider, Plugin, Target,
};
use anyhow::{anyhow, bail, Result};
use serde_json::Value;
use std::collections::BTreeMap;

pub struct ZigPlugin;
pub(crate) const ZIG_INDEX: &str = "https://ziglang.org/download/index.json";

impl Plugin for ZigPlugin {
    fn name(&self) -> &str {
        "zig"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        let index: BTreeMap<String, Value> = fetch_json(ZIG_INDEX)?;
        let mut versions: Vec<_> = index.into_keys().filter(|key| key != "master").collect();
        versions.sort_by(|a, b| compare_ver(b, a));
        Ok(versions)
    }
    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("未找到 zig 版本"))
    }
    fn download_url(&self, version: &str, t: &Target) -> Result<String> {
        let arch = match t.arch.as_str() {
            "amd64" => "x86_64",
            "arm64" => "aarch64",
            "386" => "x86",
            _ => bail!("zig 不支持的架构: {}", t.arch),
        };
        let os = match t.os.as_str() {
            "windows" | "linux" => &t.os,
            "darwin" => "macos",
            _ => bail!("zig 不支持的系统: {}", t.os),
        };
        let key = format!("{arch}-{os}");
        let index: Value = fetch_json(ZIG_INDEX)?;
        let ver = index
            .get(version)
            .ok_or_else(|| anyhow!("zig 无此版本: {version}"))?;
        let entry = ver
            .get(&key)
            .ok_or_else(|| anyhow!("zig {version} 无 {key} 构建"))?;
        entry
            .get("tarball")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| anyhow!("zig {version}/{key} 缺少下载地址"))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![root.into()]
    }
    fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

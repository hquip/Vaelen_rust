//! Port of `internal/plugin/golang.go` (piece 3).

use crate::{
    checksum::fetch_json_official,
    util::{ext_for, fetch_json, joined},
    Checksummer, Plugin, Target,
};
use anyhow::{anyhow, Result};
use serde::Deserialize;
use std::collections::BTreeMap;

pub struct GolangPlugin;

#[derive(Default, Deserialize)]
#[serde(default)]
struct GoRelease {
    version: String,
    stable: bool,
    files: Vec<GoFile>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct GoFile {
    filename: String,
    sha256: String,
}

fn archive(v: &str, t: &Target) -> String {
    format!("go{v}.{}-{}{}", t.os, t.arch, ext_for(&t.os))
}

impl Plugin for GolangPlugin {
    fn name(&self) -> &str {
        "go"
    }
    fn list_all(&self) -> Result<Vec<String>> {
        let releases: Vec<GoRelease> = fetch_json("https://go.dev/dl/?mode=json&include=all")?;
        Ok(releases
            .into_iter()
            .map(|r| r.version.strip_prefix("go").unwrap_or(&r.version).into())
            .collect())
    }
    fn latest_stable(&self) -> Result<String> {
        let releases: Vec<GoRelease> = fetch_json("https://go.dev/dl/?mode=json")?;
        releases
            .into_iter()
            .find(|r| r.stable)
            .map(|r| r.version.strip_prefix("go").unwrap_or(&r.version).into())
            .ok_or_else(|| anyhow!("未找到 go 稳定版本"))
    }
    fn download_url(&self, version: &str, t: &Target) -> Result<String> {
        Ok(format!("https://go.dev/dl/{}", archive(version, t)))
    }
    fn bin_paths(&self, root: &str) -> Vec<String> {
        vec![joined(root, &["bin"])]
    }
    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("GOROOT".into(), root.into())])
    }
    fn as_checksummer(&self) -> Option<&dyn Checksummer> {
        Some(self)
    }
}

impl Checksummer for GolangPlugin {
    fn checksum(&self, v: &str, t: &Target) -> Result<String> {
        let releases: Vec<GoRelease> =
            fetch_json_official("https://go.dev/dl/?mode=json&include=all")?;
        let wanted = archive(v, t);
        Ok(releases
            .into_iter()
            .flat_map(|r| r.files)
            .find(|f| f.filename == wanted)
            .map(|f| f.sha256)
            .unwrap_or_default())
    }
}

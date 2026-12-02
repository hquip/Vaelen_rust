//! Port of `internal/plugin/zig_artifact.go` (piece 3).

use crate::{
    util::fetch_json_with_timeout,
    zig::{ZigPlugin, ZIG_INDEX},
    Artifact, ArtifactProvider, Target,
};
use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;

impl ArtifactProvider for ZigPlugin {
    fn artifact(&self, version: &str, target: &Target) -> Result<Artifact> {
        #[derive(Deserialize)]
        struct Package {
            tarball: String,
            shasum: String,
            size: Value,
        }
        let index: Value = fetch_json_with_timeout(ZIG_INDEX, Duration::from_secs(30))?;
        let release = index
            .get(version)
            .filter(|v| v.is_object())
            .ok_or_else(|| anyhow!("Zig version not available: unexpected end of JSON input"))?;
        let (arch, platform) = match (target.arch.as_str(), target.os.as_str()) {
            (arch @ ("amd64" | "arm64"), platform @ ("windows" | "linux" | "darwin")) => (
                if arch == "amd64" { "x86_64" } else { "aarch64" },
                if platform == "darwin" {
                    "macos"
                } else {
                    platform
                },
            ),
            _ => bail!("unsupported Zig platform"),
        };
        let package = release.get(format!("{arch}-{platform}")).ok_or_else(|| {
            anyhow!("Zig package missing for platform: unexpected end of JSON input")
        })?;
        let package: Package = serde_json::from_value(package.clone())
            .map_err(|err| anyhow!("Zig package missing for platform: {err}"))?;
        let size = match package.size.as_i64() {
            Some(size) => size,
            None => package.size.as_str().unwrap_or_default().parse()?,
        };
        Ok(Artifact {
            url: package.tarball,
            sha256: package.shasum,
            size,
            version: version.into(),
            ..Artifact::default()
        })
    }
}

//! Port of `internal/plugin/plugin.go` (piece 3). Cross-crate contract: extend, don't break.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Contract every language plugin implements. Optional capabilities are separate
/// traits exposed through the `as_*` accessors (Go uses interface type assertions).
pub trait Plugin: Send + Sync {
    /// Tool name such as `go` or `node`.
    fn name(&self) -> &str;
    /// All installable versions without prefixes, newest first.
    fn list_all(&self) -> anyhow::Result<Vec<String>>;
    fn latest_stable(&self) -> anyhow::Result<String>;
    fn download_url(&self, version: &str, target: &Target) -> anyhow::Result<String>;
    /// Absolute directories under `install_dir` to put on PATH.
    fn bin_paths(&self, install_dir: &str) -> Vec<String>;
    /// Extra environment variables such as GOROOT.
    fn exec_env(&self, install_dir: &str) -> BTreeMap<String, String>;

    fn manifest(&self) -> Option<&crate::manifest::Manifest> {
        None
    }

    #[doc(hidden)]
    fn manifest_definition(&self) -> Option<&str> {
        None
    }

    fn as_checksummer(&self) -> Option<&dyn Checksummer> {
        None
    }
    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        None
    }
    fn as_install_preparer(&self) -> Option<&dyn InstallPreparer> {
        None
    }
}

/// SHA-256 of the download; an empty string means no digest is published.
pub trait Checksummer {
    fn checksum(&self, version: &str, target: &Target) -> anyhow::Result<String>;
}

/// Pins URL, size and publisher digest in one metadata response.
pub trait ArtifactProvider {
    fn artifact(&self, version: &str, target: &Target) -> anyhow::Result<Artifact>;
}

/// Adapts a publisher's archive layout without executing it. The returned
/// directory must stay inside `extracted_dir`.
pub trait InstallPreparer {
    fn prepare_install(
        &self,
        extracted_dir: &str,
        version: &str,
        target: &Target,
    ) -> anyhow::Result<String>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha512: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub size: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub format: String,
}

fn is_zero(v: &i64) -> bool {
    *v == 0
}

/// Target platform, named like Go's GOOS/GOARCH (`windows|linux|darwin`, `amd64|arm64|386`)
/// so manifests, lock files and download templates stay compatible.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Target {
    pub os: String,
    pub arch: String,
}

impl Target {
    pub fn new(os: &str, arch: &str) -> Self {
        Self {
            os: os.into(),
            arch: arch.into(),
        }
    }

    pub fn current() -> Self {
        Self::new(go_os(), go_arch())
    }
}

/// Go name of the running OS.
pub fn go_os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    }
}

/// Go name of the running architecture.
pub fn go_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_target_uses_go_names() {
        let t = Target::current();
        assert!(
            ["windows", "linux", "darwin", "freebsd"].contains(&t.os.as_str()),
            "{}",
            t.os
        );
        assert!(!t.arch.is_empty() && t.arch != "x86_64" && t.arch != "aarch64");
    }

    #[test]
    fn artifact_json_matches_go_field_names() {
        let a = Artifact {
            url: "u".into(),
            sha256: "s".into(),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            r#"{"url":"u","sha256":"s"}"#
        );
    }
}

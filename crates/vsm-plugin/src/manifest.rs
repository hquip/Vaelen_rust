//! Port of `internal/plugin/manifest.go` (piece 3). `Manifest` is a cross-crate contract.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Built-in manifests, embedded like Go's `//go:embed manifests/*.json`.
pub const BUILTIN_MANIFESTS: &[(&str, &str)] = &[
    (
        "added-languages.json",
        include_str!("../manifests/added-languages.json"),
    ),
    (
        "databases.json",
        include_str!("../manifests/databases.json"),
    ),
    (
        "extended-languages.json",
        include_str!("../manifests/extended-languages.json"),
    ),
    (
        "extra-languages.json",
        include_str!("../manifests/extra-languages.json"),
    ),
    (
        "final-languages.json",
        include_str!("../manifests/final-languages.json"),
    ),
    (
        "languages.json",
        include_str!("../manifests/languages.json"),
    ),
    (
        "more-languages.json",
        include_str!("../manifests/more-languages.json"),
    ),
    (
        "toolchains.json",
        include_str!("../manifests/toolchains.json"),
    ),
];

/// Declarative tool definition (built-in or `~/.vsm/plugins/*.json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_flag: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_pattern: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_metadata: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub version_manual: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub service: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detect_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    #[serde(default, rename = "match", skip_serializing_if = "String::is_empty")]
    pub match_: String,
    pub name: String,
    #[serde(default)]
    pub source: ManifestSource,
    /// URL template with `{version}` `{os}` `{arch}` `{asset}` placeholders.
    #[serde(default)]
    pub url: String,
    /// `"os/arch"` -> asset name template.
    #[serde(default)]
    pub assets: BTreeMap<String, String>,
    /// Bin subdirectory relative to the install dir, `/`-separated; empty = root.
    #[serde(default)]
    pub bin: String,
    /// Environment variables; values may use `{dir}` for the install dir.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// `version/os/arch` -> publisher SHA-256.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checksums: BTreeMap<String, String>,
}

/// How available versions are listed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestSource {
    /// `github-releases | github-tags | github-auto | local | ...`
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default, rename = "stripPrefix")]
    pub strip_prefix: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_manifests_parse() {
        let mut n = 0;
        for (file, data) in BUILTIN_MANIFESTS {
            let list: Vec<Manifest> =
                serde_json::from_str(data).unwrap_or_else(|e| panic!("{file}: {e}"));
            n += list.len();
        }
        assert!(n >= 130, "only {n} built-in manifests");
    }
}

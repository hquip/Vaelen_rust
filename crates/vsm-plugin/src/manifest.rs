//! Port of `internal/plugin/manifest.go` (piece 3). `Manifest` is a cross-crate contract.

use anyhow::{anyhow, bail, Context, Result};
use regex::{Regex, RegexSet};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Read},
    path::Path,
    sync::{Arc, LazyLock},
};

use crate::{
    checksum::checksum_for,
    github_backend::github_artifact,
    maven::{maven_bin_paths, maven_root},
    registry::{active_registry, PluginMap},
    sdk_metadata::{eiffel_bin_paths, eiffel_platform},
    util::{compare_ver, github_releases, github_tags, joined, vsm_home},
    Artifact, ArtifactProvider, Plugin, Target,
};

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
#[serde(default)]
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
    #[serde(deserialize_with = "null_as_default")]
    pub source: ManifestSource,
    /// URL template with `{version}` `{os}` `{arch}` `{asset}` placeholders.
    #[serde(default)]
    pub url: String,
    /// `"os/arch"` -> asset name template.
    #[serde(deserialize_with = "null_as_default")]
    pub assets: BTreeMap<String, String>,
    /// Bin subdirectory relative to the install dir, `/`-separated; empty = root.
    #[serde(default)]
    pub bin: String,
    /// Environment variables; values may use `{dir}` for the install dir.
    #[serde(deserialize_with = "null_as_default")]
    pub env: BTreeMap<String, String>,
    /// `version/os/arch` -> publisher SHA-256.
    #[serde(
        default,
        deserialize_with = "null_as_default",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub checksums: BTreeMap<String, String>,
}

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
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

pub(crate) struct ManifestPlugin {
    pub manifest: Manifest,
    pub definition: String,
}

impl Plugin for ManifestPlugin {
    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn manifest(&self) -> Option<&Manifest> {
        Some(&self.manifest)
    }

    fn manifest_definition(&self) -> Option<&str> {
        Some(&self.definition)
    }

    fn list_all(&self) -> Result<Vec<String>> {
        let m = &self.manifest;
        let (owner, repo) = m
            .source
            .repo
            .split_once('/')
            .unwrap_or((&m.source.repo, ""));
        let release_tags = || -> Result<Vec<String>> {
            Ok(github_releases(owner, repo)?
                .into_iter()
                .filter(|r| !r.prerelease)
                .map(|r| r.tag_name)
                .collect())
        };
        let tags = match m.source.kind.as_str() {
            "local" => bail!("{} 仅纳管本机工具链：{}", m.name, m.notes),
            "github-auto" => {
                let mut versions = release_tags()?;
                versions.sort_by(|a, b| {
                    compare_ver(
                        b.strip_prefix('v').unwrap_or(b),
                        a.strip_prefix('v').unwrap_or(a),
                    )
                });
                return Ok(versions);
            }
            "github-releases" => release_tags()?,
            "github-tags" => github_tags(owner, repo)?,
            kind => bail!("{}: 不支持的版本源类型 {kind:?}", m.name),
        };
        Ok(tags_to_versions(&tags, &m.source.strip_prefix))
    }

    fn latest_stable(&self) -> Result<String> {
        self.list_all()?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("{}: 无可用版本", self.name()))
    }

    fn download_url(&self, version: &str, target: &Target) -> Result<String> {
        let m = &self.manifest;
        if m.source.kind == "local" {
            bail!(
                "{} 请先通过发行方安装，再使用 vsm adopt --path 纳管；{}",
                m.name,
                m.notes
            );
        }
        if m.source.kind == "github-auto" {
            return Ok(github_artifact(m, version, target)?.url);
        }
        if m.assets.is_empty() {
            bail!("{}: 暂未配置下载源（可被识别/切换；如需安装，请在 manifest 的 assets 中补充下载模板）", m.name);
        }
        let key = format!("{}/{}", target.os, target.arch);
        let asset = m
            .assets
            .get(&key)
            .ok_or_else(|| anyhow!("{}: 不支持的平台 {key}", m.name))?;
        Ok(expand_vars(&m.url, version, target)
            .replace("{asset}", &expand_vars(asset, version, target)))
    }

    fn bin_paths(&self, root: &str) -> Vec<String> {
        match self.name() {
            "pharo" | "squeak" => vec![
                joined(root, &["bin"]),
                root.into(),
                joined(root, &["Contents", "MacOS"]),
                joined(root, &["Pharo.app", "Contents", "MacOS"]),
                joined(root, &["Squeak.app", "Contents", "MacOS"]),
            ],
            "eiffel" => {
                let mut paths = eiffel_bin_paths(root, &Target::current());
                paths.extend([joined(root, &["bin"]), root.into()]);
                paths
            }
            "maven" => maven_bin_paths(root),
            _ if self.manifest.bin.is_empty() => vec![root.into()],
            _ => vec![
                joined(root, &self.manifest.bin.split('/').collect::<Vec<_>>()),
                root.into(),
            ],
        }
    }

    fn exec_env(&self, root: &str) -> BTreeMap<String, String> {
        let pair = |key: &str, value: &str| (key.into(), value.into());
        match self.name() {
            "eiffel" => BTreeMap::from([
                pair("ISE_EIFFEL", root),
                pair("ISE_PLATFORM", eiffel_platform(&Target::current())),
            ]),
            "maven" => {
                let base = maven_root(root);
                BTreeMap::from([pair("MAVEN_HOME", &base), pair("M2_HOME", &base)])
            }
            _ => self
                .manifest
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.replace("{dir}", root)))
                .collect(),
        }
    }

    fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
        Some(self)
    }
}

impl ArtifactProvider for ManifestPlugin {
    fn artifact(&self, version: &str, target: &Target) -> Result<Artifact> {
        if self.manifest.source.kind == "github-auto" {
            return github_artifact(&self.manifest, version, target);
        }
        let url = self.download_url(version, target)?;
        let sha256 = checksum_for(self, version, target, &url)?;
        Ok(Artifact {
            url,
            sha256,
            ..Artifact::default()
        })
    }
}

fn expand_vars(value: &str, version: &str, target: &Target) -> String {
    static VARS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\{(?:version|os|arch)\}").unwrap());
    VARS.replace_all(value, |capture: &regex::Captures<'_>| match &capture[0] {
        "{version}" => version,
        "{os}" => &target.os,
        _ => &target.arch,
    })
    .into_owned()
}

pub(crate) fn tags_to_versions(tags: &[String], prefix: &str) -> Vec<String> {
    let mut out: Vec<_> = tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(prefix))
        .filter(|v| v.as_bytes().first().is_some_and(u8::is_ascii_digit))
        .map(str::to_owned)
        .collect();
    out.sort_by(|a, b| compare_ver(b, a));
    out
}

fn manifest_definition(m: &Manifest, assets_null: bool, env_null: bool) -> Result<String> {
    fn as_json<T: Serialize>(item: &T) -> Result<String> {
        Ok(serde_json::to_string(item)?)
    }
    // Preserve Go's field order, nil maps and HTML escaping for existing lockfile hashes.
    let mut fields = Vec::new();
    macro_rules! field {
        ($key:literal, $value:expr) => {
            fields.push(concat!("\"", $key, "\":").to_owned() + &as_json($value)?);
        };
    }
    if !m.display_name.is_empty() {
        field!("display_name", &m.display_name);
    }
    if !m.languages.is_empty() {
        field!("languages", &m.languages);
    }
    if !m.notes.is_empty() {
        field!("notes", &m.notes);
    }
    if !m.platforms.is_empty() {
        field!("platforms", &m.platforms);
    }
    if !m.version_flag.is_empty() {
        field!("version_flag", &m.version_flag);
    }
    if !m.version_pattern.is_empty() {
        field!("version_pattern", &m.version_pattern);
    }
    if !m.version_metadata.is_empty() {
        field!("version_metadata", &m.version_metadata);
    }
    if m.version_manual {
        field!("version_manual", &true);
    }
    if m.service {
        field!("service", &true);
    }
    if !m.detect_commands.is_empty() {
        field!("detect_commands", &m.detect_commands);
    }
    if !m.commands.is_empty() {
        field!("commands", &m.commands);
    }
    if !m.match_.is_empty() {
        field!("match", &m.match_);
    }
    field!("name", &m.name);
    field!("source", &m.source);
    field!("url", &m.url);
    field!("assets", &(!assets_null).then_some(&m.assets));
    field!("bin", &m.bin);
    field!("env", &(!env_null).then_some(&m.env));
    if !m.checksums.is_empty() {
        field!("checksums", &m.checksums);
    }
    Ok(format!("{{{}}}", fields.join(","))
        .replace('<', r"\u003c")
        .replace('>', r"\u003e")
        .replace('&', r"\u0026")
        .replace('\u{2028}', r"\u2028")
        .replace('\u{2029}', r"\u2029"))
}

pub(crate) fn parse_manifest_data(data: &[u8]) -> Result<Vec<ManifestPlugin>> {
    let data = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
    let value: Value = serde_json::from_slice(data)?;
    let values = match value {
        Value::Array(items) => items,
        value => vec![value],
    };
    values
        .into_iter()
        .map(|value| {
            let null = |name| value.get(name).is_none_or(Value::is_null);
            let (assets_null, env_null) = (null("assets"), null("env"));
            let manifest = serde_json::from_value(value)?;
            validate_manifest(&manifest)?;
            let definition = manifest_definition(&manifest, assets_null, env_null)?;
            Ok(ManifestPlugin {
                manifest,
                definition,
            })
        })
        .collect()
}

pub fn reload_external_tools() -> Result<()> {
    active_registry().reload(vsm_home().as_deref())
}

pub(crate) fn load_external_tools(home: Option<&Path>) -> Result<PluginMap> {
    let mut next = PluginMap::new();
    let Some(home) = home else {
        return Ok(next);
    };
    let entries = match fs::read_dir(home.join("plugins")) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(next),
        Err(err) => return Err(err.into()),
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        if !entry.file_type()?.is_dir() && entry.file_name().to_string_lossy().ends_with(".json") {
            files.push(entry.path());
        }
    }
    files.sort();
    for file in files {
        let mut data = Vec::new();
        fs::File::open(&file)
            .and_then(|f| f.take((1 << 20) + 1).read_to_end(&mut data))
            .with_context(|| format!("read plugin {}", file.display()))?;
        if data.len() > 1 << 20 {
            bail!("plugin {} exceeds 1 MiB", file.display());
        }
        for plugin in
            parse_manifest_data(&data).with_context(|| format!("plugin {}", file.display()))?
        {
            let name = plugin.name().to_owned();
            if next.insert(name.clone(), Arc::new(plugin)).is_some() {
                bail!("duplicate external plugin {name}");
            }
        }
    }
    Ok(next)
}

pub(crate) fn validate_manifest(m: &Manifest) -> Result<()> {
    static RULES: LazyLock<RegexSet> = LazyLock::new(|| {
        RegexSet::new([
            r"^[-/][A-Za-z0-9?=-]+$",
            r"^[A-Za-z0-9][A-Za-z0-9._+-]*$",
            r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$",
            r"^[a-z][a-z0-9_+-]*$",
            r"^[A-Za-z_][A-Za-z0-9_]*$",
        ])
        .unwrap()
    });
    let bad = |s: &str| s.contains(['\0', '\r', '\n']);
    if m.version_manual
        && (m.source.kind != "local"
            || !m.version_metadata.is_empty()
            || !m.version_flag.is_empty()
            || !m.version_pattern.is_empty())
    {
        bail!("manual version tools must use local source without an automatic probe");
    }
    if !matches!(m.version_metadata.as_str(), "" | "matlab" | "netlogo") {
        bail!("unsupported version metadata format");
    }
    if m.languages.len() > 64 || m.notes.len() > 4096 || m.display_name.len() > 200 {
        bail!("tool description exceeds limit");
    }
    if bad(&m.display_name) || bad(&m.notes) {
        bail!("invalid tool description");
    }
    if m.languages
        .iter()
        .any(|label| label.len() > 120 || bad(label))
    {
        bail!("invalid language label");
    }
    if !m.version_flag.is_empty() && !RULES.matches(&m.version_flag).matched(0) {
        bail!("invalid read-only version flag");
    }
    if !m.version_pattern.is_empty()
        && (m.version_pattern.len() > 1024
            || !Regex::new(&m.version_pattern).is_ok_and(|r| r.captures_len() == 2))
    {
        bail!("version pattern needs one capture group");
    }
    if m.platforms
        .iter()
        .any(|p| !matches!(p.as_str(), "windows" | "linux" | "darwin"))
    {
        bail!("invalid tool platform");
    }
    if m.commands.len() > 16
        || m.detect_commands.len() > 16
        || m.match_.len() > 256
        || bad(&m.match_)
    {
        bail!("invalid manifest command/match");
    }
    if m.commands
        .iter()
        .chain(&m.detect_commands)
        .any(|c| !RULES.matches(c).matched(1))
    {
        bail!("unsafe command name");
    }
    if m.source.kind == "github-auto" && !RULES.matches(&m.source.repo).matched(2) {
        bail!("invalid GitHub repository");
    }
    if !RULES.matches(&m.name).matched(3) {
        bail!("invalid manifest name {:?}", m.name);
    }
    if !m.bin.is_empty() && (!is_local_bin(&m.bin) || bad(&m.bin) || m.bin.contains(['\\', ':'])) {
        bail!("{}: bin escapes installation", m.name);
    }
    for (key, value) in &m.env {
        let upper = key.to_ascii_uppercase();
        if !RULES.matches(key).matched(4)
            || matches!(upper.as_str(), "PATH" | "VSM_PATH_BASE")
            || upper.starts_with("_VSM_")
            || bad(value)
        {
            bail!("{}: unsafe environment variable {key:?}", m.name);
        }
    }
    Ok(())
}

pub(crate) fn is_local_bin(bin: &str) -> bool {
    if bin.starts_with('/') {
        return false;
    }
    let mut depth = 0;
    for part in bin.split('/') {
        match part {
            "" | "." => {}
            ".." if depth == 0 => return false,
            ".." => depth -= 1,
            _ => {
                #[cfg(windows)]
                {
                    let base = part
                        .split(['.', ':'])
                        .next()
                        .unwrap_or_default()
                        .trim_end_matches(' ')
                        .to_ascii_uppercase();
                    if matches!(
                        base.as_str(),
                        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                    ) || ["COM", "LPT"].iter().any(|prefix| {
                        base.strip_prefix(prefix).is_some_and(|suffix| {
                            matches!(
                                suffix,
                                "1" | "2"
                                    | "3"
                                    | "4"
                                    | "5"
                                    | "6"
                                    | "7"
                                    | "8"
                                    | "9"
                                    | "¹"
                                    | "²"
                                    | "³"
                            )
                        })
                    }) {
                        return false;
                    }
                }
                depth += 1;
            }
        }
    }
    true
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

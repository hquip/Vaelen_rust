//! Port of `internal/core/lockfile.go` (piece 5). Lock types are cross-crate contracts.

use anyhow::{anyhow, bail, Result};
use cap_std::fs::OpenOptions;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use vsm_config::root_write::write_root_atomic;
use vsm_config::workspace::{decode_strict, read_bounded};
use vsm_plugin::checksum::checksum_for;
use vsm_plugin::github_backend::definition_id;
use vsm_plugin::registry::{get as plugin_get, names as plugin_names};
use vsm_plugin::{Artifact, Plugin, Target};

use crate::installer::ProgressFn;
use crate::resolution_scan::{find_project_bounded, ResolutionScan};
use crate::resolver::{best_match, find_tool_version_bounded};
use crate::safety::{absolute_path, not_found, open_root, validate_install};

pub const LOCK_NAME: &str = "vsm.lock";
pub const ARTIFACT_RECEIPT_NAME: &str = ".vsm-artifact.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedTool {
    pub definition: String,
    pub requested: String,
    pub version: String,
    /// `"os/arch"` -> pinned artifact.
    pub platforms: BTreeMap<String, Artifact>,
}

/// Contents of `vsm.lock`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainLock {
    #[serde(rename = "schema_version")]
    pub schema: i32,
    pub tools: BTreeMap<String, LockedTool>,
}

pub fn workspace_root(dir: impl AsRef<Path>) -> Result<PathBuf> {
    let dir = dir.as_ref();
    let boundary = env::var("VSM_PROJECT_BOUNDARY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    workspace_root_bounded(dir, boundary.as_deref())
}

pub(crate) fn workspace_root_bounded(dir: &Path, boundary: Option<&Path>) -> Result<PathBuf> {
    let scan = ResolutionScan::new(dir, boundary.map(Path::to_path_buf));
    if let Some((ws_file, _)) = scan.find_workspace()? {
        if let Some(parent) = ws_file.parent() {
            return Ok(parent.to_path_buf());
        }
    }
    if let Some(project) = find_project_bounded(dir, boundary)? {
        return Ok(PathBuf::from(project.root));
    }
    Ok(absolute_path(dir)?)
}

pub fn project_requirements(dir: impl AsRef<Path>) -> Result<BTreeMap<String, String>> {
    let boundary = env::var("VSM_PROJECT_BOUNDARY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    project_requirements_bounded(dir.as_ref(), boundary.as_deref())
}

pub(crate) fn project_requirements_bounded(
    dir: &Path,
    boundary: Option<&Path>,
) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for tool in plugin_names() {
        if let Some((spec, _src)) = find_tool_version_bounded(&tool, dir, boundary)? {
            out.insert(tool, spec);
        }
    }
    Ok(out)
}

pub fn parse_target(value: &str) -> Result<Target> {
    let parts: Vec<&str> = value.split('/').collect();
    if parts.len() != 2 {
        bail!("platform requires os/arch");
    }
    if !matches!(parts[0], "windows" | "linux" | "darwin") || !matches!(parts[1], "amd64" | "arm64")
    {
        bail!("unsupported platform {value}");
    }
    Ok(Target::new(parts[0], parts[1]))
}

pub(crate) fn valid_artifact(a: &Artifact) -> Result<()> {
    match a.format.as_str() {
        "" | "zip" | "tar.gz" | "tar.xz" | "tgz" | "binary" => {}
        _ => bail!("invalid artifact format"),
    }
    vsm_netcfg::validate_url(&a.url)?;
    if a.sha256.is_empty() && a.sha512.is_empty() {
        bail!("missing locked publisher checksum");
    }
    for (sum, size) in [(&a.sha256, 32usize), (&a.sha512, 64usize)] {
        if sum.is_empty() {
            continue;
        }
        let decoded = hex::decode(sum);
        if decoded.map_or(true, |d| d.len() != size) {
            bail!("invalid locked publisher checksum");
        }
    }
    if a.size < 0 || a.size > (8 << 30) {
        bail!("invalid locked artifact size");
    }
    Ok(())
}

pub fn load_lock(dir: impl AsRef<Path>) -> Result<ToolchainLock> {
    load_lock_from_root(&workspace_root(dir)?)
}

pub(crate) fn load_lock_from_root(root: &Path) -> Result<ToolchainLock> {
    let lock = read_lock_from_root(root)?;
    for tool in lock.tools.keys() {
        if plugin_get(tool).is_none() {
            bail!("locked tool {tool} is not registered");
        }
    }
    Ok(lock)
}

/// Parsing an old lock does not require removed tool sources to remain
/// registered. Execution still uses `load_lock` and validates every source.
fn read_lock(dir: &Path) -> Result<ToolchainLock> {
    read_lock_from_root(&workspace_root(dir)?)
}

fn read_lock_from_root(root: &Path) -> Result<ToolchainLock> {
    let data = read_bounded(root.join(LOCK_NAME), 4 << 20)?;
    let lock: ToolchainLock = decode_strict(&data)?;
    if lock.schema != 1 || lock.tools.len() > 256 {
        bail!("unsupported or invalid vsm.lock");
    }
    for (tool, entry) in &lock.tools {
        validate_install(tool, &entry.version)?;
        if entry.requested.is_empty() || entry.platforms.is_empty() || entry.platforms.len() > 6 {
            bail!("invalid lock entry {tool}");
        }
        for (target, a) in &entry.platforms {
            parse_target(target)?;
            valid_artifact(a).map_err(|e| anyhow!("{tool}/{target}: {e}"))?;
        }
    }
    Ok(lock)
}

impl ToolchainLock {
    pub fn validate_requirements(&self, dir: impl AsRef<Path>) -> Result<()> {
        let boundary = env::var("VSM_PROJECT_BOUNDARY")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        self.validate_requirements_bounded(dir.as_ref(), boundary.as_deref())
    }

    pub(crate) fn validate_requirements_bounded(
        &self,
        dir: &Path,
        boundary: Option<&Path>,
    ) -> Result<()> {
        let required = project_requirements_bounded(dir, boundary)?;
        let mut locked = BTreeMap::new();
        for (tool, entry) in &self.tools {
            let Some(p) = plugin_get(tool) else {
                bail!("工具 {tool} 的安装定义发生变化；重新生成锁文件");
            };
            if entry.definition != definition_id(p.as_ref()) {
                bail!("工具 {tool} 的安装定义发生变化；重新生成锁文件");
            }
            locked.insert(tool.clone(), entry.requested.clone());
        }
        if required != locked {
            bail!("vsm.lock 与项目要求不一致；运行 vsm lock 更新并检查差异");
        }
        Ok(())
    }
}

pub fn resolve_tool_version(p: &dyn Plugin, spec: &str) -> Result<String> {
    static JAVA_EXACT: OnceLock<Regex> = OnceLock::new();
    static SEMVER_EXACT: OnceLock<Regex> = OnceLock::new();
    let java_re = JAVA_EXACT.get_or_init(|| {
        Regex::new(r"^(?:temurin-|zulu-)[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)*(?:\+[0-9]+)?$").unwrap()
    });
    let semver_re = SEMVER_EXACT.get_or_init(|| {
        Regex::new(r"^v?[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)*(?:[-+][0-9A-Za-z.-]+)?$").unwrap()
    });
    if (p.name() == "java" && java_re.is_match(spec)) || semver_re.is_match(spec) {
        return Ok(spec.to_owned());
    }
    if spec == "latest" || spec.is_empty() {
        return p.latest_stable();
    }
    let versions = p.list_all()?;
    let version = best_match(spec, &versions);
    if version.is_empty() {
        bail!("{}: 没有满足 {spec} 的版本", p.name());
    }
    Ok(version.to_owned())
}

pub fn resolve_artifact(p: &dyn Plugin, version: &str, target: &Target) -> Result<Artifact> {
    if let Some(provider) = p.as_artifact_provider() {
        let a = provider.artifact(version, target)?;
        valid_artifact(&a)?;
        return Ok(a);
    }
    let url = p.download_url(version, target)?;
    let sum = checksum_for(p, version, target, &url)?;
    let a = Artifact {
        url,
        sha256: sum,
        ..Default::default()
    };
    valid_artifact(&a)?;
    Ok(a)
}

pub fn create_lock(
    dir: impl AsRef<Path>,
    targets: &[Target],
    update: bool,
    progress: Option<ProgressFn<'_>>,
) -> Result<ToolchainLock> {
    let dir = dir.as_ref();
    let root = workspace_root(dir)?;
    let required = project_requirements(dir)?;
    if required.is_empty() {
        bail!("项目未声明工具版本");
    }
    let default_targets;
    let targets = if targets.is_empty() {
        default_targets = [Target::current()];
        &default_targets[..]
    } else {
        targets
    };
    let previous = match read_lock(dir) {
        Ok(lock) => Some(lock),
        Err(err) if not_found(&err) => None,
        Err(err) => return Err(err),
    };
    let mut lock = ToolchainLock {
        schema: 1,
        tools: BTreeMap::new(),
    };
    for (tool, spec) in &required {
        let Some(p) = plugin_get(tool) else {
            bail!("工具定义 {tool} 已变更，请重试");
        };
        let def_id = definition_id(p.as_ref());
        let mut entry = LockedTool {
            definition: def_id.clone(),
            requested: spec.clone(),
            version: String::new(),
            platforms: BTreeMap::new(),
        };
        if !update {
            if let Some(old) = previous.as_ref().and_then(|prev| prev.tools.get(tool)) {
                if old.requested == *spec && old.definition == def_id {
                    entry = old.clone();
                }
            }
        }
        if entry.version.is_empty() {
            entry.version = resolve_tool_version(p.as_ref(), spec)?;
        }
        for target in targets {
            let key = format!("{}/{}", target.os, target.arch);
            parse_target(&key)?;
            if !update && entry.platforms.contains_key(&key) {
                continue;
            }
            if let Some(f) = progress {
                f(&format!("锁定 {tool} {} · {key}", entry.version));
            }
            let a = resolve_artifact(p.as_ref(), &entry.version, target)
                .map_err(|e| anyhow!("{tool} {key}: {e}"))?;
            if !a.version.is_empty() {
                validate_install(tool, &a.version)?;
                if entry.platforms.is_empty() {
                    entry.version = a.version.clone();
                } else if a.version != entry.version {
                    bail!("跨平台安装包不是同一具体构建；使用 vsm lock --update 统一更新");
                }
            }
            entry.platforms.insert(key, a);
        }
        lock.tools.insert(tool.clone(), entry);
    }
    let mut data = serde_json::to_vec_pretty(&lock)?;
    data.push(b'\n');
    let guard = open_root(&root)?;
    write_root_atomic(&guard, LOCK_NAME, &data, 0o644)?;
    Ok(lock)
}

pub fn check_installed_artifact(dir: impl AsRef<Path>, want: &Artifact) -> Result<()> {
    let data = read_bounded(dir.as_ref().join(ARTIFACT_RECEIPT_NAME), 16 << 10)
        .map_err(|e| anyhow!("无法确认已安装工具与锁文件匹配，请重新安装该版本: {e}"))?;
    let got: Artifact = decode_strict(&data)?;
    if !got.sha256.eq_ignore_ascii_case(&want.sha256)
        || !got.sha512.eq_ignore_ascii_case(&want.sha512)
        || got.url != want.url
    {
        bail!("已安装工具与锁文件中的构建不一致；请先卸载后按锁文件重装");
    }
    Ok(())
}

pub(crate) fn write_artifact_receipt(dir: &Path, artifact: &Artifact) -> Result<()> {
    if artifact.sha256.is_empty() && artifact.sha512.is_empty() {
        return Ok(());
    }
    let data = serde_json::to_vec(artifact)?;
    let root = open_root(dir)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = root
        .open_with(ARTIFACT_RECEIPT_NAME, &opts)
        .map_err(|e| anyhow!("归档包含保留的工具来源文件: {e}"))?;
    f.write_all(&data)?;
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::{Arc, Mutex};
    use vsm_config::workspace::{Workspace, WORKSPACE_NAME};
    use vsm_plugin::manifest::reload_external_tools;
    use vsm_plugin::{ArtifactProvider, Manifest, ManifestSource};

    static ENV_LOCK: Mutex<()> = Mutex::new(());
    const LOCK_REVIEW_MISSING_TOOL: &str = "lockreview_missing";

    #[test]
    fn go_artifact_receipt_round_trips() {
        let fixture = include_bytes!("../../../tests/fixtures/go-formats/.vsm-artifact.json");
        let artifact: Artifact = decode_strict(fixture).unwrap();
        assert_eq!(artifact.version, "1.2.3");
        assert_eq!(artifact.url, "https://example.com/fixture.zip");
        assert!(artifact.sha256.is_empty());
        assert_eq!(artifact.sha512, "0123456789abcdef".repeat(8));
        assert_eq!(artifact.size, 12345);
        assert_eq!(artifact.format, "zip");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".vsm-artifact.json");
        fs::write(&path, fixture).unwrap();
        check_installed_artifact(dir.path(), &artifact).unwrap();
        fs::remove_file(&path).unwrap();
        write_artifact_receipt(dir.path(), &artifact).unwrap();
        assert_eq!(fs::read(path).unwrap(), fixture);
        check_installed_artifact(dir.path(), &artifact).unwrap();
    }

    struct LockReviewArtifactPlugin {
        name: String,
    }

    impl Plugin for LockReviewArtifactPlugin {
        fn name(&self) -> &str {
            &self.name
        }
        fn list_all(&self) -> Result<Vec<String>> {
            bail!("unexpected version metadata lookup")
        }
        fn latest_stable(&self) -> Result<String> {
            bail!("unexpected version metadata lookup")
        }
        fn download_url(&self, _: &str, _: &Target) -> Result<String> {
            bail!("artifact must be resolved atomically")
        }
        fn bin_paths(&self, dir: &str) -> Vec<String> {
            vec![dir.to_owned()]
        }
        fn exec_env(&self, _: &str) -> BTreeMap<String, String> {
            BTreeMap::new()
        }
        fn as_artifact_provider(&self) -> Option<&dyn ArtifactProvider> {
            Some(self)
        }
    }

    impl ArtifactProvider for LockReviewArtifactPlugin {
        fn artifact(&self, version: &str, _: &Target) -> Result<Artifact> {
            Ok(Artifact {
                url: format!("http://127.0.0.1:1/{}-{version}.zip", self.name),
                sha256: "a".repeat(64),
                format: "zip".into(),
                ..Default::default()
            })
        }
    }

    fn lock_review_registered_tool(vsm_home: &Path, name: &str) -> Arc<dyn Plugin> {
        let mut assets = BTreeMap::new();
        assets.insert("linux/amd64".into(), "unused".into());
        let mut checksums = BTreeMap::new();
        checksums.insert("1.0.0/linux/amd64".into(), "a".repeat(64));
        let m = Manifest {
            name: name.into(),
            source: ManifestSource {
                kind: "github-releases".into(),
                repo: "unused/metadata".into(),
                ..Default::default()
            },
            url: format!("http://127.0.0.1:1/{name}-{{version}}.zip"),
            assets,
            checksums,
            ..Default::default()
        };
        let data = serde_json::to_vec(&m).unwrap();
        let dir = vsm_home.join("plugins");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{name}.json")), data).unwrap();
        reload_external_tools().unwrap();
        let p = plugin_get(name).expect("fixture source was not registered");
        assert!(
            p.as_artifact_provider().is_some(),
            "fixture source does not provide pinned artifacts"
        );
        p
    }

    fn lock_review_entry(p: &dyn Plugin) -> LockedTool {
        let a = resolve_artifact(p, "1.0.0", &Target::new("linux", "amd64")).unwrap();
        let mut platforms = BTreeMap::new();
        platforms.insert("linux/amd64".into(), a);
        LockedTool {
            definition: definition_id(p),
            requested: "1.0.0".into(),
            version: "1.0.0".into(),
            platforms,
        }
    }

    fn lock_review_write(root: &Path, lock: &ToolchainLock) -> Vec<u8> {
        let data = serde_json::to_vec(lock).unwrap();
        fs::write(root.join(LOCK_NAME), &data).unwrap();
        data
    }

    #[test]
    fn create_lock_drops_removed_custom_tool() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let old_home = env::var_os("VSM_HOME");
        env::set_var("VSM_HOME", home.path());

        let keep = lock_review_registered_tool(home.path(), "lockreview_keep");
        let registered_removed = lock_review_registered_tool(home.path(), "lockreview_removed");
        let missing: Arc<dyn Plugin> = Arc::new(LockReviewArtifactPlugin {
            name: LOCK_REVIEW_MISSING_TOOL.into(),
        });
        assert!(plugin_get(missing.name()).is_none());

        for removed in [registered_removed, missing] {
            for update in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let mut tools = BTreeMap::new();
                tools.insert(keep.name().into(), "1.0.0".into());
                tools.insert(removed.name().into(), "1.0.0".into());
                let mut workspace = Workspace {
                    schema: 1,
                    tools,
                    ..Default::default()
                };
                let ws_path = root.path().join(WORKSPACE_NAME);
                workspace.save(&ws_path).unwrap();

                let mut keep_entry = lock_review_entry(keep.as_ref());
                let fresh_artifact = keep_entry.platforms["linux/amd64"].clone();
                let mut old_artifact = fresh_artifact.clone();
                old_artifact.url = "http://127.0.0.1:1/previous-pinned-build.zip".into();
                keep_entry
                    .platforms
                    .insert("linux/amd64".into(), old_artifact.clone());

                let mut lock_tools = BTreeMap::new();
                lock_tools.insert(keep.name().into(), keep_entry);
                lock_tools.insert(removed.name().into(), lock_review_entry(removed.as_ref()));
                lock_review_write(
                    root.path(),
                    &ToolchainLock {
                        schema: 1,
                        tools: lock_tools,
                    },
                );

                workspace.tools.remove(removed.name());
                workspace.save(&ws_path).unwrap();

                let lock = create_lock(root.path(), &[Target::new("linux", "amd64")], update, None)
                    .unwrap();
                assert_eq!(lock.tools.len(), 1);
                let entry = lock.tools.get(keep.name()).unwrap();
                let want = if update { fresh_artifact } else { old_artifact };
                assert_eq!(entry.platforms["linux/amd64"], want);

                let persisted = load_lock(root.path()).unwrap();
                assert_eq!(persisted.tools.len(), 1);
                assert!(!persisted.tools.contains_key(removed.name()));
            }
        }

        if let Some(v) = old_home {
            env::set_var("VSM_HOME", v);
        } else {
            env::remove_var("VSM_HOME");
        }
        let _ = reload_external_tools();
    }

    #[test]
    fn load_lock_rejects_removed_tool_source() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tempfile::tempdir().unwrap();
        let p = LockReviewArtifactPlugin {
            name: LOCK_REVIEW_MISSING_TOOL.into(),
        };
        assert!(plugin_get(p.name()).is_none());
        let mut tools = BTreeMap::new();
        tools.insert(p.name().into(), lock_review_entry(&p));
        let before = lock_review_write(root.path(), &ToolchainLock { schema: 1, tools });
        let err = load_lock(root.path()).unwrap_err();
        assert!(
            err.to_string()
                .contains(&format!("{} is not registered", p.name())),
            "unexpected error: {err}"
        );
        assert_eq!(fs::read(root.path().join(LOCK_NAME)).unwrap(), before);
    }

    #[test]
    fn create_lock_rejects_malformed_previous_lock_without_overwrite() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = tempfile::tempdir().unwrap();
        let old_home = env::var_os("VSM_HOME");
        env::set_var("VSM_HOME", home.path());

        let keep = lock_review_registered_tool(home.path(), "lockreview_keep");
        let removed = LockReviewArtifactPlugin {
            name: LOCK_REVIEW_MISSING_TOOL.into(),
        };
        let mut tools = BTreeMap::new();
        tools.insert(removed.name().into(), lock_review_entry(&removed));
        let valid = ToolchainLock { schema: 1, tools };
        let valid_json = serde_json::to_string(&valid).unwrap();
        let platforms_json = serde_json::to_string(&valid.tools[removed.name()].platforms).unwrap();

        let cases = [
            ("invalid-json", valid_json.as_str(), "{"),
            (
                "unknown-field",
                r#""schema_version":1"#,
                r#""schema_version":1,"unexpected":true"#,
            ),
            (
                "duplicate-key",
                r#""schema_version":1"#,
                r#""schema_version":1,"schema_version":1"#,
            ),
            (
                "unsupported-schema",
                r#""schema_version":1"#,
                r#""schema_version":2"#,
            ),
            (
                "null-tools",
                valid_json.as_str(),
                r#"{"schema_version":1,"tools":null}"#,
            ),
            ("invalid-tool", removed.name(), "../removed"),
            (
                "invalid-version",
                r#""version":"1.0.0""#,
                r#""version":"../1.0.0""#,
            ),
            (
                "missing-request",
                r#""requested":"1.0.0""#,
                r#""requested":"""#,
            ),
            (
                "unsupported-platform",
                r#""linux/amd64""#,
                r#""plan9/amd64""#,
            ),
            ("missing-platforms", platforms_json.as_str(), "{}"),
            ("invalid-url", "http://127.0.0.1:1/", "file:///"),
            ("invalid-checksum", &"a".repeat(64), "invalid"),
            (
                "invalid-size",
                r#""format":"zip""#,
                r#""format":"zip","size":-1"#,
            ),
            (
                "unsupported-format",
                r#""format":"zip""#,
                r#""format":"executable-script""#,
            ),
        ];

        for (name, old, replacement) in cases {
            let data = valid_json.replacen(old, replacement, 1);
            assert_ne!(data, valid_json, "fixture {name} did not corrupt lock");
            for update in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let mut ws_tools = BTreeMap::new();
                ws_tools.insert(keep.name().into(), "1.0.0".into());
                let workspace = Workspace {
                    schema: 1,
                    tools: ws_tools,
                    ..Default::default()
                };
                workspace.save(root.path().join(WORKSPACE_NAME)).unwrap();
                let lock_path = root.path().join(LOCK_NAME);
                fs::write(&lock_path, data.as_bytes()).unwrap();

                let load_err = load_lock(root.path()).unwrap_err();
                assert!(
                    !load_err.to_string().contains("is not registered"),
                    "case {name} update={update}: malformed lock was not structurally rejected: {load_err}"
                );
                assert!(
                    create_lock(root.path(), &[Target::new("linux", "amd64")], update, None)
                        .is_err(),
                    "case {name} update={update}: regeneration accepted malformed previous lock"
                );
                assert_eq!(
                    fs::read(&lock_path).unwrap(),
                    data.as_bytes(),
                    "case {name} update={update}: failed regeneration overwrote old lock"
                );
            }
        }

        if let Some(v) = old_home {
            env::set_var("VSM_HOME", v);
        } else {
            env::remove_var("VSM_HOME");
        }
        let _ = reload_external_tools();
    }
}

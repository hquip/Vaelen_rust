//! Port of `internal/core/environment.go` (piece 4). `EnvironmentPlan` is a cross-crate contract.

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
};
use vsm_config::{
    workspace::{decode_strict, read_bounded, valid_user_env, WORKSPACE_NAME},
    Workspace,
};
use vsm_plugin::{
    mirror::npm_registry,
    registry::{get, names},
    Plugin,
};

use crate::{
    env_state::valid_env_key,
    install_root::find_executable,
    resolver::{find_tool_version_checked, Resolution},
    safety::{canonical_path, clean_path, open_root, path_within, same_dir, validate_install},
    Activator, Paths, Project, Resolver,
};

#[derive(Debug, Clone, Default)]
pub struct EnvironmentPlan {
    pub paths: Vec<String>,
    pub variables: BTreeMap<String, String>,
    pub versions: Vec<Resolution>,
    /// Already activated external Python environment, not a VSM install.
    pub python_venv: String,
}

impl EnvironmentPlan {
    pub fn label(&self) -> String {
        self.versions
            .iter()
            .map(|r| format!("{}@{}", r.tool, r.version))
            .collect::<Vec<_>>()
            .join(",")
    }
}

impl Activator {
    pub fn plan_environment(&self, start: impl AsRef<Path>) -> Result<EnvironmentPlan> {
        self.plan(start.as_ref(), false)
    }

    pub fn plan_project_environment(&self, start: impl AsRef<Path>) -> Result<EnvironmentPlan> {
        self.plan(start.as_ref(), true)
    }

    pub fn project_python_venv(&self, start: impl AsRef<Path>) -> Result<Option<String>> {
        let start = start.as_ref();
        let resolver = self.resolver.snapshot(start);
        let project = resolver
            .scan
            .as_ref()
            .expect("snapshot includes a scan")
            .project()?;
        selected_python_venv(&resolver, start, project.as_ref(), true)
    }

    fn plan(&self, start: &Path, prefer_project: bool) -> Result<EnvironmentPlan> {
        let resolver = self.resolver.snapshot(start);
        let scan = resolver.scan.as_ref().expect("snapshot includes a scan");
        let project = scan.project()?;
        let mut plan = EnvironmentPlan::default();
        if let Some(project) = &project {
            if project.mode == "docker" {
                bail!("Docker 项目使用 vsm run 在容器中执行，不能激活宿主机工具链");
            }
            plan.variables = project.variables();
        }
        let pinned = |tool: &str| resolver.pinned.get(tool).is_some_and(|pin| !pin.is_empty());
        if let Some(venv) =
            selected_python_venv(&resolver, start, project.as_ref(), prefer_project)?
        {
            plan.python_venv = venv;
            if let Some(python) = get("python") {
                plan.paths.extend(python.bin_paths(&plan.python_venv));
            }
            plan.paths
                .push(self.paths.shims().to_string_lossy().into_owned());
            plan.variables.insert("PYTHONHOME".into(), String::new());
        }
        let registry = npm_registry();
        if !registry.is_empty() {
            plan.variables
                .insert("npm_config_registry".into(), registry.to_string());
        }
        let mut seen = HashSet::new();
        for tool in names() {
            let tool: &str = tool.as_ref();
            if tool == "python" && !plan.python_venv.is_empty() {
                continue;
            }
            let Some(plugin) = get(tool) else {
                bail!("工具定义 {tool} 已变更，请重试");
            };
            let mut resolution = resolver.resolve(tool, start);
            if prefer_project && !pinned(tool) {
                if let Some((spec, source)) = resolver.project_requirement(tool, start)? {
                    resolution = resolver.match_version(tool, &spec, &source.to_string_lossy());
                }
            }
            if !resolution.error.is_empty() {
                bail!("{tool}: {}", resolution.error);
            }
            if resolution.version.is_empty() {
                if !resolution.spec.is_empty() {
                    bail!(
                        "{tool} requires {} but no installed version matches",
                        resolution.spec
                    );
                }
                continue;
            }
            validate_install(tool, &resolution.version)?;
            let dir = self.paths.install_dir(tool, &resolution.version);
            if tool == "python" {
                plan.paths
                    .push(self.paths.shims().to_string_lossy().into_owned());
            }
            add_plugin_env(&mut plan, &mut seen, &*plugin, tool, &dir)?;
            if let Some(project) = project
                .as_ref()
                .filter(|p| p.mode == "local" && tool == "python")
            {
                if project.check_python_venv(&resolution.version)? {
                    plan.paths.insert(
                        0,
                        project
                            .python_venv_bin(&resolution.version)
                            .to_string_lossy()
                            .into_owned(),
                    );
                    plan.variables.insert(
                        "VIRTUAL_ENV".into(),
                        project
                            .python_venv(&resolution.version)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
            plan.versions.push(resolution);
        }
        let selected = |tool: &str| {
            plan.versions
                .iter()
                .any(|resolution| resolution.tool == tool)
        };
        if selected("maven") && !selected("java") {
            let java = resolver.resolve("java", start);
            if !java.error.is_empty() {
                bail!("Maven 依赖的 Java 版本解析失败: {}", java.error);
            }
            if !java.version.is_empty() {
                let plugin = get("java").context("Maven 需要 Java，但 VSM 未加载 Java 工具定义")?;
                let dir = self.paths.install_dir("java", &java.version);
                let dir = dir.to_string_lossy();
                for bin in plugin.bin_paths(&dir) {
                    push_bin(&mut plan.paths, &mut seen, bin);
                }
                plan.variables.extend(plugin.exec_env(&dir));
                plan.versions.push(java);
            }
        }
        if let Some((file, workspace)) = scan.find_workspace()? {
            plan.variables
                .extend(workspace_environment(&file, &workspace)?);
        }
        Ok(plan)
    }
}

fn push_bin(paths: &mut Vec<String>, seen: &mut HashSet<String>, bin: String) {
    let key = clean_path(Path::new(&bin)).to_string_lossy().into_owned();
    let key = if cfg!(windows) {
        key.to_lowercase()
    } else {
        key
    };
    if seen.insert(key) {
        paths.push(bin);
    }
}

fn add_plugin_env(
    plan: &mut EnvironmentPlan,
    seen: &mut HashSet<String>,
    plugin: &dyn Plugin,
    tool: &str,
    dir: &Path,
) -> Result<()> {
    let install = dir.to_string_lossy();
    for bin in plugin.bin_paths(&install) {
        if !path_within(dir, &bin) || bin.contains(['\0', '\r', '\n']) {
            bail!("plugin bin directory escapes installation: {tool}");
        }
        push_bin(&mut plan.paths, seen, bin);
    }
    for (key, value) in plugin.exec_env(&install) {
        if !valid_env_key(&key) || value.contains(['\0', '\r', '\n']) {
            bail!("unsafe plugin environment key {key:?}");
        }
        if plan.variables.get(&key).is_some_and(|old| old != &value) {
            bail!("conflicting values for environment variable {key}");
        }
        plan.variables.insert(key, value);
    }
    Ok(())
}

pub fn project_requirement(
    tool: &str,
    start: impl AsRef<Path>,
) -> Result<Option<(String, PathBuf)>> {
    find_tool_version_checked(tool, start)
}

fn selected_python_venv(
    resolver: &Resolver,
    start: &Path,
    project: Option<&Project>,
    prefer_project: bool,
) -> Result<Option<String>> {
    if project.is_some_and(|p| p.mode != "versions")
        || resolver
            .pinned
            .get("python")
            .is_some_and(|pin| !pin.is_empty())
        || (prefer_project && resolver.project_requirement("python", start)?.is_some())
    {
        return Ok(None);
    }
    external_python_venv()
}

pub fn external_python_venv() -> Result<Option<String>> {
    let root = env::var("VIRTUAL_ENV").unwrap_or_default();
    let managed = env::var("_VSM_MANAGED_VIRTUAL_ENV").unwrap_or_default();
    if root.is_empty() || (!managed.is_empty() && same_dir(&root, managed)) {
        return Ok(None);
    }
    let path = Path::new(&root);
    if file_exists(path.join(".vsm-python-version")) {
        return Ok(None);
    }
    if !path.is_absolute()
        || root.contains(['\0', '\r', '\n'])
        || !file_exists(path.join("pyvenv.cfg"))
    {
        bail!("当前激活的 Python venv 不完整：{root}；请修复或退出该虚拟环境，已阻止回退到全局 Python");
    }
    if !get("python").is_some_and(|p| {
        let bins = p.bin_paths(&root);
        ["python", "python3"]
            .into_iter()
            .any(|name| find_executable(&bins, name).is_some())
    }) {
        bail!("当前激活的 Python venv 缺少解释器：{root}；请修复或退出该虚拟环境，已阻止回退到全局 Python");
    }
    Ok(Some(root))
}

fn file_exists(path: PathBuf) -> bool {
    fs::metadata(path).is_ok_and(|metadata| !metadata.is_dir())
}

impl Project {
    pub fn variables(&self) -> BTreeMap<String, String> {
        if self.mode != "local" {
            return BTreeMap::new();
        }
        let mut variables = [
            ("VSM_PROJECT_ROOT", self.root.as_str()),
            ("GOTOOLCHAIN", "local"),
            ("PIP_REQUIRE_VIRTUALENV", "true"),
            ("PYTHONNOUSERSITE", "1"),
            ("PYTHONHOME", ""),
            ("PYTHONPATH", ""),
            ("VIRTUAL_ENV", ""),
            ("NODE_PATH", ""),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .collect::<BTreeMap<_, _>>();
        let base = Path::new(&self.root).join(".vsm").join("env");
        for (key, relative) in [
            ("GOPATH", "go"),
            ("GOMODCACHE", "cache/go-mod"),
            ("GOCACHE", "cache/go-build"),
            ("GOBIN", "go/bin"),
            ("npm_config_cache", "cache/npm"),
            ("npm_config_prefix", "node"),
            ("npm_config_userconfig", "npmrc"),
            ("PIP_CACHE_DIR", "cache/pip"),
            ("CARGO_HOME", "cargo"),
            ("GRADLE_USER_HOME", "gradle"),
            ("DOTNET_CLI_HOME", "dotnet-home"),
            ("NUGET_PACKAGES", "cache/nuget"),
            ("PUB_CACHE", "cache/pub"),
            ("JULIA_DEPOT_PATH", "cache/julia"),
            ("SCARB_CACHE", "scarb"),
        ] {
            let path: PathBuf = relative.split('/').collect();
            variables.insert(key.into(), base.join(path).to_string_lossy().into_owned());
        }
        variables
    }

    pub fn python_venv(&self, version: &str) -> PathBuf {
        Path::new(&self.root)
            .join(".vsm")
            .join("env")
            .join("venvs")
            .join(format!("python-{version}"))
    }

    pub fn python_venv_bin(&self, version: &str) -> PathBuf {
        self.python_venv(version)
            .join(if cfg!(windows) { "Scripts" } else { "bin" })
    }

    pub fn check_python_venv(&self, version: &str) -> Result<bool> {
        let venv = self.python_venv(version);
        match fs::symlink_metadata(&venv) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
        if !fs::read(venv.join(".vsm-python-version"))
            .is_ok_and(|data| String::from_utf8_lossy(&data).trim() == version)
            || !file_exists(venv.join("pyvenv.cfg"))
        {
            bail!("Python 环境不完整或不受 vsm 管理: {}", venv.display());
        }
        let bin = self.python_venv_bin(version).to_string_lossy().into_owned();
        if find_executable(&[bin], "python").is_none() {
            bail!("项目 Python venv 缺少可执行文件，已停止运行：{}；请使用项目安装的 Python 按原路径修复此 venv", venv.display());
        }
        Ok(true)
    }
}

pub fn workspace_environment(
    file: &Path,
    workspace: &Workspace,
) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    if workspace.env.is_empty() && workspace.env_files.is_empty() {
        return Ok(env);
    }
    let inputs = workspace_inputs(file, workspace)?;
    let root = file.parent().context("workspace file has no parent")?;
    let trust_file = workspace_trust_file(root)?;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TrustReceipt {
        digest: String,
    }
    let trusted = read_bounded(&trust_file, 4096)
        .ok()
        .and_then(|data| decode_strict::<TrustReceipt>(&data).ok())
        .is_some_and(|receipt| receipt.digest == inputs.digest);
    if !trusted {
        bail!("项目变量尚未信任或已变更；检查 vsm.json 和 env_files 后运行 vsm project trust");
    }
    for (name, contents) in inputs.files {
        let text = String::from_utf8_lossy(&contents);
        for line in text.lines() {
            if line.len() >= 1 << 20 {
                bail!("bufio.Scanner: token too long");
            }
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line
                .split_once('=')
                .with_context(|| format!("invalid dotenv key in {name}"))?;
            let (key, value) = (key.trim(), value.trim());
            let value = value
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .or_else(|| value.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
                .unwrap_or(value);
            if !valid_user_env(key, value) {
                bail!("invalid dotenv key in {name}");
            }
            env.insert(key.into(), value.into());
        }
    }
    env.extend(workspace.env.clone());
    Ok(env)
}

pub fn workspace_input_digest(file: &Path, workspace: &Workspace) -> Result<String> {
    Ok(workspace_inputs(file, workspace)?.digest)
}

pub fn workspace_trust_file(root: &Path) -> Result<PathBuf> {
    let global = Paths::default_paths()?;
    let root = canonical_path(root)?;
    let digest = Sha256::digest(root.to_string_lossy().as_bytes());
    Ok(global.root.join("trust").join(format!("{digest:x}.json")))
}

struct WorkspaceInputs {
    digest: String,
    files: Vec<(String, Vec<u8>)>,
}

fn workspace_inputs(file: &Path, workspace: &Workspace) -> Result<WorkspaceInputs> {
    const LIMIT: usize = 1 << 20;
    let raw = read_bounded(file, LIMIT as u64)?;
    let current: Workspace = decode_strict(&raw)?;
    if &current != workspace {
        bail!("项目配置在操作期间发生变化，请刷新后重试");
    }
    let root = open_root(file.parent().context("workspace file has no parent")?)?;
    let mut hash = Sha256::new();
    hash.update(b"vsm-workspace-trust-v2\n");
    let mut hash_input = |name: &str, data: &[u8]| {
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name.as_bytes());
        hash.update((data.len() as u64).to_be_bytes());
        hash.update(data);
    };
    hash_input(WORKSPACE_NAME, &raw);
    let mut files = Vec::new();
    for name in &workspace.env_files {
        let file = root
            .open(name)
            .with_context(|| format!("env file {name}"))?;
        if !file
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= LIMIT as u64)
        {
            bail!("invalid env file {name}");
        }
        let mut value = Vec::new();
        file.take((LIMIT + 1) as u64).read_to_end(&mut value)?;
        if value.len() > LIMIT {
            bail!("env file too large");
        }
        hash_input(name, &value);
        files.push((name.clone(), value));
    }
    Ok(WorkspaceInputs {
        digest: format!("{:x}", hash.finalize()),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Resolver;
    use vsm_config::workspace::load_workspace;

    #[test]
    fn docker_project_cannot_activate_host_toolchain() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir(root.join(".vsm")).unwrap();
        fs::write(
            root.join(".vsm").join("project.json"),
            r#"{"schema_version":1,"mode":"docker","image":"golang:1.25"}"#,
        )
        .unwrap();
        let activator = Activator {
            resolver: Resolver {
                boundary: Some(root.into()),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            activator
                .plan_project_environment(root)
                .unwrap_err()
                .to_string(),
            "Docker 项目使用 vsm run 在容器中执行，不能激活宿主机工具链"
        );
    }

    #[test]
    fn workspace_trust_digest_matches_go_byte_framing() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join(WORKSPACE_NAME);
        fs::write(&file, "{\"schema_version\":1,\"env_files\":[\".env\"]}\n").unwrap();
        fs::write(temp.path().join(".env"), "MESSAGE=hello\n").unwrap();
        let workspace = load_workspace(&file).unwrap();
        assert_eq!(
            workspace_input_digest(&file, &workspace).unwrap(),
            "0d0d5fe3e644466f4577e0d015efca4b21f92937ee0b0151440d0c69fdbae4e3"
        );
    }
}

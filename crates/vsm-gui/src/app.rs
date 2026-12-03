//! Port of `gui/app.go` (piece 12).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;
use std::{env, fs, io};

use anyhow::{anyhow, bail, Context, Result};
use serde::Serialize;
use serde_json::{json, Value};
use tauri::WebviewWindow;
use tauri_plugin_dialog::DialogExt;
use vsm_core::activation_status::ActivationStatus;
use vsm_core::detect::detect_system;
use vsm_core::detect_path::{inspect_tool_path, inspect_tool_path_labeled};
use vsm_core::project::{find_project, init_project, paths_for_directory};
use vsm_core::safety::{clean_path, same_dir};
use vsm_core::{Activator, Installer, Paths, Registry, Resolver, SystemVersion};
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::registry::{detect_commands, get, names};
use vsm_plugin::support::support;
use vsm_plugin::{go_os, Plugin, Target, ToolSupport};

use crate::bridge::{arguments, emit};

#[cfg(test)]
pub(crate) use tests::{isolated_home, test_app};

pub const NO_PROJECT_DIR: &str = "请先选择项目目录：版本会写入该目录的 .tool-versions";
pub(crate) const BUSY: &str = "另一项操作正在进行，请等当前操作完成后再试";
const RELEASES: &str = "https://github.com/hquip/Vaelen_rust/releases";

#[derive(Clone)]
pub struct App(Arc<State>);

struct State {
    project: RwLock<PathBuf>,
    mutation: Mutex<()>,
    cli_preparing: AtomicBool,
    task_cancel: Mutex<Option<CancellationToken>>,
    database_cancel: Mutex<Option<CancellationToken>>,
    #[cfg(test)]
    home_override: Option<PathBuf>,
}

pub(crate) struct Components {
    pub paths: Paths,
    pub dir: PathBuf,
    resolver: Resolver,
    pub installer: Installer,
}

#[derive(Serialize)]
struct ToolStatus {
    tool: String,
    current: String,
    source: String,
    spec: String,
    installed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activation: Option<ActivationStatus>,
    support: ToolSupport,
}

impl App {
    pub fn new() -> Self {
        Self::with_project(initial_project_dir())
    }

    pub(crate) fn with_project(project: PathBuf) -> Self {
        Self(Arc::new(State {
            project: RwLock::new(project),
            mutation: Mutex::new(()),
            cli_preparing: AtomicBool::new(false),
            task_cancel: Mutex::new(None),
            database_cancel: Mutex::new(None),
            #[cfg(test)]
            home_override: None,
        }))
    }

    pub(crate) fn global_paths(&self) -> Result<Paths> {
        #[cfg(test)]
        if let Some(root) = &self.0.home_override {
            return Paths::load(root.clone());
        }
        Paths::default_paths()
    }

    pub(crate) fn project_dir(&self) -> PathBuf {
        self.0.project.read().unwrap().clone()
    }

    pub(crate) fn require_project(&self) -> Result<PathBuf> {
        let dir = self.project_dir();
        if dir.as_os_str().is_empty() {
            bail!("{NO_PROJECT_DIR}");
        }
        Ok(dir)
    }

    fn set_project_dir(&self, dir: &str) -> Result<()> {
        let _guard = self.begin()?;
        let dir = dir.trim();
        let dir = if dir.is_empty() {
            PathBuf::new()
        } else {
            let dir = clean_path(&std::path::absolute(dir)?);
            if !dir.metadata()?.is_dir() {
                bail!("{} 不是目录", dir.display());
            }
            dir
        };
        *self.0.project.write().unwrap() = dir;
        Ok(())
    }

    pub(crate) fn components(&self) -> Result<Components> {
        let project = self.project_dir();
        let global = self.global_paths()?;
        let (paths, dir) = if project.as_os_str().is_empty() {
            (global, dirs::home_dir().unwrap_or_default())
        } else {
            (paths_for_directory(global, &project)?, project)
        };
        Ok(Components::new(paths, dir))
    }

    pub(crate) fn begin(&self) -> Result<MutexGuard<'_, ()>> {
        self.0.mutation.try_lock().map_err(|_| {
            if self
                .0
                .cli_preparing
                .load(std::sync::atomic::Ordering::Acquire)
            {
                anyhow!("{BUSY}：正在下载或校验配套 CLI，请查看底部的运行组件进度")
            } else {
                anyhow!("{BUSY}")
            }
        })
    }

    pub(crate) fn cli_preparing(&self) -> &AtomicBool {
        &self.0.cli_preparing
    }

    pub(crate) fn task_cancel(&self) -> &Mutex<Option<CancellationToken>> {
        &self.0.task_cancel
    }

    pub(crate) fn database_cancel(&self) -> &Mutex<Option<CancellationToken>> {
        &self.0.database_cancel
    }

    fn status(&self) -> Result<Vec<ToolStatus>> {
        let c = self.components()?;
        let resolver = c.resolver.snapshot(&c.dir);
        let mut act = c.activator(String::new());
        act.resolver = resolver.clone();
        let target = Target::current();
        let mut rows = Vec::new();
        for tool in names() {
            let mut row = ToolStatus {
                support: support(&tool, &target),
                tool,
                current: String::new(),
                source: String::new(),
                spec: String::new(),
                installed: Vec::new(),
                activation: None,
            };
            if c.paths.project_mode == "docker" {
                if let Some((spec, source)) = resolver.project_requirement(&row.tool, &c.dir)? {
                    row.spec = spec;
                    row.source = source.to_string_lossy().into_owned();
                }
            } else {
                row.installed = resolver
                    .installed(&row.tool)
                    .with_context(|| format!("读取 {} 的已安装版本失败", row.tool))?;
                row.installed
                    .sort_by(|a, b| vsm_core::versions::compare_versions(b, a));
                let resolved = resolver.resolve(&row.tool, &c.dir);
                if !resolved.error.is_empty() {
                    bail!("{}: {}", row.tool, resolved.error);
                }
                row.current = resolved.version;
                row.source = resolved.source;
                row.spec = resolved.spec;
                if c.paths.project_mode != "local" && !row.current.is_empty() {
                    row.activation = Some(act.activation_status(&row.tool, &c.dir));
                }
            }
            rows.push(row);
        }
        for tool in vsm_plugin::host_guides::catalog_names() {
            if get(&tool).is_none() {
                rows.push(ToolStatus {
                    support: support(&tool, &target),
                    tool,
                    current: String::new(),
                    source: String::new(),
                    spec: String::new(),
                    installed: Vec::new(),
                    activation: None,
                });
            }
        }
        rows.sort_by(|a, b| a.tool.cmp(&b.tool));
        Ok(rows)
    }

    fn set_local(&self, tool: &str, version: &str) -> Result<()> {
        let _guard = self.begin()?;
        plugin(tool)?;
        vsm_core::workspace::set_project_version(self.require_project()?, tool, version)
    }

    fn install_location(&self, tool: &str, dir: &str) -> Result<Value> {
        plugin(tool)?;
        let c = self.components()?;
        let base = c.paths.normalize_install_base(tool, dir)?;
        let target = base
            .clone()
            .unwrap_or_else(|| c.paths.installs())
            .join(tool)
            .join("<版本>");
        Ok(json!({"base": base.unwrap_or_default(), "target": target}))
    }

    fn set_install_root(&self, dir: &str) -> Result<()> {
        let _guard = self.begin()?;
        let c = self.components()?;
        if matches!(c.paths.project_mode.as_str(), "local" | "docker") {
            bail!("项目隔离环境使用固定目录，不修改全局安装根目录");
        }
        c.paths.ensure_dirs()?;
        c.paths.set_install_root(dir)?;
        Ok(())
    }

    fn install(
        &self,
        window: &WebviewWindow,
        tool: &str,
        version: &str,
        dir: &str,
        checksum: bool,
    ) -> Result<()> {
        let _guard = self.begin()?;
        let mut c = self.components()?;
        if c.paths.project_mode == "docker" {
            return Err(vsm_core::installer::DockerHostInstallError.into());
        }
        let p = plugin(tool)?;
        let dir = c
            .paths
            .normalize_install_base(tool, dir)?
            .unwrap_or_default();
        let version = vsm_core::lockfile::resolve_tool_version(p.as_ref(), version)?;
        let progress = |message: &str| emit(window, "install:progress", message);
        progress(&format!("解析到版本 {version}"));
        c.installer.require_checksum = checksum;
        c.installer.install(
            p.as_ref(),
            &version,
            &dir.to_string_lossy(),
            Some(&progress),
        )?;
        c.refresh_shims()
    }

    fn uninstall(&self, tool: &str, version: &str) -> Result<()> {
        let _guard = self.begin()?;
        let c = self.components()?;
        let _database_guard = vsm_database::guard_uninstall(&c.paths, tool, version)?;
        c.installer.uninstall(tool, version)?;
        c.refresh_shims()
    }

    fn detect(&self, tool: Option<&str>) -> Result<Vec<SystemVersion>> {
        let c = self.components()?;
        Ok(c.detect(tool))
    }

    fn adopt_detected(&self, items: &[SystemVersion]) -> Result<usize> {
        if items.len() > 1024 {
            bail!("一次最多纳管 1024 项");
        }
        let _guard = self.begin()?;
        self.components()?.adopt_list(items)
    }

    fn pick_directory(window: &WebviewWindow, title: &str) -> Result<String> {
        let title = if title.is_empty() {
            "选择目录"
        } else {
            title
        };
        window
            .dialog()
            .file()
            .set_parent(window)
            .set_title(title)
            .blocking_pick_folder()
            .map(|path| Ok(path.into_path()?.to_string_lossy().into_owned()))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn set_mirror(&self, mode: &str) -> Result<()> {
        let mode = mode.trim().to_ascii_lowercase();
        if !matches!(mode.as_str(), "auto" | "cn" | "off" | "custom") {
            bail!("不支持的镜像: {mode}（可选 auto / cn / off / custom）");
        }
        self.write_network_setting("mirror", &mode)
    }

    fn write_network_setting(&self, name: &str, value: &str) -> Result<()> {
        let _guard = self.begin()?;
        let paths = self.global_paths()?;
        fs::create_dir_all(&paths.root)?;
        let path = paths.root.join(name);
        if value.is_empty() {
            match fs::remove_file(path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
                _ => {}
            }
        } else if name == "proxy" {
            vsm_config::toolversions::write_private_file_atomic(
                &path,
                format!("{value}\n").as_bytes(),
            )?;
        } else {
            vsm_config::toolversions::write_file_atomic(
                &path,
                format!("{value}\n").as_bytes(),
                0o644,
            )?;
        }
        Ok(())
    }

    pub(crate) fn dispatch(
        &self,
        window: &WebviewWindow,
        method: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        macro_rules! output {
            ($expr:expr) => {
                Ok(serde_json::to_value($expr)?)
            };
        }
        match method {
            "Platform" => output!(go_os()),
            "Version" => output!(vsm_buildinfo::display_version()),
            "Tools" => output!(names()),
            "Status" => output!(self.status()?),
            "DataDir" => output!(self.components()?.paths.root),
            "GetInstallRoot" => output!(self.components()?.paths.installs()),
            "InstallLocation" => {
                let (tool, dir): (String, String) = arguments(args)?;
                self.install_location(&tool, &dir)
            }
            "SetInstallRoot" => {
                let (dir,): (String,) = arguments(args)?;
                output!(self.set_install_root(&dir)?)
            }
            "RemoteVersions" => {
                let (tool,): (String,) = arguments(args)?;
                output!(plugin(&tool)?.list_all()?)
            }
            "Install" | "InstallVerified" => {
                let (tool, version, dir, checksum): (String, String, String, bool) =
                    if method == "Install" {
                        let (tool, version, dir) = arguments(args)?;
                        (tool, version, dir, false)
                    } else {
                        arguments(args)?
                    };
                output!(self.install(window, &tool, &version, &dir, checksum)?)
            }
            "Uninstall" => {
                let (tool, version): (String, String) = arguments(args)?;
                output!(self.uninstall(&tool, &version)?)
            }
            "DetectSystem" => output!(self.detect(None)?),
            "DetectTool" => {
                let (tool,): (String,) = arguments(args)?;
                output!(self.detect(Some(&tool))?)
            }
            "InspectToolPath" => {
                let (tool, path): (String, String) = arguments(args)?;
                output!(inspect_tool_path(&tool, &path)?)
            }
            "InspectToolPathLabeled" => {
                let (tool, path, label): (String, String, String) = arguments(args)?;
                output!(inspect_tool_path_labeled(&tool, &path, &label)?)
            }
            "AdoptCustomTool" => {
                let (tool, path, alias): (String, String, String) = arguments(args)?;
                let _guard = self.begin()?;
                let c = self.components()?;
                let item = c.installer.adopt_path(&tool, &path, &alias)?;
                c.refresh_shims()?;
                output!(item)
            }
            "AdoptTool" => {
                let (tool, version, path): (String, String, String) = arguments(args)?;
                let _guard = self.begin()?;
                let c = self.components()?;
                c.installer
                    .adopt(plugin(&tool)?.as_ref(), &version, &path)?;
                output!(c.refresh_shims()?)
            }
            "AdoptDetected" => {
                let (items,): (Vec<SystemVersion>,) = arguments(args)?;
                output!(self.adopt_detected(&items)?)
            }
            "AdoptAll" | "AdoptToolAll" => {
                let tool: Option<String> = if method == "AdoptToolAll" {
                    let (tool,) = arguments(args)?;
                    Some(tool)
                } else {
                    None
                };
                let _guard = self.begin()?;
                let c = self.components()?;
                output!(c.adopt_list(&c.detect(tool.as_deref()))?)
            }
            "CurrentDir" | "ProjectDir" => output!(self.project_dir()),
            "SetProjectDir" => {
                let (dir,): (String,) = arguments(args)?;
                output!(self.set_project_dir(&dir)?)
            }
            "ProjectEnvironment" => {
                let dir = self.project_dir();
                output!(if dir.as_os_str().is_empty() {
                    None
                } else {
                    find_project(dir)?
                })
            }
            "InitProjectEnvironment" => {
                let (mode, image): (String, String) = arguments(args)?;
                let _guard = self.begin()?;
                self.components()?;
                output!(init_project(self.require_project()?, &mode, &image)?)
            }
            "SetLocal" => {
                let (tool, version): (String, String) = arguments(args)?;
                output!(self.set_local(&tool, &version)?)
            }
            "SetGlobal" => {
                let (tool, version): (String, String) = arguments(args)?;
                output!(self.set_global(window, &tool, &version)?)
            }
            "PathInit" => output!(self.path_init(window)?),
            "EnsureCommand" => output!(self.ensure_command(window)?),
            "PickDirectory" => {
                let (title,): (String,) = arguments(args)?;
                output!(Self::pick_directory(window, &title)?)
            }
            "PickProjectDir" => {
                let dir = Self::pick_directory(
                    window,
                    "选择项目目录（版本将写入其中的 .tool-versions）",
                )?;
                if dir.is_empty() {
                    return output!(dir);
                }
                self.set_project_dir(&dir)?;
                output!(self.project_dir())
            }
            "GetMirror" => {
                let mode = vsm_plugin::mirror::mirror_mode();
                output!(if mode.is_empty() { "auto".into() } else { mode })
            }
            "SetMirror" => {
                let (mode,): (String,) = arguments(args)?;
                output!(self.set_mirror(&mode)?)
            }
            "GetProxy" => output!(vsm_netcfg::proxy::proxy_setting()),
            "SetProxy" => {
                let (input,): (String,) = arguments(args)?;
                output!(self.write_network_setting("proxy", &vsm_netcfg::proxy::normalize(&input)?)?)
            }
            "DownloadNetwork" => output!(vsm_netcfg::automatic::route_for_url(RELEASES)?),
            "CheckUpdate" => output!(vsm_updater::new().check(
                &vsm_updater::Context::with_timeout(Duration::from_secs(45)),
                &vsm_buildinfo::display_version(),
                "",
            )?),
            "ApplyUpdate" => output!(self.apply_update(window)?),
            "MCPClients" => output!(vsm_mcpconfig::config::clients(go_os())),
            "MCPConfig" => output!(self.mcp_config()?),
            "MCPConfigForClient" => {
                let (client, read_only): (String, bool) = arguments(args)?;
                let config = self.mcp_config()?;
                let (command, mut args) = crate::activation_cli::mcp_config_parts(&config)?;
                if read_only {
                    args.push("--read-only".into());
                }
                output!(vsm_mcpconfig::config::generate(
                    &client,
                    go_os(),
                    &command,
                    &args
                )?)
            }
            "Logs" | "ClearLogs" | "ExportLogs" => self.log_command(window, method, args),
            "Workbench"
            | "ConfigureWorkspace"
            | "WorkspaceConfiguration"
            | "SaveWorkspaceConfiguration"
            | "TrustWorkspace"
            | "LockWorkspace"
            | "InstallLockedWorkspace"
            | "RunWorkspaceTask"
            | "CancelWorkspaceTask"
            | "ToolCatalog"
            | "ReloadTools"
            | "AddGitHubTool" => self.workbench_command(window, method, args),
            "DatabaseAdoptNative"
            | "DatabaseConnection"
            | "DatabaseEngines"
            | "DatabaseList"
            | "DatabaseLogs"
            | "DatabaseNativeVersions"
            | "DatabaseStart"
            | "DatabaseStop"
            | "DatabaseUse"
            | "CancelDatabaseOperation" => self.database_command(Some(window), method, args),
            _ => bail!("未知应用操作：{method}"),
        }
    }

    fn apply_update(&self, window: &WebviewWindow) -> Result<vsm_updater::Result> {
        let _guard = self.begin()?;
        if cfg!(target_os = "macos") || env::var_os("APPIMAGE").is_some() {
            bail!("请从 {RELEASES} 下载新版安装包；此安装格式不支持原地替换");
        }
        let executable = env::current_exe()?;
        if executable.starts_with("/usr") {
            bail!("请从 {RELEASES} 下载新版安装包；系统程序请通过软件包更新");
        }
        let window = window.clone();
        let client = vsm_updater::new().with_progress(move |p| emit(&window, "update:progress", p));
        let ctx = vsm_updater::Context::with_timeout(Duration::from_secs(600));
        let info = client.check(&ctx, &vsm_buildinfo::display_version(), "")?;
        client.apply_gui(&ctx, &info, &executable)
    }
}

impl Components {
    pub(crate) fn new(paths: Paths, dir: PathBuf) -> Self {
        let resolver = Resolver {
            paths: paths.clone(),
            registry: Registry {
                paths: paths.clone(),
            },
            ..Default::default()
        };
        let installer = Installer {
            paths: paths.clone(),
            ..Default::default()
        };
        Self {
            paths,
            dir,
            resolver,
            installer,
        }
    }

    pub(crate) fn activator(&self, vsm_exe: String) -> Activator {
        Activator {
            paths: self.paths.clone(),
            resolver: self.resolver.clone(),
            registry: self.resolver.registry.clone(),
            vsm_exe,
            ..Default::default()
        }
    }

    fn refresh_shims(&self) -> Result<()> {
        self.activator(
            crate::activation_cli::locate_vsm_cli()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )
        .generate_shims()
    }

    fn detect(&self, tool: Option<&str>) -> Vec<SystemVersion> {
        let mut commands = detect_commands();
        if let Some(tool) = tool {
            let names = commands.remove(tool).unwrap_or_else(|| vec![tool.into()]);
            commands = BTreeMap::from([(tool.into(), names)]);
        }
        detect_system(&commands, &self.paths.shims().to_string_lossy())
    }

    fn adopt_list(&self, items: &[SystemVersion]) -> Result<usize> {
        let mut count = 0;
        let mut failed = Vec::new();
        for item in items {
            let version = item.registry_version();
            let Some(p) = get(&item.tool) else { continue };
            if item.version.is_empty() || self.resolver.registry.is_installed(&item.tool, version) {
                continue;
            }
            match self.installer.adopt(p.as_ref(), version, &item.path) {
                Ok(()) => count += 1,
                Err(err) => failed.push(format!("{} {version}（{err}）", item.tool)),
            }
        }
        self.refresh_shims()
            .with_context(|| format!("已纳管 {count} 个，但重建 shim 失败"))?;
        if !failed.is_empty() {
            bail!("已纳管 {count} 个，以下失败：{}", failed.join("；"));
        }
        Ok(count)
    }
}

fn plugin(tool: &str) -> Result<Arc<dyn Plugin>> {
    get(tool).with_context(|| format!("不支持的工具: {tool}"))
}

fn initial_project_dir() -> PathBuf {
    let Ok(cwd) = env::current_dir() else {
        return PathBuf::new();
    };
    let home = dirs::home_dir();
    let exe = env::current_exe().ok();
    if cwd.parent().is_none()
        || home.is_some_and(|home| same_dir(&cwd, home))
        || exe
            .as_deref()
            .and_then(Path::parent)
            .is_some_and(|dir| same_dir(&cwd, dir))
        || (cfg!(target_os = "macos") && cwd.to_string_lossy().contains(".app/Contents"))
    {
        return PathBuf::new();
    }
    cwd
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    pub(crate) fn test_app() -> (App, tempfile::TempDir, tempfile::TempDir) {
        let home = tempdir().unwrap();
        let project = tempdir().unwrap();
        let mut app = App::with_project(project.path().to_path_buf());
        Arc::get_mut(&mut app.0).unwrap().home_override = Some(home.path().to_path_buf());
        (app, home, project)
    }

    pub(crate) fn isolated_home(test: &str, run: impl FnOnce(&Path)) {
        const CHILD: &str = "VSM_GUI_TEST_WITH_HOME";
        if env::var(CHILD).as_deref() == Ok(test) {
            run(Path::new(&env::var_os("VSM_HOME").unwrap()));
            return;
        }
        let home = tempdir().unwrap();
        let output = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", test])
            .env("VSM_HOME", home.path())
            .env("VSM_LOG_LEVEL", "info")
            .env(CHILD, test)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}"
        );
    }

    #[test]
    fn set_local_requires_project_dir() {
        let (app, _home, project) = test_app();
        app.set_project_dir("").unwrap();
        assert_eq!(
            app.set_local("go", "1.22.0").unwrap_err().to_string(),
            NO_PROJECT_DIR
        );
        app.set_project_dir(project.path().to_str().unwrap())
            .unwrap();
        app.set_local("go", "1.22.0").unwrap();
        assert!(fs::read_to_string(project.path().join(".tool-versions"))
            .unwrap()
            .contains("go 1.22.0"));
        assert_eq!(app.project_dir(), project.path());
    }

    #[test]
    fn set_project_dir_validates() {
        let (app, _home, project) = test_app();
        let file = project.path().join("file");
        fs::write(&file, "file").unwrap();
        assert!(app.set_project_dir(file.to_str().unwrap()).is_err());
        assert!(app
            .set_project_dir(project.path().join("missing").to_str().unwrap())
            .is_err());
        assert_eq!(app.project_dir(), project.path());
    }

    #[test]
    fn busy_operations_fail_fast() {
        let (app, _home, _project) = test_app();
        let guard = app.begin().unwrap();
        assert_eq!(app.uninstall("go", "1.22.0").unwrap_err().to_string(), BUSY);
        assert_eq!(app.set_install_root("").unwrap_err().to_string(), BUSY);
        assert_eq!(app.adopt_detected(&[]).unwrap_err().to_string(), BUSY);
        drop(guard);
        assert!(app.begin().is_ok());
    }

    #[test]
    fn companion_preparation_explains_busy_and_releases_after_completion() {
        use std::sync::atomic::Ordering;
        let (app, _home, _project) = test_app();
        let guard = app.begin().unwrap();
        app.cli_preparing().store(true, Ordering::Release);
        assert!(app.begin().unwrap_err().to_string().contains("配套 CLI"));
        app.cli_preparing().store(false, Ordering::Release);
        drop(guard);
        assert!(app.begin().is_ok());
    }

    #[test]
    fn adopt_detected_reuses_explicit_snapshot() {
        let (app, _home, _project) = test_app();
        let runtime = tempdir().unwrap();
        let bin = runtime.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let file = bin.join(if cfg!(windows) { "mvn.cmd" } else { "mvn" });
        fs::write(&file, "not executable; do not probe again").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let items = [SystemVersion {
            tool: "maven".into(),
            path: file.to_string_lossy().into_owned(),
            version: "3.9.6".into(),
            ..Default::default()
        }];
        assert_eq!(app.adopt_detected(&items).unwrap(), 1);
        assert_eq!(app.adopt_detected(&items).unwrap(), 0);
    }

    #[test]
    fn concurrent_status_and_install_root_switch() {
        let (app, _home, _project) = test_app();
        let roots = [tempdir().unwrap(), tempdir().unwrap()];
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..8 {
                        assert!(!app.status().unwrap().is_empty());
                        assert!(app.components().unwrap().paths.installs().is_absolute());
                    }
                });
            }
            for i in 0..10 {
                app.set_install_root(roots[i % 2].path().to_str().unwrap())
                    .unwrap();
            }
        });
        assert_eq!(app.components().unwrap().paths.installs(), roots[1].path());
    }

    #[test]
    fn set_install_root_stores_absolute_path() {
        let (app, _home, _project) = test_app();
        let current = env::current_dir().unwrap();
        let target = tempfile::tempdir_in(&current).unwrap();
        let relative = target.path().strip_prefix(current).unwrap();
        app.set_install_root(relative.to_str().unwrap()).unwrap();
        assert!(
            fs::read_to_string(app.global_paths().unwrap().install_root_file())
                .unwrap()
                .trim()
                .starts_with(target.path().to_str().unwrap())
        );
        app.set_install_root("").unwrap();
        assert!(app.global_paths().unwrap().installs_root.is_none());
    }

    #[test]
    fn status_returns_non_nil_installed() {
        let (app, _home, _project) = test_app();
        let rows = serde_json::to_value(app.status().unwrap()).unwrap();
        let rows = rows.as_array().unwrap();
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|row| row["installed"].is_array()));
    }

    #[test]
    fn install_location_preview_matches_default_and_tool_selections() {
        let (app, _home, _project) = test_app();
        let paths = app.components().unwrap().paths;
        for tool in ["go", "java"] {
            let root = paths.installs();
            let tool_root = paths.tool_installs(tool);
            let expected = json!({"base": "", "target": tool_root.join("<版本>")});
            for selected in [Path::new(""), &root, &tool_root] {
                assert_eq!(
                    app.install_location(tool, selected.to_str().unwrap())
                        .unwrap(),
                    expected
                );
            }
            assert!(app
                .install_location(tool, tool_root.join("nested").to_str().unwrap())
                .is_err());
        }
        assert!(app.install_location("unknown-tool", "").is_err());
    }

    #[test]
    fn host_guide_status_is_informational_and_excluded_from_managed_tools() {
        let (app, _home, _project) = test_app();
        let rows = app.status().unwrap();
        for tool in ["vba", "abap", "verse", "plc"] {
            let row = rows.iter().find(|row| row.tool == tool).unwrap();
            assert_eq!(row.support.mode, "host");
            assert!(
                row.support.guide.is_some() && row.installed.is_empty() && row.current.is_empty()
            );
            assert!(!names().iter().any(|name| name == tool));
            assert!(app.set_local(tool, "1").is_err());
        }
    }

    #[test]
    fn install_root_switch_does_not_silently_invalidate_global_versions() {
        let (app, _home, _project) = test_app();
        let paths = app.global_paths().unwrap();
        for (tool, version) in [("java", "17.0.14"), ("node", "22.22.0")] {
            let mut dir = paths.install_dir(tool, version);
            if tool == "java" {
                dir = dir.join("bin");
            }
            fs::create_dir_all(&dir).unwrap();
            vsm_config::toolversions::write_file_atomic(
                dir.join(format!("{tool}{}", env::consts::EXE_SUFFIX)),
                b"runtime",
                0o755,
            )
            .unwrap();
            vsm_config::toolversions::set_in(paths.global_tool_versions(), tool, version).unwrap();
        }
        let alternate = tempdir().unwrap().path().join("replacement");
        let error = app
            .set_install_root(alternate.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&*paths.installs().to_string_lossy()));
        assert!(error.contains(&*alternate.to_string_lossy()));
        assert_eq!(app.global_paths().unwrap().installs(), paths.installs());
        assert!(!alternate.exists());
    }

    #[test]
    #[cfg(unix)]
    fn gui_proxy_writes_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let (app, home, _) = test_app();
        let path = home.path().join("proxy");
        for proxy in [
            "http://user:first@localhost:8080",
            "http://user:second@localhost:8080",
        ] {
            app.write_network_setting("proxy", proxy).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("{proxy}\n"));
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }

    #[test]
    fn project_gui_writes_effective_global_network_settings() {
        let (app, home, project) = test_app();
        init_project(project.path(), "local", "").unwrap();
        app.write_network_setting(
            "proxy",
            &vsm_netcfg::proxy::normalize("socks5h://127.0.0.1:1080").unwrap(),
        )
        .unwrap();
        app.set_mirror("custom").unwrap();
        assert_eq!(
            fs::read_to_string(home.path().join("proxy")).unwrap(),
            "socks5h://127.0.0.1:1080\n"
        );
        assert_eq!(
            fs::read_to_string(home.path().join("mirror")).unwrap(),
            "custom\n"
        );
        app.set_mirror("auto").unwrap();
        assert_eq!(
            fs::read_to_string(home.path().join("mirror")).unwrap(),
            "auto\n"
        );
        for name in ["proxy", "mirror"] {
            assert!(!project.path().join(".vsm/env").join(name).exists());
        }
    }

    #[test]
    fn project_environment_switch_and_init() {
        let (app, home, project) = test_app();
        assert!(find_project(project.path()).unwrap().is_none());
        init_project(project.path(), "local", "").unwrap();
        let paths = app.components().unwrap().paths;
        assert_eq!(paths.project_mode, "local");
        assert_ne!(paths.root, home.path());
        app.set_project_dir("").unwrap();
        assert_eq!(app.components().unwrap().paths.root, home.path());
    }

    #[test]
    fn docker_gui_uses_only_image_tools() {
        let (app, _home, project) = test_app();
        init_project(project.path(), "docker", "rust:1").unwrap();
        app.set_local("go", "1.22.0").unwrap();
        let rows = app.status().unwrap();
        let row = rows.iter().find(|row| row.tool == "go").unwrap();
        assert_eq!(row.spec, "1.22.0");
        assert!(row.current.is_empty() && row.installed.is_empty() && row.activation.is_none());
    }
}

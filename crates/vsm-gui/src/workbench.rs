//! Port of `gui/workbench.go` (piece 12).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use tauri::WebviewWindow;
use vsm_config::workspace::{decode_strict, read_bounded};
use vsm_core::lockfile::{create_lock, load_lock, parse_target};
use vsm_core::tasks::{plan_tasks, run_tasks, PlannedTask, TaskOptions, TaskReport};
use vsm_core::workspace::{find_workspace, initialize_workspace, workspace_configuration_path};
use vsm_core::ToolchainLock;
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::github_backend::{catalog, github_manifest};
use vsm_plugin::manifest::reload_external_tools;
use vsm_plugin::registry::get;

use crate::activation_cli::{command_output, locate_vsm_cli};
use crate::app::App;
use crate::bridge::{arguments, emit};

#[derive(Default, Serialize)]
struct WorkbenchStatus {
    #[serde(skip_serializing_if = "String::is_empty")]
    config_error: String,
    root: PathBuf,
    configured: bool,
    trusted: bool,
    tasks: Vec<PlannedTask>,
    environment_keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lock: Option<ToolchainLock>,
    #[serde(skip_serializing_if = "String::is_empty")]
    lock_error: String,
}

impl App {
    fn workbench(&self) -> Result<WorkbenchStatus> {
        let dir = self.project_dir();
        let mut out = WorkbenchStatus {
            root: dir.clone(),
            ..Default::default()
        };
        if dir.as_os_str().is_empty() {
            return Ok(out);
        }
        match find_workspace(&dir) {
            Ok(Some(workspace)) => {
                out.configured = true;
                out.trusted = workspace.trusted();
                out.environment_keys = workspace.environment_keys();
                out.root = workspace.root;
                out.tasks = plan_tasks(&dir, &[])?.tasks;
            }
            Ok(None) => {}
            Err(err) => {
                if let Ok(path) = workspace_configuration_path(&dir) {
                    out.configured = true;
                    out.root = path.parent().unwrap_or(&dir).to_path_buf();
                    out.config_error = err.to_string();
                    return Ok(out);
                }
                return Err(err);
            }
        }
        match load_lock(&dir) {
            Ok(lock) => {
                if let Err(err) = lock.validate_requirements(&dir) {
                    out.lock_error = err.to_string();
                }
                out.lock = Some(lock);
            }
            Err(err)
                if err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound) => {}
            Err(err) => out.lock_error = err.to_string(),
        }
        Ok(out)
    }

    fn save_workspace_configuration(&self, content: &str) -> Result<WorkbenchStatus> {
        let _guard = self.begin()?;
        if content.len() > 1024 * 1024 {
            bail!("配置超过 1 MiB");
        }
        let file = workspace_configuration_path(self.require_project()?)?;
        let config: vsm_config::Workspace = decode_strict(content.as_bytes())?;
        for tool in config.tools.keys() {
            if get(tool).is_none() {
                bail!("未知工具 {tool}");
            }
        }
        config.save(file)?;
        self.workbench()
    }

    fn trust_workspace(&self) -> Result<WorkbenchStatus> {
        let _guard = self.begin()?;
        find_workspace(self.require_project()?)?
            .context("请先生成 vsm.json")?
            .trust()?;
        self.workbench()
    }

    fn lock_workspace(
        &self,
        window: &WebviewWindow,
        platforms: &[String],
        update: bool,
    ) -> Result<WorkbenchStatus> {
        let _guard = self.begin()?;
        let dir = self.require_project()?;
        if self.components()?.paths.project_mode == "docker" {
            bail!("Docker 项目请固定镜像摘要");
        }
        if platforms.len() > 6 {
            bail!("最多 6 个平台");
        }
        let targets = platforms
            .iter()
            .map(|platform| parse_target(platform))
            .collect::<Result<Vec<_>>>()?;
        let progress = |message: &str| emit(window, "workspace:progress", message);
        create_lock(dir, &targets, update, Some(&progress))?;
        self.workbench()
    }

    fn install_locked_workspace(&self, window: &WebviewWindow) -> Result<WorkbenchStatus> {
        let _guard = self.begin()?;
        let dir = self.require_project()?;
        let cli = locate_vsm_cli().context("未找到配套新版 CLI")?;
        let output = command_output(
            &cli,
            &["install", "--locked"],
            Some(&dir),
            Duration::from_secs(600),
        )
        .context("项目操作失败；请查看操作输出并确认 CLI 已更新")?;
        if !output.is_empty() {
            emit(window, "workspace:progress", output);
        }
        self.workbench()
    }

    fn run_workspace_task(
        &self,
        window: &WebviewWindow,
        name: String,
        locked: bool,
        no_cache: bool,
        jobs: usize,
    ) -> Result<TaskReport> {
        let _guard = self.begin()?;
        let dir = self.require_project()?;
        let cli = locate_vsm_cli().context("未找到配套新版 CLI")?;
        let token = CancellationToken::default();
        *self.task_cancel().lock().unwrap() = Some(token.clone());
        let on_event = |event| emit(window, "workspace:task", event);
        let options = TaskOptions {
            jobs,
            locked,
            no_cache,
            on_event: Some(&on_event),
            ..Default::default()
        };
        let (report, outcome) = run_tasks(&token, dir, cli, &[name], options);
        self.task_cancel().lock().unwrap().take();
        if let Err(err) = outcome {
            emit(window, "workspace:progress", err.to_string());
            return Err(err);
        }
        Ok(report)
    }

    pub(crate) fn cancel_workspace_task(&self) -> bool {
        let guard = self.task_cancel().lock().unwrap();
        if let Some(token) = guard.as_ref() {
            token.cancel();
            true
        } else {
            false
        }
    }

    fn add_github_tool(
        &self,
        name: &str,
        repo: &str,
        command: &str,
        bin: &str,
        pattern: &str,
    ) -> Result<()> {
        let _guard = self.begin()?;
        if get(name).is_some() {
            bail!("工具已存在，不覆盖");
        }
        let manifest = github_manifest(name, repo, command, bin, pattern)?;
        let mut data = serde_json::to_vec_pretty(&manifest)?;
        data.push(b'\n');
        let plugins = self.global_paths()?.root.join("plugins");
        fs::create_dir_all(&plugins)?;
        let file = plugins.join(format!("{name}.json"));
        {
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut out = options.open(&file)?;
            out.write_all(&data)?;
        }
        reload_external_tools()
    }

    pub(crate) fn workbench_command(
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
            "Workbench" => output!(self.workbench()?),
            "ConfigureWorkspace" => {
                let _guard = self.begin()?;
                initialize_workspace(self.require_project()?)?;
                output!(self.workbench()?)
            }
            "WorkspaceConfiguration" => {
                let path = workspace_configuration_path(self.require_project()?)?;
                output!(String::from_utf8(read_bounded(path, 1 << 20)?)?)
            }
            "SaveWorkspaceConfiguration" => {
                let (content,): (String,) = arguments(args)?;
                output!(self.save_workspace_configuration(&content)?)
            }
            "TrustWorkspace" => output!(self.trust_workspace()?),
            "LockWorkspace" => {
                let (platforms, update): (Vec<String>, bool) = arguments(args)?;
                output!(self.lock_workspace(window, &platforms, update)?)
            }
            "InstallLockedWorkspace" => output!(self.install_locked_workspace(window)?),
            "RunWorkspaceTask" => {
                let (name, locked, no_cache, jobs) = arguments(args)?;
                output!(self.run_workspace_task(window, name, locked, no_cache, jobs)?)
            }
            "CancelWorkspaceTask" => output!(self.cancel_workspace_task()),
            "ToolCatalog" => {
                let (query,): (String,) = arguments(args)?;
                output!(catalog(&query))
            }
            "ReloadTools" => {
                let _guard = self.begin()?;
                output!(reload_external_tools()?)
            }
            "AddGitHubTool" => {
                let (name, repo, command, bin, pattern): (String, String, String, String, String) =
                    arguments(args)?;
                output!(self.add_github_tool(&name, &repo, &command, &bin, &pattern)?)
            }
            _ => bail!("未知项目操作：{method}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_refresh_removes_deleted_external_tool() {
        crate::app::isolated_home(
            "workbench::tests::gui_refresh_removes_deleted_external_tool",
            |home| {
                let plugins = home.join("plugins");
                fs::create_dir(&plugins).unwrap();
                let file = plugins.join("refresh-test.json");
                let name = "gui_reload_fixture";
                fs::write(
                    &file,
                    r#"{"name":"gui_reload_fixture","commands":["gui-reload-fixture"]}"#,
                )
                .unwrap();
                reload_external_tools().unwrap();
                assert!(get(name).is_some());
                fs::write(&file, "{").unwrap();
                assert!(reload_external_tools().is_err());
                assert!(get(name).is_some());
                fs::remove_file(file).unwrap();
                reload_external_tools().unwrap();
                assert!(get(name).is_none());
            },
        );
    }

    #[test]
    fn workbench_can_repair_invalid_config_and_trust_is_invalidated() {
        let dir = tempfile::tempdir().unwrap();
        let app = App::with_project(dir.path().to_path_buf());
        let file = dir.path().join("vsm.json");
        fs::write(&file, "broken").unwrap();
        let before = app.workbench().unwrap();
        assert!(before.configured && !before.config_error.is_empty());
        let content =
            read_bounded(workspace_configuration_path(dir.path()).unwrap(), 1 << 20).unwrap();
        assert_eq!(content, b"broken");
        let repaired = app
            .save_workspace_configuration(
                r#"{"schema_version":1,"tasks":{"test":{"command":["go","test"]}}}"#,
            )
            .unwrap();
        assert!(repaired.config_error.is_empty() && !repaired.trusted);
        assert_eq!(repaired.tasks.len(), 1);
        assert!(app.trust_workspace().unwrap().trusted);
        assert!(
            !app.save_workspace_configuration(r#"{"schema_version":1,"env":{"APP_MODE":"new"}}"#)
                .unwrap()
                .trusted
        );
        assert!(app
            .save_workspace_configuration(r#"{"schema_version":1,"env":{"PATH":"outside"}}"#)
            .is_err());
        assert_eq!(
            vsm_config::workspace::load_workspace(file).unwrap().env["APP_MODE"],
            "new"
        );
    }

    #[test]
    fn workbench_cancellation_is_independent_of_mutation_lock() {
        let app = App::with_project(PathBuf::new());
        let token = CancellationToken::default();
        *app.task_cancel().lock().unwrap() = Some(token.clone());
        let _guard = app.begin().unwrap();
        assert!(app.cancel_workspace_task());
        assert!(token.is_cancelled());
    }
}

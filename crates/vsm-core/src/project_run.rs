//! Port of `internal/core/project_run.go` (piece 8).

use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    path::Path,
    process::{Command, Stdio},
};
use vsm_config::workspace::valid_user_env;
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::registry::{detect_commands, get};

use crate::{
    activator::build_env,
    install_root::find_executable,
    project::find_project_bounded,
    project_command::{look_path, project_command, run_status, success},
    python_environment::{python_command, python_command_name, python_pip_command},
    safety::validate_component,
    workspace::find_workspace_bounded,
    Activator,
};

impl Activator {
    pub fn run_project(&self, dir: impl AsRef<Path>, command: &str, args: &[String]) -> Result<()> {
        self.run_project_environment(dir, command, args, &BTreeMap::new())
    }

    pub fn run_project_environment(
        &self,
        dir: impl AsRef<Path>,
        command: &str,
        args: &[String],
        extra: &BTreeMap<String, String>,
    ) -> Result<()> {
        let mut cmd = self.project_run_command(dir, command, args, extra, None)?;
        success(cmd.status()?)
    }

    pub fn run_project_context(
        &self,
        dir: impl AsRef<Path>,
        command: &str,
        args: &[String],
        token: &CancellationToken,
        stdio: [Stdio; 3],
    ) -> Result<()> {
        let mut cmd =
            self.project_run_command(dir, command, args, &BTreeMap::new(), Some(token))?;
        let [stdin, stdout, stderr] = stdio;
        cmd.stdin(stdin).stdout(stdout).stderr(stderr);
        success(run_status(&mut cmd, Some(token), None)?)
    }

    pub fn project_run_command(
        &self,
        dir: impl AsRef<Path>,
        mut command: &str,
        args: &[String],
        extra: &BTreeMap<String, String>,
        token: Option<&CancellationToken>,
    ) -> Result<Command> {
        for (key, value) in extra {
            if !valid_user_env(key, value) {
                bail!("unsafe run environment key {key}");
            }
        }
        let dir = dir.as_ref();
        let boundary = self.resolver.boundary();
        let project = find_project_bounded(dir, boundary.as_deref())?;
        if let Some(project) = project.as_ref().filter(|p| p.mode == "docker") {
            let mut vars = match find_workspace_bounded(dir, boundary.as_deref())? {
                Some(workspace) => workspace.environment()?,
                None => BTreeMap::new(),
            };
            vars.extend(extra.clone());
            return project.docker_command(dir, command, args, &vars, boundary.as_deref(), token);
        }
        self.prepare_project_context(dir, token)?;
        let mut plan = self.plan_project_environment(dir)?;
        validate_component(command)
            .context("run requires a command name (for example go, node or python)")?;
        let mut args = args.to_vec();
        if python_pip_command(command) {
            args.splice(0..0, ["-m".into(), "pip".into()]);
        }
        if python_command(command) {
            command = "python";
        }
        let identity = python_command_name(command);
        let matches_command = |name: &str| {
            if cfg!(windows) {
                identity.eq_ignore_ascii_case(name)
            } else {
                command == name
            }
        };
        let find = |bins: &[String]| {
            find_executable(bins, command).or_else(|| {
                if command == "python" {
                    find_executable(bins, "python3")
                } else {
                    None
                }
            })
        };
        let is_local = project.as_ref().is_some_and(|p| p.mode == "local");
        let commands = detect_commands();
        if is_local {
            for (tool, names) in &commands {
                if names.iter().any(|name| matches_command(name))
                    && !plan.versions.iter().any(|r| r.tool == *tool)
                {
                    bail!("项目未配置 {tool}；先执行 vsm use {tool} <版本> 并在项目环境中安装");
                }
            }
        }
        let mut program = find(&plan.paths);
        for resolved in &plan.versions {
            if commands
                .get(&resolved.tool)
                .into_iter()
                .flatten()
                .any(|name| matches_command(name))
            {
                let tool = &resolved.tool;
                let version = &resolved.version;
                let plugin =
                    get(tool).with_context(|| format!("工具定义 {tool} 已变更，请重试"))?;
                let dirs = match project
                    .as_ref()
                    .filter(|p| p.mode == "local" && tool == "python")
                {
                    Some(project) => vec![project
                        .python_venv_bin(version)
                        .to_string_lossy()
                        .into_owned()],
                    None => {
                        plugin.bin_paths(&self.paths.install_dir(tool, version).to_string_lossy())
                    }
                };
                program = Some(find(&dirs).with_context(|| {
                    format!(
                    "{tool} {version} is missing executable {command}; refusing system fallback"
                )
                })?);
            }
        }
        let program = match program {
            Some(program) => program,
            None => look_path(command)?,
        };
        let label = plan.label();
        for r in plan.versions {
            plan.variables
                .insert(format!("VSM_{}_VERSION", r.tool.to_uppercase()), r.version);
        }
        plan.variables.insert("_VSM_ACTIVE_VERSIONS".into(), label);
        plan.variables.extend(extra.clone());
        let mut cmd = project_command(program, &args)?;
        cmd.current_dir(dir)
            .env_clear()
            .envs(build_env(&plan.paths, &plan.variables));
        Ok(cmd)
    }
}

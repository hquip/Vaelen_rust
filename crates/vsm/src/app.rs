//! Port of `internal/cli/app.go` (piece 11). Entry point `run` is a cross-crate contract.

use std::{env, path::PathBuf, time::Instant};

use anyhow::{Context, Result};
use serde_json::json;
use vsm_core::{
    activator::ExitCodeError, project::paths_for_directory, Activator, Installer, Paths, Registry,
    Resolver,
};
use vsm_logging::{error_message, record, Fields};

use crate::{extra, help};

pub(crate) struct App {
    pub paths: Paths,
    pub reg: Registry,
    pub res: Resolver,
    pub inst: Installer,
    pub act: Activator,
    pub cwd: PathBuf,
}

impl App {
    pub(crate) fn new() -> Result<Self> {
        let paths = Paths::default_paths()?;
        let cwd = env::current_dir().context("无法获取当前目录")?;
        let paths = paths_for_directory(paths, &cwd)?;
        if let Ok(expected) = env::var("VSM_MCP_EXPECT_MODE") {
            if !expected.is_empty() && paths.project_mode != expected {
                anyhow::bail!("project isolation mode changed during MCP operation; retry after checking project status");
            }
        }
        let reg = Registry {
            paths: paths.clone(),
        };
        let res = Resolver {
            paths: paths.clone(),
            registry: reg.clone(),
            ..Resolver::default()
        };
        let inst = Installer {
            paths: paths.clone(),
            ..Installer::default()
        };
        let act = Activator {
            paths: paths.clone(),
            registry: reg.clone(),
            resolver: res.clone(),
            vsm_exe: env::current_exe()
                .map_or_else(|_| String::new(), |exe| exe.to_string_lossy().into_owned()),
            ..Activator::default()
        };
        Ok(Self {
            paths,
            reg,
            res,
            inst,
            act,
            cwd,
        })
    }
}

/// Runs one CLI invocation and returns the process exit code.
pub fn run(args: &[String]) -> i32 {
    let Some((cmd, args)) = args.split_first() else {
        help::print_usage();
        return 1;
    };
    let cmd = help::canonical_command(cmd);
    if cmd == "help" {
        return help::print_command_help(&args.iter().map(String::as_str).collect::<Vec<_>>());
    }
    if let Some(topic) = help::help_topic_for_args(cmd, args) {
        return help::print_command_help(&topic);
    }
    if cmd == "version" {
        println!("vsm {}", vsm_buildinfo::display_version());
        return 0;
    }
    let known = help::known(cmd) && !cmd.contains(' ');
    let mut fields = Fields::from([("command".into(), json!(if known { cmd } else { "unknown" }))]);
    let level = if cmd == "env" { "debug" } else { "info" };
    let start = Instant::now();
    if cmd != "logs" {
        record(level, "cli", "command.started", fields.clone());
    }
    let result = dispatch(cmd, args);
    let code = match &result {
        Ok(code) => *code,
        Err(error) => {
            if let Some(code) = exit_code(error) {
                code
            } else {
                eprintln!("错误: {error:#}");
                1
            }
        }
    };
    if cmd != "logs" {
        fields.insert("exit_code".into(), json!(code));
        fields.insert(
            "duration_ms".into(),
            json!(start.elapsed().as_millis() as u64),
        );
        if let Err(error) = &result {
            fields.insert("error".into(), json!(error_message(Some(error))));
        }
        let (level, event) = if code == 0 {
            (level, "command.completed")
        } else {
            ("error", "command.failed")
        };
        record(level, "cli", event, fields);
    }
    code
}

fn exit_code(error: &anyhow::Error) -> Option<i32> {
    error
        .downcast_ref::<ExitCodeError>()
        .map(ExitCodeError::exit_code)
        .or_else(|| {
            error
                .downcast_ref::<vsm_core::tasks::TaskRunError>()
                .map(vsm_core::tasks::TaskRunError::exit_code)
        })
        .map(|code| code.max(1))
}

fn dispatch(cmd: &str, args: &[String]) -> Result<i32> {
    if cmd == "db" {
        crate::database::database(args)?;
        return Ok(0);
    }
    if cmd == "mcp" {
        crate::mcp::mcp(args)?;
        return Ok(0);
    }
    if cmd == "logs" {
        crate::logs::logs(args)?;
        return Ok(0);
    }
    if cmd == "update" {
        crate::update::update(args)?;
        return Ok(0);
    }
    if cmd == "path-init" && args == ["--command-only"] {
        crate::command_setup::register_command()?;
        return Ok(0);
    }
    let mut app = match App::new() {
        Ok(app) => app,
        Err(error) => {
            if cmd == "env" {
                if let Err(error) = crate::commands::print_environment(args, &Default::default()) {
                    eprintln!("错误: {error:#}");
                }
            }
            return Err(error);
        }
    };
    match cmd {
        "completion" => extra::completion(args)?,
        "install" if args == ["--locked"] => app.use_lock(true)?,
        "install" => app.install(args)?,
        "install-root" => app.install_root(args)?,
        "uninstall" => app.uninstall(args)?,
        "use" => app.use_version(args)?,
        "list" => app.list(args)?,
        "list-all" => app.list_all(args)?,
        "current" => app.current(args)?,
        "which" => app.which(args)?,
        "exec" => app.exec(args)?,
        "reshim" => app.reshim()?,
        "activate" => app.activate(args)?,
        "env" => app.environment(args)?,
        "path-init" => app.path_init(args)?,
        "detect" => app.detect(args)?,
        "project" => app.project(args)?,
        "run" => app.run_project(args)?,
        "lock" => app.lock(args)?,
        "tasks" => app.tasks(args)?,
        "tools" => crate::tools::tools(args)?,
        "adopt" => app.adopt(args)?,
        "mirror" => crate::commands::mirror(args)?,
        "proxy" => crate::commands::proxy(args)?,
        "context" => app.context(args)?,
        "shell" => app.shell(args)?,
        "doctor" => app.doctor(args)?,
        "clean" => app.clean(args)?,
        "size" => app.size(args)?,
        _ => {
            eprintln!("未知命令: {cmd}\n");
            help::print_usage();
            return Ok(1);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_coder_is_detected() {
        let error = anyhow::Error::new(ExitCodeError { code: 42 }).context("ctx");
        assert_eq!(exit_code(&error), Some(42));
    }

    #[test]
    fn version_exits_zero() {
        assert_eq!(super::run(&["--version".to_string()]), 0);
    }
}

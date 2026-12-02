//! Port of `internal/cli/tasks.go` (piece 11).

use anyhow::{bail, Context, Result};
use vsm_core::tasks::{plan_tasks, run_tasks, TaskEvent, TaskOptions};
use vsm_mcpserver::server::CancellationToken;

use crate::{
    app::App,
    extra::{json_flag, print_json},
};

impl App {
    pub(crate) fn tasks(&self, args: &[String]) -> Result<()> {
        let (operation, args) = args
            .split_first()
            .map_or(("list", args), |(cmd, args)| (cmd.as_str(), args));
        if matches!(operation, "list" | "graph") {
            let (names, as_json) = json_flag(args);
            let plan = plan_tasks(&self.cwd, &names)?;
            if as_json {
                return print_json(&plan);
            }
            for task in plan.tasks {
                print!("{:<18} {}", task.name, task.definition.description);
                if !task.definition.depends.is_empty() {
                    print!("  ← {}", task.definition.depends.join(", "));
                }
                println!();
            }
            return Ok(());
        }
        if operation != "run" {
            bail!("用法: vsm tasks list|graph|run <任务> [--jobs N] [--locked] [--no-cache] [--json] [-- 参数]");
        }
        let mut options = TaskOptions::default();
        let mut names = Vec::new();
        let (mut as_json, mut dry) = (false, false);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--" => {
                    options.args = args.cloned().collect();
                    break;
                }
                "--json" => as_json = true,
                "--dry-run" => dry = true,
                "--locked" => options.locked = true,
                "--no-cache" => options.no_cache = true,
                "--jobs" => {
                    options.jobs = args.next().context("--jobs requires 1–16")?.parse()?;
                    if !(1..=16).contains(&options.jobs) {
                        bail!("jobs must be 1..16");
                    }
                }
                _ if arg.starts_with('-') => bail!("unknown task option {arg}"),
                _ => names.push(arg.clone()),
            }
        }
        if names.is_empty() {
            bail!("至少指定一个任务");
        }
        if dry {
            return print_json(&plan_tasks(&self.cwd, &names)?);
        }
        let event = |event: TaskEvent| {
            if event.output.is_empty() {
                eprintln!("[{}] {}", event.task, event.state);
            } else {
                eprint!("[{}] {}", event.task, event.output);
            }
        };
        if !as_json {
            options.on_event = Some(&event);
        }
        let token = interrupt_token()?;
        let (report, result) =
            run_tasks(&token, &self.cwd, std::env::current_exe()?, &names, options);
        if as_json {
            print_json(&report)?;
        }
        result
    }
}

pub(crate) fn interrupt_token() -> Result<CancellationToken> {
    let token = CancellationToken::new();
    let handler = token.clone();
    ctrlc::set_handler(move || handler.cancel())?;
    Ok(token)
}

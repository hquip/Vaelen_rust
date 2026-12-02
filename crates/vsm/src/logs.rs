//! Port of `internal/cli/logs.go` (piece 11).

use anyhow::{bail, Context, Result};
use serde_json::json;
use std::env;
use vsm_logging::{level, local_time, new_operation_id, record, Fields, MAX_TAIL};
use vsm_plugin::registry::get;

use crate::{app::App, commands::unsupported, extra::print_json};

pub(crate) fn logs(args: &[String]) -> Result<()> {
    let store = vsm_logging::default()?;
    if let Some((command, args)) = args
        .split_first()
        .filter(|(command, _)| !command.starts_with("--"))
    {
        match command.as_str() {
            "_capture-cmd" => {
                if let [phase, mode] = args {
                    if matches!(phase.as_str(), "before" | "after")
                        && matches!(mode.as_str(), "ON" | "OFF")
                    {
                        let _ = capture_activation_logs(&[], phase, mode, true);
                    }
                }
            }
            "diagnose" => {
                if args.len() > 1 {
                    bail!("用法: vsm logs diagnose [tool]");
                }
                capture_activation_logs(args, "manual", "", false)?;
            }
            "path" => {
                if !args.is_empty() {
                    bail!("用法: vsm logs path");
                }
                println!("{}", store.directory().display());
            }
            "export" => {
                let [destination] = args else {
                    bail!("用法: vsm logs export <新文件.jsonl>");
                };
                store.export(destination)?;
                println!("日志已导出: {destination}");
            }
            "clear" => {
                if !args.is_empty() {
                    bail!("用法: vsm logs clear");
                }
                store.clear()?;
                println!("已清理 VSM 日志（保留工具、配置和下载缓存）");
            }
            _ => bail!("未知日志子命令；运行 vsm help logs 查看帮助"),
        }
        return Ok(());
    }
    let (mut tail, mut level, mut as_json) = (100, "", false);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--tail" => {
                tail = args
                    .next()
                    .context("--tail 需要条数（1–1000）")?
                    .parse::<isize>()
                    .context("--tail 需要整数（1–1000）")?
            }
            "--level" => level = args.next().context("--level 需要 debug/info/warn/error")?,
            "--json" => as_json = true,
            _ => bail!("用法: vsm logs [--tail 1–1000] [--level debug|info|warn|error] [--json]"),
        }
    }
    let snapshot = store.read(usize::try_from(tail).unwrap_or_default(), level)?;
    if as_json {
        return print_json(&snapshot);
    }
    println!(
        "日志目录: {}\n记录级别: {}\n时间: 本地时区（JSON/导出保留 UTC）",
        snapshot.directory.display(),
        snapshot.level
    );
    if snapshot.entries.is_empty() {
        println!("暂无符合条件的日志");
    }
    for entry in snapshot.entries {
        println!(
            "{} {:<5} {} {} {}",
            local_time(&entry.time),
            entry.level.to_uppercase(),
            entry.component,
            entry.event,
            serde_json::to_string(&entry.fields)?
        );
    }
    Ok(())
}

fn capture_activation_logs(tools: &[String], phase: &str, mode: &str, quiet: bool) -> Result<()> {
    if quiet && level() == "off" {
        return Ok(());
    }
    if !quiet && !matches!(level(), "info" | "debug") {
        bail!(
            "详细诊断需要 VSM_LOG_LEVEL=info 或 debug，当前为 {}",
            level()
        );
    }
    let operation = env::var("VSM_ACTIVATION_OPERATION")
        .ok()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(new_operation_id);
    let scope = if !quiet {
        "current-process"
    } else if env::var("_VSM_CMD_SCOPE").as_deref() == Ok("controlled-cmd") {
        "controlled-cmd"
    } else {
        "cmd-session"
    };
    let fields = Fields::from([
        ("operation_id".into(), json!(operation)),
        ("scope".into(), json!(scope)),
        ("phase".into(), json!(phase)),
    ]);
    let mut started = fields.clone();
    started.extend([
        ("cmd_mode".into(), json!(mode)),
        (
            "directory".into(),
            json!(env::current_dir().unwrap_or_default()),
        ),
        ("cli".into(), json!(env::current_exe().unwrap_or_default())),
        (
            "helper_session".into(),
            json!(env::var("_VSM_CMD_TRACE_ID").unwrap_or_default()),
        ),
    ]);
    record("info", "activation", "capture.started", started);
    let mut app = App::new().inspect_err(|err| {
        let mut failed = fields.clone();
        failed.insert("error".into(), json!(vsm_logging::error_message(Some(err))));
        record("warn", "activation", "capture.failed", failed);
    })?;
    app.act.trace_id.clone_from(&operation);
    for tool in tools {
        if get(tool).is_none() {
            return Err(unsupported(tool));
        }
    }
    app.act
        .log_activation_snapshot(scope, phase, mode, &app.cwd, tools);
    let mut completed = fields;
    completed.insert(
        "helper_session".into(),
        json!(env::var("_VSM_CMD_TRACE_ID").unwrap_or_default()),
    );
    record("info", "activation", "capture.completed", completed);
    if !quiet {
        let store = vsm_logging::default()?;
        let snapshot = store.read(MAX_TAIL, "").context("读取刚写入的诊断失败")?;
        if !snapshot.entries.iter().any(|entry| {
            entry.event == "capture.completed"
                && entry
                    .fields
                    .get("operation_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(operation.as_str())
        }) {
            bail!(
                "诊断未写入日志，请检查 {} 的权限和可用空间",
                store.directory().display()
            );
        }
        println!("当前终端诊断已记录，编号: {operation}");
        println!("日志目录: {}", store.directory().display());
        println!("运行 vsm logs export <新文件.jsonl>，或在 GUI 日志窗口导出。");
    }
    Ok(())
}

//! Port of `internal/cli/database.go` (piece 11).

use std::{
    io::{self, Write},
    sync::Arc,
    time::Duration,
};

use anyhow::{bail, Context, Result};
use serde_json::json;
use vsm_core::Paths;
use vsm_database::{engines, Context as DatabaseContext, Manager, Request, Status};

use crate::extra::{json_flag, print_json};

pub(crate) fn database(args: &[String]) -> Result<()> {
    let (command, args) = args.split_first().context(
        "用法: vsm db use|switch|start|stop|list|logs|connection|exec（查看 vsm help db）",
    )?;
    if command == "engines" {
        if !args.is_empty() {
            bail!("用法: vsm db engines");
        }
        return print_json(&engines());
    }
    let mut manager = Manager::new(Paths::default_paths()?);
    let ctx = DatabaseContext::background()
        .with_token(crate::tasks::interrupt_token()?)
        .with_timeout(Duration::from_secs(8 * 60));
    let (rest, as_json) = json_flag(args);
    if !as_json {
        manager.progress = Some(Arc::new(|text| eprintln!("{text}")));
    }
    match command.as_str() {
        "use" => {
            let [engine, version, rest @ ..] = rest.as_slice() else {
                bail!("用法: vsm db use <postgres|mysql|mariadb|redis|valkey> <版本> [--name 名称] [--backend docker|native] [--port 端口]");
            };
            let mut request = Request {
                engine: engine.clone(),
                version: version.clone(),
                backend: "docker".into(),
                ..Default::default()
            };
            let mut args = rest.iter();
            while let Some(option) = args.next() {
                let value = args.next().with_context(|| format!("{option} 缺少值"))?;
                match option.as_str() {
                    "--name" => request.name.clone_from(value),
                    "--backend" => request.backend.clone_from(value),
                    "--port" => request.port = value.parse().context("无效端口")?,
                    _ => bail!("未知数据库参数 {option}"),
                }
            }
            show(manager.use_(&ctx, request)?, as_json)
        }
        "switch" => {
            let [name, version] = rest.as_slice() else {
                bail!("用法: vsm db switch <实例名> <版本>");
            };
            show(manager.switch(&ctx, name, version)?, as_json)
        }
        "start" | "stop" => {
            let [name] = rest.as_slice() else {
                bail!("用法: vsm db {command} <实例名>");
            };
            let status = if command == "start" {
                manager.start(&ctx, name)?
            } else {
                manager.stop(&ctx, name)?
            };
            show(status, as_json)
        }
        "list" | "status" => {
            if !rest.is_empty() {
                bail!("用法: vsm db list [--json]");
            }
            let list = manager.list(&ctx)?;
            if as_json {
                return print_json(&list);
            }
            if list.is_empty() {
                println!("没有数据库实例；使用 vsm db use postgres 17 --name dev");
            }
            for instance in list {
                show(instance, false)?;
            }
            Ok(())
        }
        "versions" => {
            let [engine] = rest.as_slice() else {
                bail!("用法: vsm db versions <数据库类型>");
            };
            let versions = manager.native_versions(engine)?;
            if as_json {
                return print_json(&versions);
            }
            println!("{}", versions.join("\n"));
            Ok(())
        }
        "logs" => {
            let [name] = rest.as_slice() else {
                bail!("用法: vsm db logs <实例名>");
            };
            let text = manager.logs(&ctx, name)?;
            if as_json {
                return print_json(&json!({"logs":text}));
            }
            io::stdout().write_all(text.as_bytes())?;
            Ok(())
        }
        "connection" => {
            let [name] = rest.as_slice() else {
                bail!("用法: vsm db connection <实例名> [--json]（包含密码）");
            };
            let connection = manager.connection(name)?;
            if as_json {
                return print_json(&connection);
            }
            if let Some(warning) = &connection.warning {
                eprintln!("警告: {warning}");
            }
            println!("{}", connection.uri);
            Ok(())
        }
        "exec" => {
            let [name, sep, args @ ..] = args else {
                bail!("用法: vsm db exec <实例名> -- <客户端参数>");
            };
            if sep != "--" || args.is_empty() {
                bail!("用法: vsm db exec <实例名> -- <客户端参数>");
            }
            let text = manager.exec(&ctx, name, args)?;
            io::stdout().write_all(text.as_bytes())?;
            Ok(())
        }
        _ => bail!("未知 db 子命令: {command}"),
    }
}

fn show(status: Status, as_json: bool) -> Result<()> {
    if as_json {
        return print_json(&status);
    }
    let state = if !status.error.is_empty() {
        "状态待检查"
    } else if status.running {
        "运行中"
    } else {
        "已停止"
    };
    let instance = status.instance;
    let mut version = instance.version.clone();
    if let Some(actual) = instance
        .versions
        .get(&instance.version)
        .filter(|entry| !entry.actual_version.is_empty())
    {
        version.push_str(&format!("（实际 {}）", actual.actual_version));
    }
    println!(
        "{} · {} {version} · {} · {state}\n地址: 127.0.0.1:{}\n数据: {}",
        instance.name, instance.engine, instance.backend, instance.port, status.data_location
    );
    if !status.error.is_empty() {
        println!("提示: {}", status.error);
    }
    Ok(())
}

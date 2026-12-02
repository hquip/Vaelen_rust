//! Port of `internal/cli/update.go` (piece 11).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::{extra::print_json, update_progress::update_progress_printer};

pub(crate) fn update(args: &[String]) -> Result<()> {
    let (mut check, mut as_json, mut gui, mut version) = (false, false, false, "");
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--check" => check = true,
            "--json" => as_json = true,
            "--gui" => gui = true,
            "--version" => version = args.next().context("--version 需要版本号")?,
            _ => bail!("用法: vsm update [--check] [--version <版本>] [--gui] [--json]"),
        }
    }
    let ctx = vsm_updater::Context::with_timeout(Duration::from_secs(600));
    let mut client = vsm_updater::new();
    if !as_json && !check {
        client = client.with_progress(update_progress_printer(std::io::stderr()));
    }
    let info = client.check(&ctx, &vsm_buildinfo::display_version(), version)?;
    if check {
        if as_json {
            return print_json(&info);
        }
        println!(
            "当前版本: {}\nGitHub 最新版本: {}\n{}",
            info.current, info.latest, info.url
        );
        if info.available {
            println!("可用 vsm update 更新；同步相邻 GUI 可加 --gui");
        }
    } else if !info.available {
        if as_json {
            return print_json(
                &json!({"updated":false, "current":info.current, "latest":info.latest}),
            );
        }
        println!(
            "当前 {} 已不低于目标 {}，无需更新。",
            info.current, info.latest
        );
    } else {
        let result = client.apply(&ctx, &info, &std::env::current_exe()?, gui)?;
        if as_json {
            return print_json(&result);
        }
        println!("已更新到 {}。下次启动使用新版本。", result.version);
        for path in result.updated {
            println!("  {}", path.display());
        }
        for path in result.backups {
            println!("旧程序备份（退出后可删除）: {}", path.display());
        }
    }
    Ok(())
}

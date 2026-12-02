//! Port of `internal/cli/command_setup.go` (piece 11).

use anyhow::Result;
use vsm_core::{Activator, Paths};

pub(crate) fn register_command() -> Result<()> {
    let act = Activator {
        paths: Paths::default_paths()?,
        vsm_exe: std::env::current_exe()?.to_string_lossy().into_owned(),
        trace_id: vsm_logging::new_operation_id(),
        ..Activator::default()
    };
    let result = act.register_windows_command()?;
    println!("vsm 命令已注册（{}）: {}", result.status, result.shims);
    println!(
        "新 cmd 自动加载；尚未加载的已有 cmd 执行一次: {}",
        result.current_cmd
    );
    Ok(())
}

#[cfg(windows)]
pub(crate) fn initialize_windows(app: &mut crate::app::App, args: &[String]) -> Result<()> {
    use anyhow::{bail, Context};
    use vsm_core::{
        cmd_profile::{cmd_activation_command, persist_cmd_hook},
        powershell_profile::{persist_powershell_hooks, powershell_activation_command},
        shellenv::persist_shims_path,
    };
    app.act.trace_id = vsm_logging::new_operation_id();
    app.act
        .log_activation_snapshot("cli-process", "before-path-init", "", &app.cwd, &[]);
    let shims = app.paths.shims();
    let status = persist_shims_path(&shims.to_string_lossy(), &app.act.trace_id)?;
    println!("用户 PATH（{status}）: {}", shims.display());
    if args.is_empty() || args[0] == "cmd" {
        persist_cmd_hook(&app.paths.root, &app.act.trace_id)
            .context("用户 PATH 已写入，但 cmd 自动激活失败")?;
        println!(
            "已配置 cmd 用户启动钩子；新开 cmd 自动生效，已有 cmd 执行: {}",
            cmd_activation_command(&app.paths.root)?
        );
        let check = app
            .act
            .verify_cmd_activation(&app.cwd)
            .context("cmd 启动配置已写入，但验证失败")?;
        for row in check.tools {
            println!(
                "cmd 激活验证 {} {}: {} -> {}",
                row.tool, row.version, row.command, row.executable
            );
            if !row.error.is_empty() {
                println!("提示: {}", row.error);
            }
        }
        if !check.passed {
            bail!("cmd 启动配置已写入，但部分工具未通过验证");
        }
    }
    if args.is_empty() || args[0] != "cmd" {
        let profiles = persist_powershell_hooks(&app.act.vsm_exe)
            .context("用户 PATH 已写入，但 PowerShell 激活配置失败")?;
        for path in profiles.paths {
            println!("已配置 PowerShell 启动钩子: {}", path.display());
        }
        for warning in profiles.warnings {
            println!("提示: {warning}");
        }
        println!(
            "请新开 PowerShell；已有终端执行: {}",
            powershell_activation_command(&app.act.vsm_exe)
        );
    }
    println!("启动钩子会把 VSM 放在系统命令之前。已有终端需执行激活命令或重新打开；cmd /D 会跳过启动钩子。");
    Ok(())
}

//! Port of `internal/cli/commands.go`.

use std::{collections::BTreeMap, fmt::Write, fs, path::Path};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::json;
use vsm_config::toolversions::{write_file_atomic, write_private_file_atomic, ToolVersions};
use vsm_core::{
    detect::{detect_env_vars, detect_system},
    env_state::switch_notice_script,
    installer::DockerHostInstallError,
    lockfile::resolve_tool_version,
    shellenv::{env_script, hook_script, vsm_command},
    versions::compare_versions,
    workspace::{find_workspace, set_project_version},
    EnvironmentPlan, Paths,
};
use vsm_plugin::{
    host_guides::guide,
    registry::{detect_commands, get, names},
};

use crate::{
    app::App,
    extra::{json_flag, print_json},
};

pub(crate) fn unsupported(tool: &str) -> anyhow::Error {
    if let Some(guide) = guide(tool) {
        anyhow!("{} 是宿主接入或工具接入指引，不支持独立版本切换；运行 vsm tools info {} 查看要求与步骤", guide.name, guide.id)
    } else {
        anyhow!("不支持的工具: {tool}（可用: {}）", names().join(", "))
    }
}

impl App {
    pub(crate) fn install(&self, args: &[String]) -> Result<()> {
        if self.paths.project_mode == "docker" {
            return Err(DockerHostInstallError.into());
        }
        let mut rest = Vec::new();
        let mut custom = "";
        let mut installer = self.inst.clone();
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--require-checksum" => installer.require_checksum = true,
                "--path" | "-p" => {
                    custom = args.next().context(
                        r"--path 需要指定目录，例如: vsm install go 1.22.0 --path D:\sdk",
                    )?
                }
                _ => rest.push(arg),
            }
        }
        const USAGE: &str = "用法: vsm install <tool> [version] [--path <安装目录>]";
        let Some(tool) = rest.first() else {
            bail!("{USAGE}")
        };
        if rest.len() > 2 {
            bail!("参数过多: {}（{USAGE}）", rest[2..].join(" "));
        }
        let plugin = get(tool).ok_or_else(|| unsupported(tool))?;
        let spec = rest.get(1).copied().unwrap_or("latest");
        let custom_dir = if custom.is_empty() {
            String::new()
        } else {
            self.cwd
                .join(Path::new(custom))
                .to_string_lossy()
                .into_owned()
        };
        let normalized = self.paths.normalize_install_base(tool, &custom_dir)?;
        let version = resolve_tool_version(&*plugin, spec)?;
        println!("安装 {tool} {version} ...");
        installer.install(
            &*plugin,
            &version,
            &normalized
                .as_deref()
                .unwrap_or_else(|| Path::new(""))
                .to_string_lossy(),
            Some(&|msg| println!("  {msg}")),
        )?;
        self.act.generate_shims()?;
        println!("完成。可用 `vsm use {tool} {version}` 设为当前版本。");
        Ok(())
    }

    pub(crate) fn install_root(&self, args: &[String]) -> Result<()> {
        if !args.is_empty() && matches!(self.paths.project_mode.as_str(), "local" | "docker") {
            bail!("项目环境固定使用 .vsm/env/installs，不修改全局安装根目录");
        }
        match args {
            [] => {
                println!("当前安装根目录: {}", self.paths.installs().display());
                println!("修改: vsm install-root <目录>   恢复默认: vsm install-root default");
            }
            [dir] => {
                let next = self
                    .paths
                    .set_install_root(if dir == "default" { "" } else { dir })?;
                println!("当前安装根目录: {}", next.installs().display());
            }
            _ => bail!("用法: vsm install-root [目录|default]"),
        }
        Ok(())
    }

    pub(crate) fn uninstall(&self, args: &[String]) -> Result<()> {
        const USAGE: &str = "用法: vsm uninstall <tool> <version>";
        let [tool, version] = args else {
            if args.len() > 2 {
                bail!("参数过多: {}（{USAGE}）", args[2..].join(" "));
            }
            bail!("{USAGE}");
        };
        let _guard = vsm_database::guard_uninstall(&self.paths, tool, version)?;
        self.inst.uninstall(tool, version)?;
        if let Err(err) = self.act.generate_shims() {
            eprintln!("警告: 重新生成 shim 失败: {err:#}");
        }
        println!("已卸载 {tool} {version}");
        Ok(())
    }

    pub(crate) fn use_version(&mut self, args: &[String]) -> Result<()> {
        let mut global = false;
        let mut parsing = true;
        let mut rest = Vec::new();
        for arg in args.iter().map(String::as_str) {
            match arg {
                "--" if parsing => parsing = false,
                "-g" | "--global" if parsing => global = true,
                _ => rest.push(arg),
            }
        }
        const USAGE: &str = "用法: vsm use [-g] <tool> <version>";
        let [tool, version] = rest.as_slice() else {
            if rest.len() > 2 {
                bail!("参数过多: {}（{USAGE}）", rest[2..].join(" "));
            }
            bail!("{USAGE}");
        };
        let (tool, version) = (tool.trim(), version.trim());
        if get(tool).is_none() {
            return Err(unsupported(tool));
        }
        if version.is_empty() {
            bail!("版本号不能为空（{USAGE}）");
        }
        if version.contains([' ', '\t', '\r', '\n', '\0']) {
            bail!("版本号不能包含空格: {version:?}");
        }
        let target = if global {
            if self.paths.project_mode == "local" {
                bail!("隔离项目请用 vsm use 设置项目版本，不使用 --global");
            }
            self.paths.ensure_dirs()?;
            self.paths.global_tool_versions()
        } else {
            if find_workspace(&self.cwd)?.is_some_and(|workspace| workspace.root == self.cwd) {
                set_project_version(&self.cwd, tool, version)?;
                println!("已设置 {tool} = {version}（vsm.json）");
                return Ok(());
            }
            self.cwd.join(".tool-versions")
        };
        let mut tv = ToolVersions::load_or_new(&target)?;
        if !tv.warnings().is_empty() {
            eprintln!(
                "提示: {} 中有 {} 行缺少版本号，已跳过: {}",
                target.display(),
                tv.warnings().len(),
                tv.warnings().join(", ")
            );
        }
        let tools = [tool.to_owned()];
        if global {
            self.act.trace_id = vsm_logging::new_operation_id();
            self.act.log_activation_snapshot(
                "cli-process",
                "before-global-save",
                "",
                &self.cwd,
                &tools,
            );
            self.act.set_global_version(tool, version)?;
        } else {
            tv.set(tool, version);
            tv.save(&target)?;
        }
        println!("已设置 {tool} = {version} （{}）", target.display());
        if global {
            self.act.log_activation_snapshot(
                "cli-process",
                "after-global-save",
                "",
                &self.cwd,
                &tools,
            );
            for warning in self.act.activation_status(tool, &self.cwd).warnings {
                println!("提示: {warning}");
            }
        }
        if self.res.resolve(tool, &self.cwd).version.is_empty() {
            println!(
                "提示: 未找到已安装且匹配 {version:?} 的版本，运行 `vsm install {tool} {version}`"
            );
        }
        Ok(())
    }

    pub(crate) fn list(&self, args: &[String]) -> Result<()> {
        let (args, as_json) = json_flag(args);
        let tools = if let Some(tool) = args.first() {
            if get(tool).is_none() {
                return Err(unsupported(tool));
            }
            vec![tool.to_string()]
        } else {
            names()
        };
        let mut items = Vec::new();
        for tool in tools {
            let mut installed = self
                .reg
                .installed(&tool)
                .with_context(|| format!("读取 {tool} 的已安装版本失败"))?;
            installed.sort_by(|a, b| compare_versions(b, a));
            let current = self.res.resolve(&tool, &self.cwd).version;
            items.push((tool, current, installed));
        }
        if as_json {
            return print_json(&items.iter().map(|(tool, current, installed)| json!({"tool":tool,"current":current,"installed":installed})).collect::<Vec<_>>());
        }
        for (tool, current, installed) in items {
            println!("{tool}:");
            if installed.is_empty() {
                println!("    (无已安装版本)");
            }
            for version in installed {
                let marker = if version == current { '*' } else { ' ' };
                println!("  {marker} {version}");
            }
        }
        Ok(())
    }

    pub(crate) fn list_all(&self, args: &[String]) -> Result<()> {
        let (args, as_json) = json_flag(args);
        let tool = args.first().context("用法: vsm list-all <tool> [--json]")?;
        let versions = get(tool).ok_or_else(|| unsupported(tool))?.list_all()?;
        if as_json {
            return print_json(&versions);
        }
        for version in versions {
            println!("{version}");
        }
        Ok(())
    }

    pub(crate) fn current(&self, args: &[String]) -> Result<()> {
        let (args, as_json) = json_flag(args);
        if args.iter().any(|arg| arg != "--all") {
            bail!("用法: vsm current [--all] [--json]");
        }
        let all = !args.is_empty();
        let mut output = Vec::new();
        for tool in names() {
            let r = self.res.resolve(&tool, &self.cwd);
            if !r.error.is_empty() {
                bail!("{tool}: {}", r.error);
            }
            if as_json {
                let mut installed = self.reg.installed(&tool)?;
                installed.sort_by(|a, b| compare_versions(b, a));
                if all || !r.spec.is_empty() {
                    output.push(json!({"tool":tool, "current":r.version, "spec":r.spec, "source":r.source, "installed":installed}));
                }
            } else if !r.spec.is_empty() {
                let status = if r.version.is_empty() {
                    format!("(要求 {}, 未安装)", r.spec)
                } else {
                    r.version
                };
                println!(
                    "{:<6}  {:<22}  <- {}",
                    crate::color::colorize("36", &tool),
                    crate::color::colorize("32", &status),
                    r.source
                );
            } else if all {
                println!("{tool:<6}  -");
            }
        }
        if as_json {
            print_json(&output)?;
        }
        Ok(())
    }

    pub(crate) fn which(&self, args: &[String]) -> Result<()> {
        let tool = args.first().context("用法: vsm which <tool>")?;
        println!("{}", self.act.which(tool, &self.cwd)?.display());
        Ok(())
    }

    pub(crate) fn exec(&self, args: &[String]) -> Result<()> {
        let (tool, args) = args
            .split_first()
            .context("用法: vsm exec <tool> [args...]  或  vsm exec <tool> -- <cmd> [args...]")?;
        let (command, args) = if args.first().is_some_and(|arg| arg == "--") {
            args[1..]
                .split_first()
                .context("-- 之后需要指定要执行的命令")?
        } else {
            (tool, args)
        };
        self.act.run(tool, &self.cwd, command, args)
    }

    pub(crate) fn reshim(&self) -> Result<()> {
        self.act.generate_shims()?;
        println!("已重新生成 shim: {}", self.paths.shims().display());
        Ok(())
    }

    pub(crate) fn activate(&self, args: &[String]) -> Result<()> {
        let shell = args.first().map_or("bash", String::as_str);
        println!(
            "{}",
            hook_script(
                shell,
                &self.paths.shims().to_string_lossy(),
                &vsm_command(&self.act.vsm_exe)
            )?
        );
        Ok(())
    }

    pub(crate) fn environment(&self, args: &[String]) -> Result<()> {
        let plan = self.act.plan_environment(&self.cwd);
        print_environment(args, plan.as_ref().unwrap_or(&EnvironmentPlan::default()))?;
        plan.map(|_| ())
    }

    pub(crate) fn path_init(&mut self, args: &[String]) -> Result<()> {
        if args.len() > 1 {
            bail!("用法: vsm path-init [shell]");
        }
        if cfg!(windows)
            && args
                .first()
                .is_some_and(|arg| !matches!(arg.as_str(), "powershell" | "pwsh" | "cmd"))
        {
            bail!(
                "Windows 自动配置支持 powershell / pwsh / cmd；其它终端请使用 vsm activate <shell>"
            );
        }
        if matches!(self.paths.project_mode.as_str(), "local" | "docker") {
            bail!("隔离项目使用 vsm run 或现有 shell hook，不把项目目录持久写入系统 PATH");
        }
        self.paths.ensure_dirs()?;
        self.act.generate_shims()?;
        #[cfg(windows)]
        {
            crate::command_setup::initialize_windows(self, args)
        }
        #[cfg(not(windows))]
        {
            use vsm_core::shellenv::{default_shell, persist_shell_hook};
            let shell = args.first().map_or(default_shell(), String::as_str);
            let (rc, status) = persist_shell_hook(shell, &vsm_command(&self.act.vsm_exe))?;
            let rc = rc.display();
            if status == "added" {
                println!("已写入 {rc}");
                println!("新开终端即生效（或执行 `source {rc}` 立即生效）。");
            } else {
                println!("{rc} 中已配置 vsm，无需重复写入。");
            }
            Ok(())
        }
    }

    pub(crate) fn detect(&self, args: &[String]) -> Result<()> {
        let (_, as_json) = json_flag(args);
        let mut runtimes = detect_system(&detect_commands(), &self.paths.shims().to_string_lossy());
        runtimes.sort_by(|a, b| {
            a.tool
                .cmp(&b.tool)
                .then_with(|| compare_versions(&b.version, &a.version))
        });
        let env = detect_env_vars();
        if as_json {
            return print_json(&json!({"runtimes":runtimes,"env":env}));
        }
        println!("系统 PATH 中检测到的语言运行时:");
        if runtimes.is_empty() {
            println!("  (未检测到)");
        }
        for runtime in runtimes {
            let version = if runtime.version.is_empty() {
                "?"
            } else {
                &runtime.version
            };
            println!("  {:<8} {version:<14} {}", runtime.tool, runtime.path);
            if !runtime.managed_version.is_empty() {
                println!(
                    "    {}；管理标识: {}",
                    runtime.environment, runtime.managed_version
                );
            }
            if !runtime.version_error.is_empty() {
                println!("    版本读取失败: {}", runtime.version_error);
            }
        }
        if !env.is_empty() {
            println!("\n相关环境变量:");
            for (key, value) in env {
                println!("  {key:<12} {value}");
            }
        }
        Ok(())
    }

    pub(crate) fn adopt(&self, args: &[String]) -> Result<()> {
        let tool = args
            .first()
            .context("用法: vsm adopt <tool> [version] [可执行路径]  或  vsm adopt --all")?;
        let shims = self.paths.shims();
        if matches!(tool.as_str(), "--all" | "-a") {
            if args.len() != 1 {
                bail!("用法: vsm adopt --all");
            }
            let mut count = 0;
            for item in detect_system(&detect_commands(), &shims.to_string_lossy()) {
                let version = item.registry_version();
                let Some(plugin) = get(&item.tool) else {
                    continue;
                };
                if item.version.is_empty() || self.reg.is_installed(&item.tool, version) {
                    continue;
                }
                match self.inst.adopt(&*plugin, version, &item.path) {
                    Ok(()) => {
                        println!("  纳管 {} {version}", item.tool);
                        count += 1;
                    }
                    Err(error) => println!("  跳过 {} {version}：{error:#}", item.tool),
                }
            }
            self.refresh_shims();
            println!("共纳管 {count} 个版本");
            return Ok(());
        }
        let plugin = get(tool).ok_or_else(|| unsupported(tool))?;
        if args.get(1).is_some_and(|arg| arg.starts_with("--")) {
            let (mut path, mut alias) = ("", "");
            let mut args = args[1..].iter().map(String::as_str);
            while let Some(option) = args.next() {
                let value = args
                    .next()
                    .context("用法: vsm adopt <tool> --path <目录或可执行文件> [--name <标识>]")?;
                match option {
                    "--path" => path = value,
                    "--name" => alias = value,
                    _ => bail!("未知选项: {option}"),
                }
            }
            if path.is_empty() {
                bail!("缺少 --path");
            }
            let item = self.inst.adopt_path(tool, path, alias)?;
            self.act
                .generate_shims()
                .context("已纳管，但重建 shim 失败")?;
            println!(
                "已纳管 {tool} {}（版本 {}）\n  -> {}",
                item.registry_version(),
                item.version,
                item.path
            );
            if item.version_origin == "label" {
                println!("版本标识由用户提供；VSM 未自动读取或核验软件版本。");
            }
            return Ok(());
        }
        if args.len() > 3 {
            bail!("用法: vsm adopt <tool> [version] [可执行路径]");
        }
        let mut version = args.get(1).cloned().unwrap_or_default();
        let mut path = args.get(2).cloned().unwrap_or_default();
        if path.is_empty() {
            let names = detect_commands()
                .remove(tool)
                .unwrap_or_else(|| vec![tool.clone()]);
            let found = detect_system(
                &BTreeMap::from([(tool.clone(), names)]),
                &shims.to_string_lossy(),
            );
            if found.is_empty() {
                bail!("系统中未检测到 {tool}；可显式提供：vsm adopt {tool} <version> <可执行路径>");
            }
            if !version.is_empty() {
                path = found
                    .iter()
                    .rev()
                    .find(|item| item.registry_version() == version)
                    .with_context(|| format!("系统检测中没有 {tool} {version}"))?
                    .path
                    .clone();
            } else if let [item] = found.as_slice() {
                version = item.registry_version().into();
                path = item.path.clone();
            } else {
                let mut error =
                    format!("检测到多个 {tool} 版本，请指定其一：vsm adopt {tool} <version>");
                for item in found {
                    write!(
                        error,
                        "\n  {:<12} {} {}",
                        item.registry_version(),
                        item.environment,
                        item.path
                    )?;
                }
                bail!("{error}");
            }
        }
        self.inst.adopt(&*plugin, &version, &path)?;
        self.refresh_shims();
        println!("已纳管 {tool} {version}\n  -> {path}");
        Ok(())
    }

    fn refresh_shims(&self) {
        if let Err(err) = self.act.generate_shims() {
            eprintln!("警告: 重新生成 shim 失败: {err:#}");
        }
    }
}

pub(crate) fn mirror(args: &[String]) -> Result<()> {
    use vsm_plugin::mirror::{custom_mirrors, mirror_mode, validate_mirror};
    let (rest, as_json) = json_flag(args);
    if rest.is_empty() || rest == ["list"] {
        let custom = custom_mirrors()?;
        let mode = mirror_mode();
        let mode = if mode.is_empty() { "auto" } else { &mode };
        if as_json {
            return print_json(&json!({"mode":mode,"sources":custom}));
        }
        println!("当前镜像模式: {mode}");
        for name in ["go", "node", "java", "npm", "github", "github-api"] {
            if let Some(url) = custom.get(name).filter(|url| !url.is_empty()) {
                println!("  {name} = {url}");
            }
        }
        println!("设置: vsm mirror auto|cn|off；自定义: vsm mirror set <go|node|java|npm|github|github-api> <URL>");
        return Ok(());
    }
    let verb = rest[0].as_str();
    if matches!(verb, "set" | "unset") {
        let mut custom = custom_mirrors()?;
        let source = match rest.as_slice() {
            [_, source, url] if verb == "set" => {
                validate_mirror(source, url)?;
                custom.insert(source.clone(), url.clone());
                source
            }
            [_, source] if verb == "unset" => {
                validate_mirror(source, "https://example.com/")?;
                custom.remove(source);
                source
            }
            _ => bail!("用法: vsm mirror set <源> <URL> | unset <源>"),
        };
        let root = Paths::default_paths()?.root;
        fs::create_dir_all(&root)?;
        let mut data = serde_json::to_vec_pretty(&custom)?;
        data.push(b'\n');
        write_file_atomic(root.join("mirror-sources.json"), &data, 0o644)?;
        if verb == "set" && mirror_mode() != "cn" {
            write_file_atomic(root.join("mirror"), b"custom\n", 0o644)?;
        }
        if as_json {
            return print_json(&custom);
        }
        println!("已更新镜像源: {source}");
    } else {
        if rest.len() != 1 {
            bail!("用法: vsm mirror [auto|cn|off|custom] | set <源> <URL> | unset <源> | list [--json]");
        }
        let mode = verb.to_lowercase();
        if !matches!(mode.as_str(), "auto" | "cn" | "off" | "custom") {
            bail!("不支持的镜像: {mode}（可选 auto / cn / off / custom）");
        }
        let root = Paths::default_paths()?.root;
        fs::create_dir_all(&root)?;
        write_file_atomic(root.join("mirror"), format!("{mode}\n").as_bytes(), 0o644)?;
        println!("已设置下载镜像: {mode}");
    }
    Ok(())
}

pub(crate) fn proxy(args: &[String]) -> Result<()> {
    use vsm_netcfg::proxy::{describe, normalize, system_proxy_env};
    let (args, as_json) = json_flag(args);
    if as_json {
        if !args.is_empty() {
            bail!("vsm proxy --json 仅用于查看配置");
        }
        let (value, source) = describe();
        return print_json(&json!({"value":value,"source":source}));
    }
    let root = Paths::default_paths()?.root;
    let path = root.join("proxy");
    if args.is_empty() {
        let (value, source) = describe();
        if value.is_empty() {
            println!("当前代理: 自动检测（代理环境变量、系统本机代理、常见本机端口）");
            let proxy = system_proxy_env();
            if !proxy.is_empty() {
                println!("  系统环境变量代理: {proxy}");
            }
        } else if value.eq_ignore_ascii_case("off") {
            println!("当前代理: 已禁用（强制直连）  <- {source}");
        } else {
            println!("当前代理: {value}  <- {source}");
        }
        println!("用法:\n  vsm proxy <url>     设置代理，如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080\n  vsm proxy off       强制直连（忽略系统环境变量）\n  vsm proxy system    自动检测代理（默认）");
        return Ok(());
    }
    if args.len() != 1 {
        bail!("用法: vsm proxy [url|off|system] | --json");
    }
    let stored = normalize(&args[0])?;
    fs::create_dir_all(root)?;
    if stored.is_empty() {
        if let Err(error) = fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(error).context("清除代理设置失败");
            }
        }
        println!("已恢复代理自动检测（环境变量、系统本机代理与常见端口）");
    } else {
        write_private_file_atomic(path, format!("{stored}\n").as_bytes())?;
        if stored == "off" {
            println!("已禁用代理（强制直连）");
        } else {
            println!("已设置代理: {stored}");
        }
    }
    Ok(())
}

pub(crate) fn print_environment(args: &[String], plan: &EnvironmentPlan) -> Result<()> {
    if args.len() > 1 {
        bail!("用法: vsm env [shell]");
    }
    let shell = args.first().map_or("bash", String::as_str);
    let script = env_script(shell, &plan.paths, &plan.variables)?;
    let notice = switch_notice_script(shell, &plan.label())?;
    print!("{script}{notice}");
    Ok(())
}

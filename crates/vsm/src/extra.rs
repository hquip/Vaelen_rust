//! Port of `internal/cli/extra.go`.

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::json;
use vsm_config::ToolVersions;
use vsm_core::{installer::install_target, safety::clean_path};
use vsm_plugin::registry::names;

use crate::app::App;

pub(crate) fn json_flag(args: &[String]) -> (Vec<String>, bool) {
    let mut enabled = false;
    let args = args
        .iter()
        .filter(|arg| {
            if *arg == "--json" {
                enabled = true;
                false
            } else {
                true
            }
        })
        .cloned()
        .collect();
    (args, enabled)
}

pub(crate) fn print_json(value: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[derive(Serialize)]
struct DoctorIssue {
    level: &'static str,
    title: String,
    detail: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    fix: &'static str,
}

#[derive(Serialize)]
struct SizeRow {
    tool: String,
    version: String,
    path: PathBuf,
    bytes: u64,
    adopted: bool,
}

impl App {
    pub(crate) fn doctor(&self, args: &[String]) -> Result<()> {
        let (_, as_json) = json_flag(args);
        let mut issues = Vec::new();
        let mut add = |level, title, detail, fix| {
            issues.push(DoctorIssue {
                level,
                title,
                detail,
                fix,
            })
        };
        let installs = self.paths.installs();
        let shims = self.paths.shims();
        add(
            "ok",
            "数据目录".into(),
            self.paths.root.display().to_string(),
            "",
        );
        if let Err(error) = self.paths.ensure_dirs() {
            add(
                "error",
                "数据目录不可写".into(),
                error.to_string(),
                "检查目录权限，或用 VSM_HOME 指向其它位置",
            );
        }
        add(
            "ok",
            "安装根目录".into(),
            installs.display().to_string(),
            "",
        );
        let known = |tool: &str| vsm_plugin::registry::get(tool).is_some();
        let tools = self.reg.tools();
        let managed: Vec<_> = tools
            .iter()
            .flatten()
            .filter(|tool| {
                known(tool)
                    && self
                        .reg
                        .installed(tool)
                        .is_ok_and(|versions| !versions.is_empty())
            })
            .collect();
        let path: Vec<_> = env::var_os("PATH")
            .filter(|path| !path.is_empty())
            .map(|path| env::split_paths(&path).collect())
            .unwrap_or_default();
        if let Some(index) = path
            .iter()
            .position(|dir| path_key(dir) == path_key(&shims))
        {
            let ahead: Vec<_> = path[..index]
                .iter()
                .flat_map(|dir| {
                    managed
                        .iter()
                        .filter(|tool| {
                            ["", ".exe", ".cmd"]
                                .iter()
                                .any(|ext| dir.join(format!("{tool}{ext}")).is_file())
                        })
                        .map(|tool| dir.join(tool).display().to_string())
                })
                .collect();
            if ahead.is_empty() {
                add(
                    "ok",
                    "shims 在 PATH 中".into(),
                    format!("位置 #{}: {}", index + 1, shims.display()),
                    "",
                );
            } else {
                add("warn", "PATH 中有同名命令排在 vsm shims 之前".into(), format!("vsm 选好的版本会被它们抢占：{}", ahead.join(", ")), "运行 `vsm path-init` 配置 cmd / PowerShell 自动激活；已加载 VSM 的终端后续全局切换无需重开");
            }
        } else {
            add("warn", "shims 不在 PATH 中".into(), shims.display().to_string(), "运行 `vsm path-init`（Windows 配置用户 PATH 和 cmd / PowerShell 钩子；macOS/Linux 写入 shell 配置），未激活的已有终端加载一次激活命令");
        }
        let mut seen = HashMap::new();
        let mut duplicates = Vec::new();
        for dir in path.iter().filter(|dir| !dir.as_os_str().is_empty()) {
            let count = seen.entry(path_key(dir)).or_insert(0);
            *count += 1;
            if *count == 2 {
                duplicates.push(dir.display().to_string());
            }
        }
        if duplicates.is_empty() {
            add("ok", "PATH 无重复条目".into(), String::new(), "");
        } else {
            let count = duplicates.len();
            if count > 5 {
                duplicates.truncate(5);
                duplicates.push(format!("…等 {count} 个"));
            }
            add(
                "warn",
                format!("PATH 中有 {count} 个重复目录"),
                duplicates.join("; "),
                "不影响使用，但会拖慢命令查找；检查 shell 配置里 activate 是否执行了多次",
            );
        }
        match &tools {
            Err(error) => add(
                "error",
                "读取已安装列表失败".into(),
                error.to_string(),
                "检查 installs 目录权限",
            ),
            Ok(tools) => {
                let missing: Vec<_> = tools
                    .iter()
                    .map(String::as_str)
                    .filter(|tool| {
                        known(tool)
                            && !shims.join(tool).is_file()
                            && !shims.join(format!("{tool}.cmd")).is_file()
                    })
                    .collect();
                let mut stale = Vec::new();
                for entry in fs::read_dir(&shims).into_iter().flatten().flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let name = name.strip_suffix(".cmd").unwrap_or(&name);
                    if name != "vsm"
                        && known(name)
                        && self.reg.installed(name).unwrap_or_default().is_empty()
                    {
                        stale.push(name.to_owned());
                    }
                }
                stale.sort();
                if !missing.is_empty() {
                    add(
                        "warn",
                        "部分已装工具缺少 shim".into(),
                        missing.join(", "),
                        "运行 `vsm reshim`",
                    );
                }
                if !stale.is_empty() {
                    add(
                        "warn",
                        "存在指向空版本的残留 shim".into(),
                        stale.join(", "),
                        "运行 `vsm reshim` 清理",
                    );
                }
                if missing.is_empty() && stale.is_empty() {
                    add(
                        "ok",
                        "shim 完整".into(),
                        format!("{} 个工具", managed.len()),
                        "",
                    );
                }
            }
        }
        if let Ok(config) = ToolVersions::load(self.cwd.join(".tool-versions")) {
            if !config.warnings().is_empty() {
                add(
                    "warn",
                    ".tool-versions 有无法解析的行".into(),
                    config.warnings().join(", "),
                    "这些行只有工具名、缺少版本号",
                );
            } else if !config.tools().is_empty() {
                add(
                    "ok",
                    "当前目录 .tool-versions".into(),
                    config.tools().join(", "),
                    "",
                );
            }
        }
        if let Ok(config) = ToolVersions::load(self.paths.global_tool_versions()) {
            if !config.warnings().is_empty() {
                add(
                    "warn",
                    "全局 .tool-versions 有无法解析的行".into(),
                    config.warnings().join(", "),
                    "",
                );
            }
        }
        let mirror = vsm_plugin::mirror::mirror_mode();
        let (detail, fix) = match mirror.as_str() {
            "" | "auto" => ("自动：优先代理，无代理时使用国内源", ""),
            "off" => ("未启用", "国内网络可执行 `vsm mirror cn` 加速"),
            _ => (mirror.as_str(), ""),
        };
        add("ok", "下载镜像".into(), detail.to_owned(), fix);
        match download_cache(&self.paths.downloads(), false) {
            Ok((bytes, count)) if count > 0 => add(
                "ok",
                "下载缓存".into(),
                format!("{count} 个文件，{}", human_size(bytes)),
                "不再需要时可用 `vsm clean` 清理",
            ),
            Ok(_) => {}
            Err(err) => add(
                "warn",
                "无法读取下载缓存".into(),
                err.to_string(),
                "请检查下载缓存目录及文件的访问权限",
            ),
        }
        let has_errors = issues.iter().any(|issue| issue.level == "error");
        let has_warns = issues.iter().any(|issue| issue.level == "warn");
        if as_json {
            return print_json(
                &json!({"dataDir":self.paths.root,"installs":installs,"shims":shims,"cwd":self.cwd,"issues":issues,"hasWarns":has_warns,"hasErrors":has_errors}),
            );
        }
        let line = "─".repeat(58);
        println!("vsm 环境体检\n{line}");
        for issue in issues {
            let mark = match issue.level {
                "warn" => "!",
                "error" => "✗",
                _ => "✓",
            };
            println!("{mark} {}", issue.title);
            if !issue.detail.is_empty() {
                println!("    {}", issue.detail);
            }
            if !issue.fix.is_empty() {
                println!("    → {}", issue.fix);
            }
        }
        println!("{line}");
        if has_errors {
            println!("发现需要处理的问题。");
            bail!("体检未通过");
        } else if has_warns {
            println!("有可用性建议，见上方 ! 项。");
        } else {
            println!("一切正常。");
        }
        Ok(())
    }

    pub(crate) fn clean(&self, args: &[String]) -> Result<()> {
        let (_, as_json) = json_flag(args);
        let (bytes, count) =
            download_cache(&self.paths.downloads(), true).context("清理下载缓存失败")?;
        if as_json {
            return print_json(&json!({"removed":count,"freedBytes":bytes}));
        }
        if count == 0 {
            println!("下载缓存已是空的。");
        } else {
            println!("已清理 {count} 个下载缓存文件，释放 {}", human_size(bytes));
        }
        Ok(())
    }

    pub(crate) fn size(&self, args: &[String]) -> Result<()> {
        let (args, as_json) = json_flag(args);
        let mut rows = Vec::new();
        let mut total = 0;
        for tool in self.reg.tools()? {
            if args
                .first()
                .is_some_and(|name| !name.is_empty() && *name != tool)
            {
                continue;
            }
            for version in self
                .reg
                .installed(&tool)
                .with_context(|| format!("读取 {tool} 的已安装版本失败"))?
            {
                let (path, owned) = install_target(&self.paths.install_dir(&tool, &version));
                let (bytes, _) = dir_size(&path);
                if owned {
                    total += bytes;
                }
                rows.push(SizeRow {
                    tool: tool.clone(),
                    version,
                    path,
                    bytes,
                    adopted: !owned,
                });
            }
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.bytes));
        if as_json {
            let items = (!rows.is_empty()).then_some(rows);
            return print_json(&json!({"items":items,"totalBytes":total}));
        }
        if rows.is_empty() {
            println!("没有已安装的版本。");
            return Ok(());
        }
        for row in &rows {
            println!(
                "{:<10} {:<14} {:>10}  {}",
                row.tool,
                row.version,
                human_size(row.bytes),
                row.path.display()
            );
        }
        println!(
            "{}\n共 {} 个版本，占用 {}",
            "─".repeat(58),
            rows.len(),
            human_size(total)
        );
        let (bytes, count) = download_cache(&self.paths.downloads(), false)?;
        if count > 0 {
            println!(
                "另有下载缓存 {count} 个文件 {}（`vsm clean` 可清理）",
                human_size(bytes)
            );
        }
        Ok(())
    }
}

fn path_key(path: &Path) -> String {
    let clean = clean_path(path).to_string_lossy().into_owned();
    if cfg!(target_os = "linux") {
        clean
    } else {
        clean.to_lowercase()
    }
}

fn download_cache(root: &Path, remove: bool) -> Result<(u64, usize)> {
    let mut stats = (0, 0);
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(stats),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(stats),
        Err(err) => return Err(err.into()),
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let meta = entry.metadata()?;
        if meta.is_file() {
            if remove {
                fs::remove_file(entry.path())?;
            }
            stats.0 += meta.len();
            stats.1 += 1;
        }
    }
    Ok(stats)
}

fn dir_size(root: &Path) -> (u64, usize) {
    let Ok(meta) = fs::symlink_metadata(root) else {
        return (0, 0);
    };
    if meta.is_file() {
        return (meta.len(), 1);
    }
    if !meta.is_dir() {
        return (0, 0);
    }
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| dir_size(&entry.path()))
        .fold((0, 0), |(size, count), (bytes, files)| {
            (size + bytes, count + files)
        })
}

pub(crate) fn human_size(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut size = bytes as f64 / 1024.0;
    for unit in ['K', 'M', 'G', 'T', 'P', 'E'] {
        if size < 1024.0 || unit == 'E' {
            return format!("{size:.1}{unit}B");
        }
        size /= 1024.0;
    }
    unreachable!()
}

pub(crate) fn completion(args: &[String]) -> Result<()> {
    let Some(shell) = args.first().map(|arg| arg.to_lowercase()) else {
        println!("用法: vsm completion <bash|zsh|fish|powershell>");
        println!(r#"      eval "$(vsm completion bash)"   # 立即生效"#);
        return Ok(());
    };
    let script = match shell.as_str() {
        "bash" => BASH,
        "zsh" => ZSH,
        "fish" => FISH,
        "powershell" | "pwsh" => POWERSHELL,
        _ => bail!("不支持的 shell: {shell}（支持 bash/zsh/fish/powershell）"),
    };
    let names = names();
    let tools = if matches!(shell.as_str(), "powershell" | "pwsh") {
        names
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(",")
    } else {
        names.join(" ")
    };
    print!("{}", script.replace("%s", &tools));
    Ok(())
}

const BASH: &str = r##"# vsm bash 补全：eval "$(vsm completion bash)"
_vsm_completion() {
  COMPREPLY=()
  local cur="${COMP_WORDS[COMP_CWORD]}"
  local cmds="install uninstall use list list-all current context run project mcp which exec reshim activate env path-init detect adopt mirror proxy install-root doctor completion shell clean size version update logs lock tasks tools db help"
  if [ "$COMP_CWORD" -eq 1 ]; then
    COMPREPLY=( $(compgen -W "$cmds" -- "$cur") )
    return
  fi
  if [ "$COMP_CWORD" -eq 2 ]; then
    case "${COMP_WORDS[1]}" in
      help) COMPREPLY=( $(compgen -W "$cmds" -- "$cur") ) ;;
      use|install|uninstall|list|list-all|which|exec|adopt|shell|size)
        COMPREPLY=( $(compgen -W "%s" -- "$cur") ) ;;
      activate|env|completion|path-init)
        COMPREPLY=( $(compgen -W "bash zsh sh fish powershell pwsh cmd" -- "$cur") ) ;;
      mirror) COMPREPLY=( $(compgen -W "auto cn off custom" -- "$cur") ) ;;
      tasks) COMPREPLY=( $(compgen -W "list graph run" -- "$cur") ) ;;
      db) COMPREPLY=( $(compgen -W "use switch start stop list status versions engines logs connection exec" -- "$cur") ) ;;
      tools) COMPREPLY=( $(compgen -W "list search add" -- "$cur") ) ;;
      project) COMPREPLY=( $(compgen -W "init status configure inspect trust import" -- "$cur") ) ;;
      logs) COMPREPLY=( $(compgen -W "path export clear --tail --level --json" -- "$cur") ) ;;
      proxy)  COMPREPLY=( $(compgen -W "off system" -- "$cur") ) ;;
    esac
  fi
}
complete -F _vsm_completion vsm
"##;

const ZSH: &str = r##"#compdef vsm
# vsm zsh 补全：在 ~/.zshrc 里 compinit 之后加入  eval "$(vsm completion zsh)"
(( $+functions[compdef] )) || { autoload -Uz compinit && compinit }
_vsm() {
  local -a cmds tools shells
  cmds=(install uninstall use list list-all current context run project mcp which exec reshim activate env path-init detect adopt mirror proxy install-root doctor completion shell clean size version update logs lock tasks tools db help)
  tools=(%s)
  shells=(bash zsh sh fish powershell pwsh cmd)
  if (( CURRENT == 2 )); then
    _describe 'command' cmds
    return
  fi
  if (( CURRENT == 3 )); then
    case $words[2] in
      help) _describe 'command' cmds ;;
      use|install|uninstall|list|list-all|which|exec|adopt|shell|size) _describe 'tool' tools ;;
      activate|env|completion|path-init) _describe 'shell' shells ;;
      mirror) _values 'mode' auto cn off custom ;;
      tasks) _values 'tasks' list graph run ;;
      db) _values 'database' use switch start stop list status versions engines logs connection exec ;;
      tools) _values 'tools' list search add ;;
      project) _values 'project' init status configure inspect trust import ;;
      logs) _values 'logs' path export clear --tail --level --json ;;
      proxy) _values 'mode' off system ;;
    esac
  fi
}
compdef _vsm vsm
"##;

const FISH: &str = r##"# vsm fish 补全：vsm completion fish | source
set -l vsm_cmds install uninstall use list list-all current context run project mcp which exec reshim activate env path-init detect adopt mirror proxy install-root doctor completion shell clean size version update logs lock tasks tools db help
set -l vsm_tools %s
complete -c vsm -f
complete -c vsm -n "not __fish_seen_subcommand_from $vsm_cmds" -a "$vsm_cmds"
complete -c vsm -n "__fish_seen_subcommand_from help" -a "$vsm_cmds"
complete -c vsm -n "__fish_seen_subcommand_from use install uninstall list list-all which exec adopt shell" -a "$vsm_tools"
complete -c vsm -n "__fish_seen_subcommand_from activate env completion" -a "bash zsh sh fish powershell pwsh cmd"
complete -c vsm -n "__fish_seen_subcommand_from mirror" -a "auto cn off custom"
complete -c vsm -n "__fish_seen_subcommand_from logs" -a "path export clear"
complete -c vsm -n "__fish_seen_subcommand_from db" -a "use switch start stop list status versions engines logs connection exec"
complete -c vsm -n "__fish_seen_subcommand_from proxy" -a "off system"
"##;

const POWERSHELL: &str = r##"# vsm PowerShell 补全：vsm completion powershell | Out-String | Invoke-Expression
Register-ArgumentCompleter -Native -CommandName vsm -ScriptBlock {
    param($wordToComplete, $commandAst, $cursorPosition)
    $cmds = @('install','uninstall','use','list','list-all','current','context','run','project','mcp','which','exec','reshim','activate','env','path-init','detect','adopt','mirror','proxy','install-root','doctor','completion','shell','clean','size','version','update','logs','lock','tasks','tools','db','help')
    $tools = @(%s)
    $shells = @('bash','zsh','sh','fish','powershell','pwsh','cmd')
    $words = @($commandAst.CommandElements | ForEach-Object { $_.ToString() })
    # 正在补全的参数序号：光标在空白处时是「下一个」参数
    $idx = if ($wordToComplete) { $words.Count - 1 } else { $words.Count }
    $cands = @()
    if ($idx -le 1) { $cands = $cmds }
    elseif ($idx -eq 2) {
        switch ($words[1]) {
            'help' { $cands = $cmds }
            { $_ -in @('use','install','uninstall','list','list-all','which','exec','adopt','shell','size') } { $cands = $tools }
            { $_ -in @('activate','env','completion','path-init') } { $cands = $shells }
            'mirror' { $cands = @('auto','cn','off','custom') }
            'tasks' { $cands = @('list','graph','run') }
            'db' { $cands = @('use','switch','start','stop','list','status','versions','engines','logs','connection','exec') }
            'tools' { $cands = @('list','search','add') }
            'project' { $cands = @('init','status','configure','inspect','trust','import') }
            'logs' { $cands = @('path','export','clear','--tail','--level','--json') }
            'proxy'  { $cands = @('off','system') }
        }
    }
    $cands | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }
}
"##;

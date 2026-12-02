//! Port of `internal/cli/tools.go` (piece 11).

use anyhow::{bail, Context, Result};
use std::{
    fs::{self, OpenOptions},
    io::Write,
};
use vsm_core::Paths;
use vsm_plugin::{
    github_backend::{catalog, github_manifest},
    registry::get,
};

use crate::extra::{json_flag, print_json};

pub(crate) fn tools(args: &[String]) -> Result<()> {
    let (command, args) = args
        .split_first()
        .map_or(("list", args), |(cmd, args)| (cmd.as_str(), args));
    match command {
        "info" | "guide" => {
            let (rest, as_json) = json_flag(args);
            let [name] = rest.as_slice() else { bail!("用法: vsm tools info <名称> [--json]"); };
            let row = catalog("").into_iter().find(|row| row.name == *name).with_context(|| format!("未找到工具或接入指引: {name}"))?;
            if as_json { return print_json(&row); }
            let support = row.support;
            println!("{} ({})\n语言：{}\n能力：{}\n{}", support.display_name, row.name, support.languages.join(" / "), support.mode, support.notes);
            if let Some(guide) = support.guide {
                println!("宿主 / 工具：{}", guide.host);
                for (index, step) in guide.steps.iter().enumerate() { println!("{}. {step}", index + 1); }
                println!("官方说明：{}", guide.url);
            }
        }
        "list" | "search" => {
            let (rest, as_json) = json_flag(args);
            if rest.len() > 1 { bail!("用法: vsm tools search [关键词] [--json]"); }
            let items = catalog(rest.first().map_or("", String::as_str));
            if as_json { return print_json(&items); }
            for item in items {
                let mode = match item.support.mode.as_str() {
                    "unavailable" => "平台不支持",
                    "release" => "按发行包匹配",
                    "host" => "宿主接入",
                    "guide" => "接入指引（未适配）",
                    _ if item.installable => "可安装",
                    _ => "识别/切换",
                };
                println!("{:<18} {mode:<12} {} · {}", item.name, item.support.display_name, item.support.languages.join(" / "));
            }
        }
        "add" if args.len() >= 2 => {
            let (name, source) = (&args[0], &args[1]);
            if get(name).is_some() { bail!("工具 {name} 已存在，不覆盖已有定义"); }
            let repo = source.strip_prefix("github:").context("此入口接受 github:owner/repo")?;
            let (mut command, mut bin, mut selector) = ("", "", "");
            let mut args = args[2..].iter().map(String::as_str);
            while let Some(option) = args.next() {
                let value = args.next().with_context(|| format!("{option} requires value"))?;
                match option {
                    "--command" => command = value,
                    "--bin" => bin = value,
                    "--match" => selector = value,
                    _ => bail!("unknown tool option {option}"),
                }
            }
            let manifest = github_manifest(name, repo, command, bin, selector)?;
            let dir = Paths::default_paths()?.root.join("plugins");
            let dest = dir.join(format!("{name}.json"));
            if dest.symlink_metadata().is_ok() { bail!("工具定义文件已存在"); }
            fs::create_dir_all(dir)?;
            let mut open = OpenOptions::new();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.mode(0o600);
            }
            let mut file = open.open(dest)?;
            serde_json::to_writer_pretty(&mut file, &manifest)?;
            file.write_all(b"\n")?;
            println!("已添加 {name}；下次运行可用 vsm install {name} latest --require-checksum");
        }
        _ => bail!("用法: vsm tools add <名称> github:<owner/repo> [--command 命令] [--bin 子目录] [--match 资产关键词]"),
    }
    Ok(())
}

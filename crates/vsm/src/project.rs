//! Port of `internal/cli/project.go` (piece 11).

use anyhow::{bail, Context, Result};
use serde_json::json;
use std::path::Path;
use vsm_core::{
    project::{find_project, init_project},
    tasks::plan_tasks,
    workspace::{find_workspace, initialize_workspace},
    workspace_import::import_mise,
};

use crate::{
    app::App,
    extra::{json_flag, print_json},
};

impl App {
    pub(crate) fn project(&self, args: &[String]) -> Result<()> {
        let (command, args) = args.split_first().context("用法: vsm project init [--mode local|versions|docker] [--image 镜像] | status [--json]")?;
        let mut rest = args.iter().map(String::as_str);
        match command.as_str() {
            "import" => {
                let (mut source, mut file, mut apply) = ("mise", None, false);
                while let Some(arg) = rest.next() {
                    match arg {
                        "--apply" => apply = true,
                        "--json" => (),
                        "--from" => source = rest.next().context("--from needs a value")?,
                        "--file" => {
                            file = rest
                                .next()
                                .map(Path::new)
                                .context("--file needs a value")
                                .map(Some)?
                        }
                        _ => bail!("unknown import option {arg}"),
                    }
                }
                if source != "mise" {
                    bail!("--from currently accepts mise");
                }
                print_json(&import_mise(&self.cwd, file, apply)?)
            }
            "configure" => {
                if !args.is_empty() {
                    bail!("用法: vsm project configure");
                }
                println!(
                    "项目配置: {}",
                    initialize_workspace(&self.cwd)?.file.display()
                );
                Ok(())
            }
            "trust" => {
                if !args.is_empty() {
                    bail!("用法: vsm project trust");
                }
                find_workspace(&self.cwd)?
                    .context("没有 vsm.json")?
                    .trust()?;
                println!("已信任当前项目配置；配置或环境文件变化后需重新信任");
                Ok(())
            }
            "inspect" => {
                if !args.is_empty() && args != ["--json"] {
                    bail!("用法: vsm project inspect [--json]");
                }
                let Some(w) = find_workspace(&self.cwd)? else {
                    return print_json(&json!({"configured": false}));
                };
                let plan = plan_tasks(&self.cwd, &[])?;
                print_json(
                    &json!({"configured":true, "root":w.root, "trusted":w.trusted(), "tools":w.config.tools, "environment_keys":w.environment_keys(), "env_files":w.config.env_files, "tasks":plan.tasks}),
                )
            }
            "init" => {
                let (mut mode, mut image) = ("local", "");
                while let Some(option) = rest.next() {
                    let value = rest
                        .next()
                        .with_context(|| format!("选项 {option} 缺少值"))?;
                    match option {
                        "--mode" => mode = value,
                        "--image" => image = value,
                        _ => bail!("未知选项: {option}"),
                    }
                }
                print_json(&init_project(&self.cwd, mode, image)?)
            }
            "status" => {
                let (args, as_json) = json_flag(args);
                if !args.is_empty() {
                    bail!("未知 project status 参数");
                }
                let project = find_project(&self.cwd)?;
                if as_json {
                    return print_json(
                        &json!({"initialized":project.is_some(), "project":project}),
                    );
                }
                if let Some(project) = project {
                    println!("项目: {}\n隔离模式: {}", project.root, project.mode);
                    if project.mode == "docker" {
                        println!("容器镜像: {}", project.image);
                    } else {
                        println!(
                            "工具目录: {}",
                            project.paths(self.paths.clone()).installs().display()
                        );
                    }
                } else {
                    println!("项目环境尚未初始化；执行 vsm project init（默认 local）");
                }
                Ok(())
            }
            _ => bail!("未知 project 子命令 {command:?}"),
        }
    }
}

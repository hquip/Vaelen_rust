//! Port of `internal/cli/context.go` (piece 11).

use std::{collections::HashMap, env, path::PathBuf};

use anyhow::{bail, Result};
use serde::Serialize;
use serde_json::json;
use vsm_core::{
    environment::project_requirement, install_root::find_executable, project::find_project,
    resolver::best_match,
};
use vsm_plugin::{
    registry::{detect_commands, names},
    support::{support, version_mode},
    Target,
};

use crate::{
    app::App,
    extra::{json_flag, print_json},
};

#[derive(Serialize)]
struct Suggestion<'a> {
    command: &'static str,
    args: Vec<&'a str>,
    reason: &'static str,
}

#[derive(Serialize)]
struct ContextTool<'a> {
    tool: &'a str,
    requested_version: &'a str,
    resolved_version: &'a str,
    active_version: &'a str,
    source: &'a str,
    project_requirement: &'a str,
    project_source: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    executable: Option<PathBuf>,
    state: &'static str,
    override_conflict: bool,
    suggestions: Vec<Suggestion<'a>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
    version_mode: &'static str,
}

impl App {
    pub(crate) fn context(&self, args: &[String]) -> Result<()> {
        let project = find_project(&self.cwd)?;
        let (rest, as_json) = json_flag(args);
        if rest.iter().any(|arg| arg != "--check") {
            bail!("用法: vsm context [--json] [--check]");
        }
        let exported = env::var("_VSM_ACTIVE_VERSIONS").unwrap_or_default();
        let active: HashMap<_, _> = exported
            .split(',')
            .filter_map(|pair| pair.split_once('@'))
            .collect();
        let path: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let commands = detect_commands();
        let mut items = Vec::new();
        let mut ready = true;
        for tool in names() {
            let r = self.res.resolve(&tool, &self.cwd);
            let requirement = project_requirement(&tool, &self.cwd);
            if r.spec.is_empty() && r.error.is_empty() && matches!(&requirement, Ok(None)) {
                continue;
            }
            let (required, source, error) = match requirement {
                Ok(Some((version, source))) => (version, source, r.error),
                Ok(None) => (String::new(), PathBuf::new(), r.error),
                Err(error) => (String::new(), PathBuf::new(), error.to_string()),
            };
            let mut item = ContextTool {
                tool: &tool,
                requested_version: &r.spec,
                resolved_version: &r.version,
                active_version: active.get(tool.as_str()).copied().unwrap_or_default(),
                source: &r.source,
                project_requirement: &required,
                project_source: source,
                executable: None,
                state: "ready",
                override_conflict: false,
                suggestions: Vec::new(),
                error,
                version_mode: version_mode(&tool),
            };
            let command_names = commands.get(&tool).map_or(&[][..], Vec::as_slice);
            let expected = self.act.which(&tool, &self.cwd).ok();
            let command = expected
                .as_deref()
                .and_then(|p| p.file_name()?.to_str())
                .or_else(|| command_names.first().map(String::as_str))
                .unwrap_or(&tool);
            let suggest = |args, reason| Suggestion {
                command: "vsm",
                args,
                reason,
            };
            if !item.error.is_empty() {
                item.state = "error";
            } else if project
                .as_ref()
                .is_some_and(|project| project.mode == "docker")
            {
                if item.version_mode != "probe" {
                    item.state = "container_unsupported";
                    item.error = "本机元数据或用户标注版本不能通过 Docker 自动验证；请使用 versions 模式纳管已有安装".into();
                    item.suggestions.push(suggest(
                        vec!["tools", "info", &tool],
                        "查看本机工具接入要求",
                    ));
                } else {
                    item.state = "container_unverified";
                    item.suggestions.push(suggest(
                        vec!["run", "--", command, "<args>"],
                        "在项目 Docker 镜像中验证版本并执行",
                    ));
                }
            } else if r.version.is_empty() {
                item.state = "missing_version";
                if matches!(
                    support(&tool, &Target::current()).mode.as_str(),
                    "install" | "release"
                ) {
                    item.suggestions.push(suggest(
                        vec!["install", &tool, &r.spec, "--require-checksum"],
                        "安装项目要求的版本，并要求发布方校验值",
                    ));
                } else {
                    item.suggestions.push(suggest(
                        vec!["tools", "info", &tool],
                        "查看已有工具链的纳管要求及版本标识方式",
                    ));
                }
            } else {
                item.executable = std::iter::once(&tool)
                    .chain(command_names)
                    .find_map(|name| find_executable(&path, name));
                if item.executable.as_ref().zip(expected.as_ref()).is_some_and(
                    |(actual, expected)| self.act.command_matches(&tool, actual, expected),
                ) {
                    item.active_version = &r.version;
                } else {
                    item.state = "activation_required";
                    item.suggestions.push(suggest(
                        vec!["run", "--", command, "<args>"],
                        "自动选择项目声明的所有工具版本并执行，无需修改父 shell",
                    ));
                    item.suggestions.push(suggest(
                        vec!["shell", &tool, &r.spec],
                        "在临时子 shell 中使用该版本，退出后恢复",
                    ));
                    item.suggestions.push(suggest(
                        vec!["exec", &tool, "--", "<command>"],
                        "让 Agent 命令明确使用解析出的版本",
                    ));
                }
            }
            if !required.is_empty()
                && !r.version.is_empty()
                && best_match(&required, std::slice::from_ref(&r.version)).is_empty()
            {
                item.override_conflict = true;
                item.state = "override_conflict";
                item.suggestions.push(suggest(
                    vec!["shell", &tool, &required],
                    "当前环境覆盖与项目要求不同，显式选择项目版本",
                ));
                item.suggestions.push(suggest(
                    vec!["run", "--", command, "<args>"],
                    "按项目声明执行，覆盖继承的旧版本设置",
                ));
            }
            ready &= item.state == "ready";
            if as_json {
                items.push(serde_json::to_value(item)?);
            } else {
                items.push(json!(format_context_tool(&item)));
            }
        }
        let status = if ready { "ready" } else { "attention_required" };
        if as_json {
            print_json(
                &json!({"schema_version":1,"vsm_version":vsm_buildinfo::VERSION,"directory":self.cwd,"status":status,"tools":items,"read_only":true,"project":project}),
            )?;
        } else {
            println!("项目: {}\n状态: {status}", self.cwd.display());
            for item in items {
                print!("{}", item.as_str().unwrap_or_default());
            }
        }
        if !rest.is_empty() && !ready {
            bail!("版本环境尚未满足项目要求，参见 context 输出");
        }
        Ok(())
    }
}

fn format_context_tool(item: &ContextTool<'_>) -> String {
    use std::fmt::Write;
    let mut output = format!(
        "{}: 项目要求={} 解析={} 已激活={} [{}]\n",
        item.tool, item.project_requirement, item.resolved_version, item.active_version, item.state
    );
    if !item.error.is_empty() {
        let _ = writeln!(output, "  {}", item.error);
    }
    for s in &item.suggestions {
        let _ = writeln!(
            output,
            "  {} {} — {}",
            s.command,
            s.args.join(" "),
            s.reason
        );
    }
    output
}

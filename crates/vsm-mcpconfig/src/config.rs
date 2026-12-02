//! Port of `internal/mcpconfig/config.go` (piece 2).

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Client {
    pub id: String,
    pub name: String,
    pub format: String,
    pub location: String,
    pub instructions: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Configuration {
    pub client: Client,
    pub content: String,
}

pub fn clients(platform: &str) -> Vec<Client> {
    let desktop_location = match platform {
        "windows" => r"%APPDATA%\Claude\claude_desktop_config.json",
        "darwin" => "~/Library/Application Support/Claude/claude_desktop_config.json",
        _ => "Claude Desktop → 设置 → 开发者 → 编辑配置",
    };
    [
        ("cursor", "Cursor", "json", "项目/.cursor/mcp.json", "将 vsm 项合并到 mcpServers，保存后在 Cursor 的 MCP 设置中启用，查看可用工具。"),
        ("claude-desktop", "Claude Desktop", "json", desktop_location, "在设置 → 开发者 → 编辑配置中，将 vsm 项合并到 mcpServers。完全退出并重新启动客户端，再检查可用工具。"),
        ("claude-code", "Claude Code", "json", "项目/.mcp.json", "将 vsm 项合并到 mcpServers，从此项目重新启动 Claude Code，使用 /mcp 查看连接状态。"),
        ("codex", "Codex（CLI / IDE / 桌面）", "toml", "项目/.codex/config.toml（受信任项目）或 ~/.codex/config.toml", "将 [mcp_servers.vsm] 段合并到配置文件；已有同名段请更新该段。重新连接客户端，可使用 codex mcp list 检查。"),
        ("vscode", "VS Code / GitHub Copilot", "json", "项目/.vscode/mcp.json", "将 vsm 项合并到 servers。运行 MCP: List Servers，启动 vsm，再在 Agent 的工具列表中启用。"),
        ("windsurf", "Windsurf / Cascade", "json", "从 Cascade 的 MCP 设置中打开 MCP 配置文件", "使用客户端的 Open MCP config file 入口，将 vsm 项合并到 mcpServers，保存并刷新/启用服务。配置位置以当前客户端打开的文件为准。"),
        ("generic", "通用 JSON（mcpServers）", "json", "AI 客户端的 MCP 配置文件", "适用于接受 mcpServers、command 和 args 的本地 stdio MCP 客户端。将 vsm 项合并到现有配置，按客户端说明重新连接。"),
    ]
    .into_iter()
    .map(|(id, name, format, location, instructions)| Client {
        id: id.into(), name: name.into(), format: format.into(),
        location: location.into(), instructions: instructions.into(),
    })
    .collect()
}

pub fn generate(
    client_id: &str,
    platform: &str,
    executable: &str,
    args: &[String],
) -> Result<Configuration> {
    let client_id = if client_id.is_empty() {
        "generic"
    } else {
        client_id
    };
    let Some(client) = clients(platform)
        .into_iter()
        .find(|candidate| candidate.id == client_id)
    else {
        bail!("未知 MCP 客户端 {client_id:?}；支持 cursor、claude-desktop、claude-code、codex、vscode、windsurf、generic");
    };
    if executable.is_empty() {
        bail!("MCP executable is required");
    }
    let content = if client.format == "toml" {
        let quoted: Vec<_> = args.iter().map(|arg| quote_toml(arg)).collect();
        format!(
            "[mcp_servers.vsm]\ncommand = {}\nargs = [{}]\ntool_timeout_sec = 600\n",
            quote_toml(executable),
            quoted.join(", ")
        )
    } else {
        let mut server = json!({"command": executable, "args": args});
        let key = if client.id == "vscode" {
            "servers"
        } else {
            "mcpServers"
        };
        if matches!(client.id.as_str(), "cursor" | "vscode" | "claude-code") {
            server["type"] = json!("stdio");
        }
        let mut text = serde_json::to_string_pretty(&json!({key: {"vsm": server}}))?
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        text.push('\n');
        text
    };
    Ok(Configuration { client, content })
}

fn quote_toml(value: &str) -> String {
    use std::fmt::Write;
    let mut quoted = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            '\0'..='\u{1f}' | '\u{7f}' => {
                let _ = write!(quoted, "\\u{:04X}", ch as u32);
            }
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::collections::HashSet;

    #[test]
    fn clients_preserve_executable_and_bound_arguments() {
        let executable = r"C:\Program Files\VSM\vsm.exe";
        let args = [
            "mcp",
            "serve",
            "--project",
            "D:\\项目 & space\\a\"b\n\t\x7f",
            "--read-only",
        ]
        .map(str::to_owned);
        for profile in clients("windows") {
            let config = generate(&profile.id, "windows", executable, &args).unwrap();
            assert_eq!(config.client, profile);
            assert!(!config.client.location.is_empty());
            assert!(!config.client.instructions.is_empty());
            if profile.format == "toml" {
                assert!(config.content.starts_with("[mcp_servers.vsm]\n"));
                let read = |prefix| {
                    serde_json::from_str::<Value>(
                        config
                            .content
                            .lines()
                            .find_map(|line| line.strip_prefix(prefix))
                            .unwrap(),
                    )
                    .unwrap()
                };
                assert_eq!(read("command = "), executable);
                assert_eq!(read("args = "), json!(args));
            } else {
                let envelope: Value = serde_json::from_str(&config.content).unwrap();
                let key = if profile.id == "vscode" {
                    "servers"
                } else {
                    "mcpServers"
                };
                assert_eq!(envelope.as_object().unwrap().len(), 1);
                assert_eq!(envelope[key].as_object().unwrap().len(), 1);
                let server = &envelope[key]["vsm"];
                assert_eq!(server["command"], executable);
                assert_eq!(server["args"], json!(args));
                if profile.id == "vscode" {
                    assert_eq!(server["type"], "stdio");
                }
            }
        }
    }

    #[test]
    fn client_validation_and_platform_locations() {
        assert!(generate("unknown", "windows", "vsm.exe", &[]).is_err());
        assert!(generate("codex", "darwin", "", &[]).is_err());
        for platform in ["windows", "darwin", "linux"] {
            let mut seen = HashSet::new();
            for profile in clients(platform) {
                if profile.id == "claude-desktop" {
                    if platform == "windows" {
                        assert!(profile.location.contains("%APPDATA%"));
                    }
                    if platform == "darwin" {
                        assert!(profile.location.contains("Library/Application Support"));
                    }
                }
                assert!(seen.insert(profile.id));
            }
            assert_eq!(seen.len(), 7);
        }
    }
}

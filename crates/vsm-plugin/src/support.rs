//! Port of `internal/plugin/support.go` (piece 3).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::{
    host_guides::{catalog_names, guide, HostGuide},
    registry::get,
    Plugin, Target,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSupport {
    pub display_name: String,
    pub languages: Vec<String>,
    pub mode: String,
    pub notes: String,
    pub platforms: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub guide: Option<HostGuide>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub version_mode: String,
}

fn native_languages(name: &str) -> &[&str] {
    match name {
        "go" => &["Go", "Golang"],
        "java" => &["Java", "JVM"],
        "python" => &["Python"],
        "node" => &["JavaScript", "TypeScript", "Node.js"],
        "bun" | "deno" => &["JavaScript", "TypeScript", "JSX", "TSX"],
        "zig" => &["Zig", "C", "C++"],
        "dotnet" => &[
            "C#",
            "CSharp",
            "C Sharp",
            "F#",
            "FSharp",
            "Visual Basic .NET",
            "VB.NET",
            "VBNet",
        ],
        "dart" => &["Dart"],
        "flutter" => &["Dart", "Flutter"],
        "julia" => &["Julia"],
        "nim" => &["Nim"],
        "godot" => &["GDScript", "Godot"],
        "vyper" => &["Vyper"],
        "aptos" => &["Move", "Aptos Move"],
        _ => &[],
    }
}

pub fn support(name: &str, target: &Target) -> ToolSupport {
    support_for(name, target, get(name).as_deref())
}

pub(crate) fn support_for(name: &str, target: &Target, plugin: Option<&dyn Plugin>) -> ToolSupport {
    const ADOPT: &str = "纳管并切换本机已有安装；尚无可直接安装的发行包";
    const INSTALL: &str = "使用发行方归档安装，或纳管已有安装";
    let mut out = ToolSupport {
        display_name: name.into(),
        mode: "adopt".into(),
        notes: ADOPT.into(),
        platforms: vec!["windows".into(), "linux".into(), "darwin".into()],
        ..ToolSupport::default()
    };
    let Some(plugin) = plugin else {
        if let Some(guide) = guide(name) {
            out.display_name = guide.name.clone();
            out.languages = guide.languages.clone();
            out.mode = guide.mode.clone();
            out.notes = guide.limit.clone();
            out.guide = Some(guide);
        }
        return out;
    };
    if let Some(m) = plugin.manifest() {
        if m.version_manual {
            out.version_mode = "label".into();
        } else if !m.version_metadata.is_empty() {
            out.version_mode = "metadata".into();
        }
        if !m.display_name.is_empty() {
            out.display_name = m.display_name.clone();
        } else {
            out.display_name = native_display_name(name).into();
        }
        out.languages = m.languages.clone();
        if !m.notes.is_empty() {
            out.notes = m.notes.clone();
        }
        if !m.platforms.is_empty() {
            out.platforms = m.platforms.clone();
        }
        if !m.assets.is_empty() {
            if m.assets
                .get(&format!("{}/{}", target.os, target.arch))
                .is_none_or(String::is_empty)
            {
                out.notes = format!("当前平台暂无自动安装归档；可纳管已有安装。{}", m.notes);
            } else {
                out.mode = "install".into();
                if m.notes.is_empty() {
                    out.notes = INSTALL.into();
                }
            }
        } else if m.source.kind == "github-auto" {
            out.mode = "release".into();
            out.notes = format!(
                "按平台匹配 GitHub 发行包，须有发布方摘要；实际可用性以版本资产为准。{}",
                m.notes
            );
        }
        if m.service {
            out.mode = "service".into();
            if m.notes.is_empty() {
                out.notes = "通过数据库实例入口选择版本和运行方式".into();
            }
            if out.languages.is_empty() {
                out.languages.push(
                    if matches!(name, "redis" | "valkey") {
                        "Redis protocol"
                    } else {
                        "SQL"
                    }
                    .into(),
                );
            }
        }
    } else {
        let languages = native_languages(name);
        if !languages.is_empty() {
            out.languages = languages.iter().map(|&lang| lang.into()).collect();
            out.mode = "install".into();
            out.notes = INSTALL.into();
        }
        let amd64 = target.arch == "amd64";
        let (display, notes, adopt) = match name {
            "dotnet" => (".NET SDK · C# / F# / VB.NET", "C#、F#、VB.NET 共用 SDK 版本；支持官方 SHA512 校验及 global.json 版本声明", false),
            "dart" => (name, "远端列表显示当前稳定版；完整历史版本可直接输入版本号安装", false),
            "godot" => ("Godot · GDScript", "官方标准版编辑器及无界面命令；不包含 .NET 版或导出模板，项目与插件兼容性由项目自行管理", false),
            "aptos" => ("Aptos CLI · Move", "按 Aptos CLI 专用标签选择官方包并校验 SHA256；不将节点版本或 Sui Move 当作同一工具链，链上操作需用户明确执行", target.os == "windows" && !amd64),
            "vyper" => ("Vyper", "官方独立编译器及 SHA256 校验；当前自动安装适配 amd64，并验证实际二进制架构；合约部署与链上运行不在此范围", !amd64),
            "nim" => ("Nim", "按 Nim 官网稳定发行表选择归档并验证 SHA256；编译 C/C++ 后端仍需已有系统编译器", target.os == "windows" && !amd64),
            "zig" => (name, "Zig 内含 C/C++ 编译能力（zig cc / zig c++）；C/C++ 项目也可选择 GCC、Clang 或 MSVC", false),
            _ => (name, "", false),
        };
        out.display_name = display.into();
        if !notes.is_empty() {
            out.notes = notes.into();
        }
        if adopt {
            out.mode = "adopt".into();
        }
    }
    if !out.platforms.contains(&target.os) {
        out.mode = "unavailable".into();
        out.notes.insert_str(0, "当前平台不支持该工具链。");
    }
    out
}

pub fn version_mode(name: &str) -> &'static str {
    let plugin = get(name);
    match plugin.as_ref().and_then(|p| p.manifest()) {
        Some(m) if m.version_manual => "label",
        Some(m) if !m.version_metadata.is_empty() => "metadata",
        _ => "probe",
    }
}

pub fn language_names() -> Vec<String> {
    let target = Target::current();
    catalog_names()
        .into_iter()
        .flat_map(|name| support(&name, &target).languages)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub fn matches_tool(name: &str, query: &str) -> bool {
    let s = support(name, &Target::current());
    matches_support(name, query, &s)
}

pub(crate) fn matches_support(name: &str, query: &str, s: &ToolSupport) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.trim().to_lowercase();
    [name, &s.display_name]
        .into_iter()
        .chain(s.languages.iter().map(String::as_str))
        .chain(s.guide.as_ref().map(|g| g.host.as_str()))
        .any(|value| match query.len() {
            0 => false,
            1 => value.eq_ignore_ascii_case(&query),
            _ => value.to_lowercase().contains(&query),
        })
}

fn native_display_name(name: &str) -> &str {
    match name {
        "dotnet" => ".NET SDK · C# / F# / VB.NET",
        "godot" => "Godot · GDScript",
        "aptos" => "Aptos CLI · Move",
        "vyper" => "Vyper",
        "nim" => "Nim",
        _ => name,
    }
}

pub fn version_probe(name: &str) -> (String, String) {
    if let Some(p) = get(name) {
        if let Some(m) = p.manifest() {
            return (m.version_flag.clone(), m.version_pattern.clone());
        }
    }
    let pattern = match name {
        "godot" => r"(?m)^(\d+\.\d+(?:\.\d+)?)\.stable(?:\.|\s|$)",
        "vyper" => r"(?m)^(\d+\.\d+\.\d+)(?:\+commit\.[0-9a-f]+)?(?:\s|$)",
        "nim" => r"(?m)^Nim Compiler Version\s+(\d+\.\d+\.\d+)(?:\s|$)",
        "aptos" => r"(?im)^aptos\s+(\d+\.\d+\.\d+)(?:\s|$)",
        _ => return (String::new(), String::new()),
    };
    ("--version".into(), pattern.into())
}

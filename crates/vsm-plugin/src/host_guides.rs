//! Port of `internal/plugin/host_guides.go` (piece 3).

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostGuide {
    pub id: String,
    pub name: String,
    pub languages: Vec<String>,
    pub mode: String,
    pub host: String,
    pub limit: String,
    pub steps: Vec<String>,
    pub url: String,
}

struct GuideEntry {
    id: &'static str,
    name: &'static str,
    languages: &'static [&'static str],
    host: &'static str,
    limit: &'static str,
    steps: &'static [&'static str],
    url: &'static str,
}

const HOST_GUIDES: &[GuideEntry] = &[
    GuideEntry { id: "vba", name: "VBA · Office", languages: &["VBA", "Visual Basic for Applications"], host: "Microsoft Office / Microsoft 365", limit: "VBA 随 Office 应用提供，不能独立安装或通过 PATH 切换；宏兼容性还取决于宿主版本、位数、操作系统和引用库。", steps: &["在目标机器安装并授权需要的 Office 版本。", "在项目文档记录 Excel/Word/Access 版本、32/64 位、引用库及宏要求。", "通过目标 Office 应用打开工程并测试宏；VSM 不修改宏安全设置或 VBA 引用。"], url: "https://learn.microsoft.com/office/vba/api/overview/"},
    GuideEntry { id: "abap", name: "ABAP · SAP", languages: &["ABAP", "ABAP Objects"], host: "SAP ABAP Platform / SAP BTP ABAP Environment", limit: "ABAP 编译与运行由 SAP 后端提供；本机 PATH、SAP GUI 或 ADT 版本不会切换服务器上的 ABAP 语言版本。", steps: &["准备已授权的 SAP 后端及开发账号。", "在 ADT 中选择正确系统和开发项目，记录后端版本及 ABAP 语言版本。", "在对应后端执行语法检查、ABAP Unit 和传输流程；VSM 不自动连接或修改 SAP 系统。"], url: "https://help.sap.com/docs/abap-cloud"},
    GuideEntry { id: "verse", name: "Verse · UEFN", languages: &["Verse"], host: "Unreal Editor for Fortnite (UEFN)", limit: "Verse 工具链随 UEFN/Fortnite 提供，不能独立用 VSM 切换；工程还受平台发布版本和资源兼容性约束。", steps: &["通过官方启动器安装相应 UEFN。", "在项目中记录 UEFN/Fortnite 版本和所需插件。", "使用对应编辑器构建和运行 Verse，并在升级前备份工程。"], url: "https://dev.epicgames.com/documentation/uefn/verse-language-reference"},
    GuideEntry { id: "plc", name: "PLC · ST / 梯形图", languages: &["Structured Text", "ST", "IEC 61131-3", "Ladder Diagram", "梯形图", "Instruction List", "SFC"], host: "CODESYS / TIA Portal / TwinCAT / OpenPLC 等", limit: "PLC 语言取决于厂商 IDE、目标运行时、设备描述及固件；更改 PATH 不会切换控制器上的运行时，也不保证各厂商方言兼容。", steps: &["选定 IDE、编译器版本、目标设备和固件。", "将工程、设备描述、库版本及构建指令纳入项目记录。", "先在仿真环境验证，再按设备维护流程部署；VSM 不自动刷固件或操作现场设备。"], url: "https://www.codesys.com/the-system/programming/"},
    GuideEntry { id: "angelscript", name: "AngelScript · 嵌入式脚本", languages: &["AngelScript"], host: "集成 AngelScript SDK 的应用或游戏引擎", limit: "语言运行时嵌入宿主；不同应用注册的 API、编译选项和 SDK 版本可能不同，没有通用的独立运行时切换。", steps: &["确认宿主应用及其 AngelScript SDK 版本。", "固定宿主构建、脚本 API 和 SDK 编译选项。", "使用宿主提供的脚本入口或测试程序执行；如项目自带独立 runner，可通过外部工具定义单独接入。"], url: "https://www.angelcode.com/angelscript/"},
    GuideEntry { id: "scratch", name: "Scratch", languages: &["Scratch"], host: "Scratch 网页编辑器 / Scratch Desktop", limit: "Scratch 由编辑器及其 VM 运行；VSM 不把编辑器版本伪装成可通过 PATH 切换的独立语言版本。", steps: &["选择官方网页编辑器或相应桌面版。", "记录编辑器版本、扩展、设备要求并保存项目文件。", "在目标编辑器中打开并测试项目；VSM 不替换项目 VM 或扩展。"], url: "https://scratch.mit.edu/download"},
    GuideEntry { id: "snap-language", name: "Snap!", languages: &["Snap!", "Snap Programming Language"], host: "Snap! 网页编辑器", limit: "此入口指编程语言 Snap!，不是 Linux Snap 包管理器；版本由网页或本地部署的编辑器决定。", steps: &["选择官方服务或固定版本的本地 Snap! 部署。", "记录编辑器版本和依赖库，导出项目备份。", "在对应编辑器中执行并验证项目。"], url: "https://snap.berkeley.edu/"},
    GuideEntry { id: "wolfram", name: "Wolfram Language", languages: &["Wolfram Language", "Mathematica"], host: "Mathematica / Wolfram Engine / WolframScript", limit: "实际计算版本由所选 Wolfram Kernel 及授权决定；仅替换 wolframscript 包装器不能证明 Kernel 已切换。", steps: &["安装并激活目标 Mathematica 或 Wolfram Engine。", "在宿主中选择准确的 Kernel 路径并记录版本；项目任务可使用已确认的完整可执行路径。", "运行 $Version 和项目测试确认所用 Kernel；VSM 不申请授权或静默启动 Kernel 探测。"], url: "https://reference.wolfram.com/language/"},
    GuideEntry { id: "sas", name: "SAS", languages: &["SAS"], host: "SAS Foundation / SAS Viya", limit: "SAS 版本与部署、产品组件及授权绑定；Viya 的服务端运行环境不能通过本机 PATH 切换。", steps: &["确定本机 Foundation 安装或 Viya 服务端及授权。", "记录版本、组件、编码、配置文件和连接目标。", "使用目标部署执行测试；VSM 不启动 SAS 会话探测或更改服务端配置。"], url: "https://documentation.sas.com/"},
    GuideEntry { id: "stata", name: "Stata", languages: &["Stata", "Mata"], host: "Stata / Stata SE / Stata MP", limit: "版本、产品版本和许可共同决定可用功能；VSM 不替换 Stata 授权文件或宣称已验证所有宿主版本。", steps: &["安装并激活目标版本与产品版本。", "在 do-file 中声明适当的 version，并记录实际宿主版本及插件。", "通过所选 Stata 完整路径运行测试或批处理；文件、数据与授权由用户管理。"], url: "https://www.stata.com/manuals/"},
    GuideEntry { id: "labview", name: "LabVIEW", languages: &["LabVIEW", "G Language", "G 图形化语言"], host: "NI LabVIEW / LabVIEW Runtime / 驱动及工具包", limit: "VI 的编辑与运行受 LabVIEW、运行时、驱动、工具包和许可证共同约束；选择运行时不会自动转换工程或部署硬件。", steps: &["安装匹配的 LabVIEW、运行时、驱动和工具包。", "记录工程版本、目标平台及所有依赖。", "在副本上验证工程转换及 VI 测试，硬件部署按现有维护流程执行。"], url: "https://www.ni.com/docs/en-US/bundle/labview/"},
    GuideEntry { id: "visual-basic6", name: "Visual Basic 6", languages: &["Visual Basic 6", "VB6", "Classic Visual Basic"], host: "Visual Basic 6 IDE / VB6 Runtime", limit: "VB6 与现代 VB.NET 是不同工具链；IDE、COM/ActiveX 组件及位数要求由宿主安装负责，VSM 不切换系统 COM 注册。", steps: &["准备符合授权与平台要求的 VB6 开发环境。", "记录运行库、COM/ActiveX 组件和工程编译设置。", "在隔离测试环境中编译验证；现代 VB.NET 请选 .NET SDK。"], url: "https://learn.microsoft.com/previous-versions/visualstudio/visual-basic-6/visual-basic-6-support-policy"},
    GuideEntry { id: "e-language", name: "易语言", languages: &["易语言", "E Language"], host: "易语言 IDE 与支持库", limit: "工程版本、IDE、支持库及授权共同决定兼容性；VSM 不独立安装或切换其系统组件。", steps: &["准备相应 IDE 版本及支持库。", "记录工程、支持库和编译配置，并保留可恢复副本。", "通过目标 IDE 或其官方命令行接口构建测试。"], url: "https://www.dywt.com.cn/"},
    GuideEntry { id: "oracle-sql", name: "Oracle · PL/SQL", languages: &["PL/SQL", "Oracle SQL"], host: "Oracle Database / SQLcl", limit: "PL/SQL 的实际编译与运行版本由 Oracle 服务端及兼容性设置决定；切换 SQL 客户端不会切换数据库引擎。", steps: &["准备正确的数据库服务、客户端及授权。", "记录服务端版本、兼容性设置、模式和连接目标。", "在目标数据库执行迁移及测试；VSM 不自动连接数据库或修改数据。"], url: "https://docs.oracle.com/en/database/"},
    GuideEntry { id: "tsql", name: "SQL Server · T-SQL", languages: &["T-SQL", "Transact-SQL"], host: "SQL Server / Azure SQL", limit: "T-SQL 能力取决于服务端版本、产品版本和数据库兼容级别；本机客户端版本不能替代服务端切换。", steps: &["选择正确的 SQL Server/Azure SQL 环境。", "记录服务端版本、兼容级别及连接配置。", "在测试库中验证迁移和查询；VSM 不修改服务或数据库。"], url: "https://learn.microsoft.com/sql/t-sql/language-reference"},
    GuideEntry { id: "dyalog", name: "Dyalog APL", languages: &["Dyalog APL"], host: "Dyalog APL", limit: "Dyalog 的工作区、运行时和授权需配套管理；GNU APL 的兼容入口不代表 Dyalog 已被独立适配。", steps: &["安装并授权目标 Dyalog。", "记录工作区格式、版本和所需组件。", "在对应宿主测试，保留升级前工作区副本。"], url: "https://docs.dyalog.com/"},
    GuideEntry { id: "kdb", name: "kdb+ / Q", languages: &["Q", "Kdb+", "QSQL"], host: "KX kdb+", limit: "Q 与数据库引擎、进程和授权配套；切换客户端不会切换已有服务进程或数据格式。Kona 由独立工具入口管理，不与 kdb+ 或 ngn/k 互相替代。", steps: &["安装并授权目标 kdb+ 版本。", "记录服务器、客户端、连接目标及数据格式要求。", "在测试环境验证版本与数据兼容性；VSM 不操作已有服务进程或数据库。"], url: "https://code.kx.com/q/"},
];

pub fn guide(name: &str) -> Option<HostGuide> {
    let entry = HOST_GUIDES.iter().find(|entry| entry.id == name)?;
    Some(HostGuide {
        id: entry.id.into(),
        name: entry.name.into(),
        languages: entry.languages.iter().map(|&lang| lang.into()).collect(),
        mode: "host".into(),
        host: entry.host.into(),
        limit: entry.limit.into(),
        steps: entry.steps.iter().map(|&step| step.into()).collect(),
        url: entry.url.into(),
    })
}

pub fn catalog_names() -> Vec<String> {
    crate::registry::names()
        .into_iter()
        .chain(guide_ids().map(str::to_owned))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

pub(crate) fn guide_ids() -> impl Iterator<Item = &'static str> {
    HOST_GUIDES.iter().map(|guide| guide.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{github_backend::catalog, registry::get};
    use reqwest::Url;
    #[test]
    fn host_guides_never_become_executable_plugins() {
        let mut seen = BTreeSet::new();
        for g in HOST_GUIDES {
            assert!(seen.insert(g.id));
            assert!(get(g.id).is_none());
            let u = Url::parse(g.url).unwrap();
            assert!(u.scheme() == "https" && u.host_str().is_some() && u.username().is_empty());
            assert!(!g.steps.is_empty() && !g.limit.is_empty());
            let row = catalog(g.id)
                .into_iter()
                .find(|row| row.name == g.id)
                .unwrap();
            assert!(!row.installable && row.commands.is_empty() && row.support.guide.is_some());
        }
        for query in [
            "VBA",
            "ABAP",
            "Verse",
            "梯形图",
            "WolframScript",
            "Viya",
            "Red/System",
            "Vale",
            "Kdb+",
        ] {
            assert!(!catalog(query).is_empty(), "{query}");
        }
        assert!(get("matlab").is_some());
        assert!(get("netlogo").is_some());
    }
}

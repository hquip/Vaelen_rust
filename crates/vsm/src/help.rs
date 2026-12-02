//! Port of `internal/cli/help.go`.

use vsm_plugin::registry::names;

const USAGE: &str = r#"vsm - 多语言版本管理器 (%s)

用法:
  vsm <命令> [参数]

命令:
  install   <tool> [version]   安装某工具版本（省略或 latest 装最新稳定版）
            [--path <目录>]      可选：装到自定义目录（建链接进 vsm，可正常切换/卸载）
            [--require-checksum] 没有发布方 SHA256 时拒绝安装
  install-root [目录|default]  查看/设置全局安装根目录（默认 ~/.vsm/installs）
  uninstall <tool> <version>   卸载某版本
  use [-g]  <tool> <version>   设为当前目录版本（写 .tool-versions）；-g 设为全局
  list      [tool]             列出已安装版本（* 为当前生效）
  list-all  <tool>             列出可安装的远端版本
  current                      显示各工具当前生效的版本及来源
  context [--json] [--check]    向 Agent/AI 报告项目要求、当前版本与建议命令（只读）
  run [--install-missing] -- <command> [args] 按项目版本自动执行（补装必须校验 SHA256）
  project init [--mode local|versions|docker] [--image 镜像] 为项目初始化隔离环境
  project status [--json]      显示项目环境
  db <命令>                   数据库版本、独立实例与数据管理（Docker / 原生）
  mcp [serve|config] --project <目录> [--read-only] MCP 服务或客户端配置
      config --client <客户端>                 Cursor / Claude / Codex / VS Code / Windsurf 配置
  which     <tool>             打印当前版本主命令的完整路径
  exec      <tool> [--] [args] 在当前解析版本环境下执行命令
  reshim                       为已安装工具重新生成 shim
  activate  <shell>            输出 shell 激活脚本（含进目录自动切换 hook）
  env       [shell]            输出当前目录应生效的环境（供 hook 调用，一般不手动用）
  path-init [shell]            新终端自动启用 vsm（Windows 写用户 PATH；macOS/Linux 写 ~/.zshrc 等）
  detect                       探测系统 PATH/环境变量中已安装的语言版本
  adopt [--all] <tool> [ver]   纳管系统已装版本（链接进 vsm，可 use/卸载，不动原目录）
  mirror    [auto|cn|off]      设置下载镜像（auto 优先代理 / cn 国内 / off 关闭）
  proxy     [url|off|system]   设置网络代理（http/https/socks5；off 直连 / system 自动检测）
  doctor    [--json]           环境体检（PATH 顺序、shim 完整性、hook、配置异常）
  shell     <tool> <version>   打开临时子 shell 使用某版本（不写任何配置）
  completion <shell>           输出 bash/zsh/fish/powershell 补全脚本
  size      [tool]             统计各版本占用的磁盘空间
  clean                        清理下载缓存
  version                      显示版本
  update [--check] [--gui]      从官方 GitHub 检查/校验并更新 VSM 自身
  logs [--tail N] [--level 级别] 查看日志；path / export <文件> / clear 管理日志
  lock [--platform os/arch,...] [--update|--check] 锁定工具链；install/run 支持 --locked
  tasks list|graph|run        项目任务、依赖、并行与内容缓存
  tools list|search|add        工具目录与 GitHub 安装来源
  help [command [subcommand]]  查看总览或指定命令的用法、选项与示例

  list / list-all / current / detect / doctor / size / clean / context 支持 --json 结构化输出

支持的工具: %s

示例:
  vsm install go 1.22.0
  vsm use go 1.22.0
  vsm exec go version
  vsm activate powershell
  vsm help install
  vsm help project init
"#;

struct Topic {
    summary: &'static str,
    aliases: &'static [&'static str],
    usage: &'static [&'static str],
    options: &'static [&'static str],
    subcommands: &'static [&'static str],
    examples: &'static [&'static str],
    notes: &'static [&'static str],
}

const TOPICS: &[(&str, Topic)] = &[
    ("db use", Topic { summary: "创建实例或选择数据库版本", aliases: &[], usage: &["vsm db use <数据库> <版本> [--name 实例] [--backend docker|native] [--port 端口] [--json]"], options: &[], subcommands: &[], examples: &["vsm db use postgres 17 --name dev --port 55432", "vsm db use mysql 8.4 --backend native --name mysql-dev --port 3307"], notes: &["配置新实例后使用 db start 启动；运行中的实例会切换并重启，数据按版本隔离。原生版本需先 adopt 完整安装目录。"] }),
    ("db switch", Topic { summary: "切换已有实例的数据库版本", aliases: &[], usage: &["vsm db switch <实例名> <版本> [--json]"], options: &[], subcommands: &[], examples: &["vsm db switch dev 18"], notes: &["保留旧版本数据，启动失败尝试恢复旧服务；不自动迁移旧数据。"] }),
    ("db start", Topic { summary: "启动数据库实例", aliases: &[], usage: &["vsm db start <实例名> [--json]"], options: &[], subcommands: &[], examples: &["vsm db start dev"], notes: &[] }),
    ("db stop", Topic { summary: "停止数据库实例并保留数据", aliases: &[], usage: &["vsm db stop <实例名> [--json]"], options: &[], subcommands: &[], examples: &["vsm db stop dev"], notes: &[] }),
    ("db list", Topic { summary: "列出数据库实例与状态", aliases: &[], usage: &["vsm db list [--json]"], options: &[], subcommands: &[], examples: &["vsm db list --json"], notes: &[] }),
    ("db status", Topic { summary: "列出数据库实例与状态", aliases: &[], usage: &["vsm db status [--json]"], options: &[], subcommands: &[], examples: &["vsm db status"], notes: &[] }),
    ("db engines", Topic { summary: "列出支持的数据库", aliases: &[], usage: &["vsm db engines"], options: &[], subcommands: &[], examples: &["vsm db engines"], notes: &[] }),
    ("db versions", Topic { summary: "列出已纳管的原生数据库版本", aliases: &[], usage: &["vsm db versions <数据库> [--json]"], options: &[], subcommands: &[], examples: &["vsm db versions postgres"], notes: &[] }),
    ("db logs", Topic { summary: "查看数据库实例最近日志", aliases: &[], usage: &["vsm db logs <实例名> [--json]"], options: &[], subcommands: &[], examples: &["vsm db logs dev"], notes: &[] }),
    ("db connection", Topic { summary: "显式显示含密码的本机连接地址", aliases: &[], usage: &["vsm db connection <实例名> [--json]"], options: &[], subcommands: &[], examples: &["vsm db connection dev"], notes: &[] }),
    ("db exec", Topic { summary: "通过该版本的数据库客户端执行参数", aliases: &[], usage: &["vsm db exec <实例名> -- <客户端参数>"], options: &[], subcommands: &[], examples: &["vsm db exec dev -- -c \"SELECT version()\"", "vsm db exec cache -- SET hello world"], notes: &["-- 后的选项属于数据库客户端，包括 --help / --json。"] }),
    ("db", Topic { summary: "数据库版本切换与独立实例管理", aliases: &["database"], usage: &["vsm db use <数据库> <版本> [--name 实例] [--backend docker|native] [--port 端口]", "vsm db switch <实例> <版本>", "vsm db start|stop|logs|connection <实例>", "vsm db list [--json]", "vsm db exec <实例> -- <客户端参数>"], options: &[], subcommands: &[], examples: &["vsm db use postgres 17 --name dev --port 55432", "vsm db start dev", "vsm db switch dev 18", "vsm adopt mysql --path D:\\mysql-8.4", "vsm db use mysql 8.4 --backend native --name local-mysql --port 3307"], notes: &["支持 postgres / mysql / mariadb / redis / valkey。Docker 自动拉取官方镜像并锁定摘要；原生使用已纳管的完整数据库程序。", "同实例按版本隔离数据；切回旧版本恢复旧数据。运行中切换会重启服务，失败尝试恢复旧版本。新版本不会自动迁移旧数据。", "仅监听 127.0.0.1；连接密码保存在本地私有凭据文件，connection 显式显示连接信息。停止服务保留数据。"] }),
    ("project import", Topic { summary: "预览或导入 mise 工具版本", aliases: &[], usage: &["vsm project import --from mise [--file 导出的JSON] [--apply]"], options: &[], subcommands: &[], examples: &["vsm project import --from mise", "vsm project import --from mise --file mise-tools.json --apply"], notes: &["默认只预览。--apply 创建新的 vsm.json，不覆盖已有文件。只导入工具版本，不复制任务或秘密变量。未指定文件时以 MISE_SAFE=1 调用 mise ls --current --json。"] }),
    ("lock", Topic { summary: "锁定项目工具链的具体安装包", aliases: &[], usage: &["vsm lock [--platform os/arch,...] [--update|--check] [--json]"], options: &["--platform  windows/amd64,linux/arm64 等目标", "--update  重新解析版本与包摘要", "--check  只检查锁文件与项目要求是否一致", "--json  结构化结果"], subcommands: &[], examples: &["vsm lock", "vsm lock --platform windows/amd64,darwin/arm64,linux/amd64", "vsm install --locked", "vsm run --locked -- go test ./..."], notes: &["安装包必须有发布方 SHA256 或 SHA512。普通 lock 保留已有锁定构建。提交 vsm.lock 后使用 install --locked。"] }),
    ("tasks", Topic { summary: "列出、规划或执行项目任务", aliases: &[], usage: &["vsm tasks list|graph [任务] [--json]", "vsm tasks run <任务...> [--jobs N] [--locked] [--no-cache] [--json] [--dry-run] [-- 参数]"], options: &[], subcommands: &[], examples: &["vsm tasks list", "vsm tasks run test --jobs 4", "vsm tasks run build --locked --json"], notes: &["任务在 vsm.json 中以命令参数数组声明。执行前需 project trust；依赖先完成，独立任务可并行。"] }),
    ("tasks list", Topic { summary: "列出项目任务", aliases: &[], usage: &["vsm tasks list [--json]"], options: &[], subcommands: &[], examples: &["vsm tasks list --json"], notes: &[] }),
    ("tasks graph", Topic { summary: "查看任务依赖执行顺序", aliases: &[], usage: &["vsm tasks graph [任务...] [--json]"], options: &[], subcommands: &[], examples: &["vsm tasks graph build --json"], notes: &[] }),
    ("tasks run", Topic { summary: "执行任务及其依赖", aliases: &[], usage: &["vsm tasks run <任务...> [--jobs 1–16] [--locked] [--no-cache] [--dry-run] [--json] [-- 参数]"], options: &[], subcommands: &[], examples: &["vsm tasks run test", "vsm tasks run build --locked --jobs 4"], notes: &["默认最多并行 4 个任务。超时终止进程树，依赖失败阻止下游；只有声明 inputs 和 outputs 的任务会使用内容缓存。"] }),
    ("tools", Topic { summary: "查找工具、查看接入要求及添加 GitHub 安装来源", aliases: &[], usage: &["vsm tools list|search [关键词] [--json]", "vsm tools info <名称> [--json]", "vsm tools add <名称> github:owner/repo [--command 命令] [--bin 子目录] [--match 资产关键词]"], options: &[], subcommands: &[], examples: &["vsm tools search python", "vsm tools info vba", "vsm tools add ripgrep github:BurntSushi/ripgrep --command rg --match msvc"], notes: &["GitHub 自动匹配当前平台的官方发布包；资产含 SHA256 且匹配唯一时才安装。不会执行第三方安装脚本。", "宿主入口仅提供要求和步骤；用户标注版本的本机工具需明确提供版本标识。"] }),
    ("tools list", Topic { summary: "查看工具目录", aliases: &[], usage: &["vsm tools list [--json]"], options: &[], subcommands: &[], examples: &["vsm tools list --json"], notes: &[] }),
    ("tools search", Topic { summary: "按名称或安装来源搜索工具", aliases: &[], usage: &["vsm tools search [关键词] [--json]"], options: &[], subcommands: &[], examples: &["vsm tools search github --json"], notes: &[] }),
    ("tools info", Topic { summary: "查看工具能力或宿主接入说明", aliases: &[], usage: &["vsm tools info <名称> [--json]"], options: &[], subcommands: &[], examples: &["vsm tools info vba", "vsm tools info abap --json"], notes: &["宿主接入和未适配指南不会生成 shim，也不代表可独立切换版本。"] }),
    ("tools guide", Topic { summary: "查看语言接入说明", aliases: &[], usage: &["vsm tools guide <名称> [--json]"], options: &[], subcommands: &[], examples: &["vsm tools guide verse"], notes: &[] }),
    ("tools add", Topic { summary: "添加 GitHub 发布工具", aliases: &[], usage: &["vsm tools add <名称> github:owner/repo [--command 命令] [--bin 子目录] [--match 关键词]"], options: &[], subcommands: &[], examples: &["vsm tools add ripgrep github:BurntSushi/ripgrep --command rg --match msvc"], notes: &["定义保存在全局 plugins，不覆盖已有工具。新进程自动加载。多个资产无法唯一匹配时拒绝猜测。"] }),
    ("project configure", Topic { summary: "创建统一项目配置", aliases: &[], usage: &["vsm project configure"], options: &[], subcommands: &[], examples: &["vsm project configure"], notes: &["生成 vsm.json，导入已声明工具并为 Go/Node 项目添加任务示例；保留已有配置。"] }),
    ("project trust", Topic { summary: "信任已检查的项目配置", aliases: &[], usage: &["vsm project trust"], options: &[], subcommands: &[], examples: &["vsm project trust"], notes: &["信任绑定本机项目路径及 vsm.json/env_files 内容；修改后失效。MCP 不能授予信任。"] }),
    ("project inspect", Topic { summary: "查看项目配置概况", aliases: &[], usage: &["vsm project inspect [--json]"], options: &[], subcommands: &[], examples: &["vsm project inspect --json"], notes: &["报告工具、任务和环境变量名称，不返回环境变量值。"] }),
    ("logs path", Topic { summary: "显示全局日志目录", aliases: &[], usage: &["vsm logs path"], options: &[], subcommands: &[], examples: &["vsm logs path"], notes: &["只输出路径，不创建目录；不受项目配置或自定义安装目录影响。"] }),
    ("logs export", Topic { summary: "导出全部保留日志", aliases: &[], usage: &["vsm logs export <新文件.jsonl>"], options: &[], subcommands: &[], examples: &["vsm logs export vsm-report.jsonl"], notes: &["导出 JSON Lines 文件，不覆盖已有文件，不支持导出到活动日志目录。"] }),
    ("logs clear", Topic { summary: "清理 VSM 运行日志", aliases: &[], usage: &["vsm logs clear"], options: &[], subcommands: &[], examples: &["vsm logs clear"], notes: &["仅删除主日志及轮换备份；保留工具、项目配置、下载缓存及其它文件。"] }),
    ("logs diagnose", Topic { summary: "记录当前终端的版本选择和命令顺序", aliases: &[], usage: &["vsm logs diagnose [tool]"], options: &[], subcommands: &[], examples: &["vsm logs diagnose java", "vsm logs diagnose"], notes: &["在出现问题的原终端执行，记录全局默认、有效版本、配置来源、PATH 前部和候选命令路径。", "只读取路由与配置，不运行语言程序，不修改 PATH；随后可用 logs export 导出。"] }),
    ("logs", Topic { summary: "查看、导出和清理本地诊断日志", aliases: &[], usage: &["vsm logs [--tail N] [--level debug|info|warn|error] [--json]", "vsm logs path", "vsm logs diagnose [tool]", "vsm logs export <新文件.jsonl>", "vsm logs clear"], options: &["--tail N  最近 N 条，默认 100，范围 1–1000", "--level  最低显示级别，默认显示所有已记录级别", "--json  输出目录、级别、文件和记录"], subcommands: &[], examples: &["vsm logs --tail 50 --level error", "vsm logs --json", "vsm logs export vsm-diagnostics.jsonl", "vsm logs clear"], notes: &["日志位于全局 VSM_HOME/logs（默认 ~/.vsm/logs），每个文件最多 2 MiB，保留 3 个备份。", "界面及文本日志显示本地时间和时区偏移；--json 和 export 保留 UTC（Z 表示 UTC）。", "VSM_LOG_LEVEL=debug|info|warn|error|off 控制记录级别，默认 info。off 关闭新日志，不删除旧日志。", "不记录完整命令参数、子进程输出、MCP 请求正文或完整环境；激活诊断只记录 PATH 前部、候选程序、PATHEXT、运行时 HOME 和版本覆盖变量。URL 凭据、查询参数及常见密钥会脱敏。", "cmd 初始化自动记录 PATH 调整前后，受控验证与用户会话分别标记；同次操作和初始化会话可按编号关联。", "export 导出全部保留日志到新文件，不覆盖已有文件；分享前请检查其中的本地路径。clear 只清理 VSM 日志。"] }),
    ("update", Topic { summary: "从官方 GitHub 更新 VSM 自身", aliases: &[], usage: &["vsm update [--check] [--version <版本>] [--gui] [--json]"], options: &["--check  仅检查可用版本，不修改程序", "--version <版本>  指定稳定版；不会降级", "--gui  同时更新相邻 GUI（macOS 应用内自动整体更新）", "--json  输出结构化结果"], subcommands: &[], examples: &["vsm update --check", "vsm update", "vsm update --gui"], notes: &["校验官方 SHA256 后替换，失败恢复旧程序；不修改语言安装、项目配置或 AI 设置。", "更新时在 stderr 显示下载进度、速度和校验阶段；--json 保持纯结构化输出。", "Windows 使用中的旧文件可能保留备份，退出旧程序后可删除；目录需要可写。"] }),
    ("install", Topic { summary: "下载并安装指定工具的版本", aliases: &["i"], usage: &["vsm install <tool> [version] [--path <目录>] [--require-checksum]", "vsm install --locked"], options: &["--path, -p <目录>  自定义安装位置", "--require-checksum  发布方缺少 SHA256/SHA512 时拒绝安装"], subcommands: &[], examples: &["vsm install go 1.25.11", "vsm install node 22 --require-checksum", "vsm install go 1.25.11 --path \"D:\\sdk\""], notes: &["省略版本或使用 latest 安装最新稳定版；支持数字前缀，如 node 22。", "local 项目在项目内安装；Docker 项目的工具由镜像提供。"] }),
    ("uninstall", Topic { summary: "卸载指定工具版本", aliases: &["rm"], usage: &["vsm uninstall <tool> <version>"], options: &[], subcommands: &[], examples: &["vsm uninstall go 1.25.11"], notes: &["删除 VSM 管理的安装；纳管的系统版本只删除链接，保留原始文件。"] }),
    ("use", Topic { summary: "设置项目或全局默认版本", aliases: &["u"], usage: &["vsm use [-g] <tool> <version>"], options: &["-g, --global  设置全局默认版本"], subcommands: &[], examples: &["vsm use go 1.25.11", "vsm use -g node 22"], notes: &["默认写入当前目录的 .tool-versions；此命令不会下载工具。", "支持具体版本、数字前缀和 latest；本地隔离项目应设置项目版本。", "全局设置会重建 shim；终端需要 activate 或 path-init 配置的启动钩子，项目配置和 VSM_<TOOL>_VERSION 仍优先于全局。"] }),
    ("list", Topic { summary: "列出已安装版本", aliases: &["ls"], usage: &["vsm list [tool] [--json]"], options: &["--json  输出结构化 JSON"], subcommands: &[], examples: &["vsm list", "vsm list go --json"], notes: &["省略工具时列出所有支持的工具；* 标记当前生效版本。"] }),
    ("list-all", Topic { summary: "查询远端可安装版本", aliases: &["list-remote"], usage: &["vsm list-all <tool> [--json]"], options: &["--json  输出结构化 JSON"], subcommands: &[], examples: &["vsm list-all node", "vsm list-all go --json"], notes: &["此命令需要访问工具发布方的版本元数据。"] }),
    ("current", Topic { summary: "查看当前生效版本及来源", aliases: &[], usage: &["vsm current [--all] [--json]"], options: &["--all  同时显示未启用的工具", "--json  输出结构化 JSON"], subcommands: &[], examples: &["vsm current", "vsm current --all", "vsm current --json"], notes: &[] }),
    ("context", Topic { summary: "读取供 AI / Agent 使用的项目工具链上下文", aliases: &[], usage: &["vsm context [--json] [--check]"], options: &["--json  输出版本要求、来源、状态与建议命令", "--check  环境未就绪或存在冲突时返回非零退出码"], subcommands: &[], examples: &["vsm context --json", "vsm context --json --check"], notes: &["只读操作，不安装工具，也不修改项目或父终端环境。"] }),
    ("run", Topic { summary: "使用项目要求的完整工具链执行命令", aliases: &[], usage: &["vsm run [--install-missing] [--locked] [--env KEY=VALUE] -- <command> [args...]"], options: &["--install-missing  先补装缺失工具，强制验证发布方 SHA256/SHA512", "--require-checksum  兼容选项；自动补装始终要求 SHA256/SHA512", "--  分隔 VSM 选项与子命令"], subcommands: &[], examples: &["vsm run -- go test ./...", "vsm run --install-missing -- python app.py", "vsm run -- node --help"], notes: &["按项目隔离模式执行并透传子进程退出码，不修改父终端。", "-- 之后的 -h / --help 会原样传给子命令。"] }),
    ("project", Topic { summary: "管理每项目独立环境", aliases: &[], usage: &["vsm project <init|status> [选项]"], options: &[], subcommands: &["init    初始化环境，默认 local", "status  查看环境状态"], examples: &["vsm project init", "vsm project status --json"], notes: &["使用 vsm help project init 或 vsm help project status 查看子命令详情。"] }),
    ("project init", Topic { summary: "为当前项目初始化环境", aliases: &[], usage: &["vsm project init [--mode local|versions|docker] [--image <镜像>]"], options: &["--mode <模式>  local（默认）：独立工具/缓存/venv；versions：共享工具；docker：容器执行", "--image <镜像>  Docker 模式必填，镜像需包含项目工具链"], subcommands: &[], examples: &["vsm project init", "vsm project init --mode versions", "vsm project init --mode docker --image golang:1.25.11"], notes: &["写入当前项目 .vsm/project.json；已有环境不能被此命令静默切换模式。"] }),
    ("project status", Topic { summary: "查看当前项目的环境状态", aliases: &[], usage: &["vsm project status [--json]"], options: &["--json  输出初始化状态、隔离模式和项目配置"], subcommands: &[], examples: &["vsm project status --json"], notes: &[] }),
    ("mcp", Topic { summary: "启动 MCP 服务或生成 AI 客户端配置", aliases: &[], usage: &["vsm mcp [serve|config] --project <目录> [选项]"], options: &["--project <目录>  必填，绑定的项目目录", "--read-only  仅开放查看工具"], subcommands: &["serve   启动绑定项目的 stdio 服务（默认）", "config  生成客户端 JSON / TOML 配置"], examples: &["vsm mcp config --project /path/to/app --client cursor", "vsm mcp serve --project /path/to/app"], notes: &["使用 vsm help mcp serve 或 vsm help mcp config 查看子命令详情。"] }),
    ("mcp serve", Topic { summary: "启动绑定单个项目的 MCP stdio 服务", aliases: &[], usage: &["vsm mcp serve --project <目录> [--read-only]"], options: &["--project <目录>  必填，AI 管理操作绑定此项目", "--read-only  仅提供 3 个查看工具；默认提供 7 个工具"], subcommands: &[], examples: &["vsm mcp serve --project /path/to/app --read-only"], notes: &["通常由 AI 客户端按生成的配置自动启动；stdout 仅用于 MCP 协议。"] }),
    ("mcp config", Topic { summary: "生成指定 AI 客户端的 MCP 配置", aliases: &[], usage: &["vsm mcp config --project <目录> [--client <客户端>] [--read-only]"], options: &["--project <目录>  必填，绑定的项目目录", "--client <客户端>  cursor / claude-desktop / claude-code / codex / vscode / windsurf / generic（默认）", "--read-only  生成只读连接配置"], subcommands: &[], examples: &["vsm mcp config --project /path/to/app --client codex", "vsm mcp config --project \"D:\\work\\app\" --client vscode --read-only"], notes: &["配置写到 stdout，不会覆盖客户端设置。Codex 输出 TOML，其余预设输出对应 JSON。"] }),
    ("which", Topic { summary: "打印当前版本主命令的路径", aliases: &[], usage: &["vsm which <tool>"], options: &[], subcommands: &[], examples: &["vsm which go", "vsm which node"], notes: &[] }),
    ("exec", Topic { summary: "在所选工具版本环境中执行命令", aliases: &["x"], usage: &["vsm exec <tool> [args...]", "vsm exec <tool> -- <command> [args...]"], options: &["--  指定在该工具环境中执行的其它命令"], subcommands: &[], examples: &["vsm exec go version", "vsm exec node -- npm --version", "vsm exec node --help"], notes: &["透传子进程退出码。工具名之后的 -h / --help 属于子进程；查看 VSM 帮助请用 vsm help exec 或 vsm exec --help。"] }),
    ("reshim", Topic { summary: "为已安装工具重新生成 shim", aliases: &[], usage: &["vsm reshim"], options: &[], subcommands: &[], examples: &["vsm reshim"], notes: &["在当前 VSM 数据目录重新生成命令垫片，并移除不再对应已安装工具的垫片。"] }),
    ("activate", Topic { summary: "输出 shell 自动切换脚本", aliases: &[], usage: &["vsm activate [shell]"], options: &[], subcommands: &[], examples: &["eval \"$(vsm activate bash)\"", "vsm activate powershell | Out-String | Invoke-Expression"], notes: &["默认 bash；支持 bash / sh / zsh / fish / powershell / pwsh / cmd。", "此命令只输出脚本，需要由目标 shell 加载。"] }),
    ("env", Topic { summary: "输出当前目录对应的 shell 环境", aliases: &[], usage: &["vsm env [shell]"], options: &[], subcommands: &[], examples: &["vsm env bash", "vsm env powershell"], notes: &["默认 bash；支持 bash / sh / zsh / fish / powershell / pwsh / cmd。", "通常由 activate 安装的 hook 调用。"] }),
    ("path-init", Topic { summary: "让新终端自动启用 VSM", aliases: &[], usage: &["vsm path-init [shell]", "vsm path-init --command-only"], options: &["--command-only  Windows：只注册全局 vsm 命令、用户 PATH 和 cmd 自动加载，不改语言配置；可在隔离项目内使用"], subcommands: &[], examples: &["vsm path-init", "vsm path-init zsh"], notes: &["Windows 默认写入用户 PATH，并配置 cmd AutoRun 与 PowerShell 启动钩子；保留已有启动命令和自定义 prompt。path-init cmd 只配置 cmd 与用户 PATH。", "cmd 启动时将 shims 前置；已通过 VSM 的 cmd 后续全局切换无需重开。尚未激活的已有 cmd 需加载一次返回的命令；/D 跳过 AutoRun，支持 /V:ON 和 /V:OFF。", "不改系统 PATH 或执行策略。cmd 启动配置存于 HKCU\\Software\\Microsoft\\Command Processor，原命令保存在 VSM.AutoRun.Previous；不要手动删除原有命令。", "macOS / Linux 配置对应 shell 的启动文件。local / docker 项目使用 vsm run，不持久添加项目工具目录。"] }),
    ("detect", Topic { summary: "探测系统中已有的语言运行时", aliases: &[], usage: &["vsm detect [--json]"], options: &["--json  输出结构化 JSON"], subcommands: &[], examples: &["vsm detect", "vsm detect --json"], notes: &["扫描 PATH 和相关环境变量，不自动纳管或安装。"] }),
    ("adopt", Topic { summary: "将系统已有运行时链接到 VSM 管理", aliases: &[], usage: &["vsm adopt <tool> [version] [可执行路径]", "vsm adopt <tool> --path <目录或可执行文件> [--name <标识>]", "vsm adopt --all"], options: &["--all, -a  纳管全部检测到且可用的版本", "--path <路径>  检查并纳管 PATH 之外的安装目录或主命令", "--name <标识>  为安装或 Conda 环境指定独立管理标识"], subcommands: &[], examples: &["vsm adopt go", "vsm adopt go 1.25.11 /opt/go/bin/go", "vsm adopt python --path /opt/miniconda3/envs/science --name conda-science", "vsm adopt maven --path /opt/maven", "vsm adopt --all"], notes: &["创建链接，保留原始安装；local / docker 隔离模式拒绝纳管宿主机运行时。", "Conda Python 环境分别保留依赖，使用其完整管理标识选择；普通版本范围不会自动选中 Conda 环境。", "Red、Vale、Kona、UCBLogo 需用 --name 手动提供版本标识；VSM 仅核验路径，不自动读取或验证软件版本。"] }),
    ("mirror", Topic { summary: "查看或设置下载镜像", aliases: &[], usage: &["vsm mirror [auto|cn|off|custom]", "vsm mirror set <go|node|java|npm|github|github-api> <URL>", "vsm mirror unset <源>", "vsm mirror list [--json]"], options: &["--json  输出镜像配置"], subcommands: &[], examples: &["vsm mirror auto", "vsm mirror list --json", "vsm mirror set github https://mirror.example/", "vsm mirror set node https://mirror.example/node/"], notes: &["省略参数查看设置；默认 auto 优先代理、无代理时使用国内源；cn 固定启用国内镜像，off 关闭镜像。", "github 基地址作为代理前缀；java 使用 Adoptium 镜像根目录（例如 https://mirrors.tuna.tsinghua.edu.cn/Adoptium/）；其余源替换对应上游基地址。", "cn 对 JDK 启用清华镜像；失败时回退官方文件，并使用同一官方 SHA256。", "发布方 SHA256 仍从原站获取。npm 源通过 vsm run 的子进程环境生效，不改 .npmrc。"] }),
    ("proxy", Topic { summary: "查看或设置网络代理", aliases: &[], usage: &["vsm proxy [url|off|system]", "vsm proxy --json"], options: &[], subcommands: &[], examples: &["vsm proxy", "vsm proxy http://127.0.0.1:7890", "vsm proxy system"], notes: &["支持 http / https / socks5 / socks5h；off 强制直连，system 自动检测代理环境变量、系统本机代理和常见端口。", "VSM_PROXY 环境变量优先于保存的设置；不带参数查看当前配置。"] }),
    ("install-root", Topic { summary: "查看或设置全局安装根目录", aliases: &[], usage: &["vsm install-root [目录|default]"], options: &[], subcommands: &[], examples: &["vsm install-root", "vsm install-root \"D:\\sdk\"", "vsm install-root default"], notes: &["省略参数查看设置；default 恢复默认目录。此命令不搬迁已安装工具。", "目标目录缺少当前可用的全局版本时拒绝更改；先准备对应版本，或保留原查找目录。已失效的查找目录可恢复到包含原版本的目录。"] }),
    ("doctor", Topic { summary: "诊断 PATH、shim、hook 和配置问题", aliases: &[], usage: &["vsm doctor [--json]"], options: &["--json  输出结构化诊断结果"], subcommands: &[], examples: &["vsm doctor", "vsm doctor --json"], notes: &[] }),
    ("completion", Topic { summary: "输出 shell 命令补全脚本", aliases: &[], usage: &["vsm completion <bash|zsh|fish|powershell>"], options: &[], subcommands: &[], examples: &["eval \"$(vsm completion bash)\"", "vsm completion fish | source", "vsm completion powershell | Out-String | Invoke-Expression"], notes: &["powershell 也可写为 pwsh；将输出脚本加载到对应 shell。"] }),
    ("shell", Topic { summary: "打开使用指定工具版本的临时 shell", aliases: &[], usage: &["vsm shell <tool> <version> [shell]"], options: &[], subcommands: &[], examples: &["vsm shell go 1.25.11", "vsm shell node 22 bash"], notes: &["使用已安装版本，不写版本配置；退出子 shell 后返回原环境。"] }),
    ("size", Topic { summary: "统计安装目录和下载缓存占用", aliases: &[], usage: &["vsm size [tool] [--json]"], options: &["--json  输出结构化空间统计"], subcommands: &[], examples: &["vsm size", "vsm size go --json"], notes: &[] }),
    ("clean", Topic { summary: "清理下载缓存", aliases: &[], usage: &["vsm clean [--json]"], options: &["--json  输出清理数量与释放空间"], subcommands: &[], examples: &["vsm clean", "vsm clean --json"], notes: &["仅清理下载缓存，保留已安装工具与项目依赖。"] }),
    ("version", Topic { summary: "显示 VSM 版本", aliases: &["-v", "--version"], usage: &["vsm version"], options: &[], subcommands: &[], examples: &["vsm version"], notes: &[] }),
    ("help", Topic { summary: "查看命令的详细帮助", aliases: &["-h", "--help"], usage: &["vsm help [command [subcommand]]", "vsm <command> --help"], options: &[], subcommands: &[], examples: &["vsm help install", "vsm install --help", "vsm help project init", "vsm help mcp config"], notes: &["不指定命令显示总览；支持命令别名。帮助不会初始化环境或执行命令。"] }),
];

pub(crate) fn known(name: &str) -> bool {
    TOPICS.iter().any(|(command, _)| *command == name)
}

pub(crate) fn canonical_command(name: &str) -> &str {
    TOPICS
        .iter()
        .find(|(_, topic)| topic.aliases.contains(&name))
        .map_or(name, |(command, _)| command)
}

pub(crate) fn help_topic_for_args<'a>(
    command: &'a str,
    args: &'a [String],
) -> Option<Vec<&'a str>> {
    let is_help = |arg: &str| matches!(arg, "-h" | "--help");
    if command == "exec" {
        return (args.len() == 1 && is_help(&args[0])).then(|| vec![command]);
    }
    if !args
        .iter()
        .take_while(|arg| arg.as_str() != "--")
        .any(|arg| is_help(arg))
    {
        return None;
    }
    let mut topic = vec![command];
    if matches!(
        command,
        "project" | "mcp" | "logs" | "tasks" | "tools" | "db"
    ) {
        if let Some(first) = args.first().filter(|arg| !arg.starts_with('-')) {
            topic.push(first);
        }
    }
    Some(topic)
}

pub(crate) fn print_usage() {
    let mut parts = USAGE.split("%s");
    print!(
        "{}{}{}{}{}",
        parts.next().unwrap_or_default(),
        vsm_buildinfo::display_version(),
        parts.next().unwrap_or_default(),
        names().join(", "),
        parts.next().unwrap_or_default()
    );
}

pub(crate) fn print_command_help(args: &[&str]) -> i32 {
    let Some((first, rest)) = args.split_first() else {
        print_usage();
        return 0;
    };
    let name = std::iter::once(canonical_command(first))
        .chain(rest.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    let Some((_, help)) = TOPICS.iter().find(|(topic, _)| *topic == name) else {
        eprintln!(
            "未知帮助主题: {}\n运行 vsm help 查看命令列表，或 vsm help <command> 查看指定命令。",
            args.join(" ")
        );
        return 1;
    };
    println!("vsm {name} - {}", help.summary);
    if !help.aliases.is_empty() {
        println!("别名: {}", help.aliases.join(", "));
    }
    print_section("用法", help.usage);
    print_section("子命令", help.subcommands);
    print_section(
        "选项",
        &[help.options, &["-h, --help  查看本命令帮助"]].concat(),
    );
    print_section("说明", help.notes);
    print_section("示例", help.examples);
    0
}

fn print_section(title: &str, lines: &[&str]) {
    if !lines.is_empty() {
        println!("\n{title}:");
        for line in lines {
            println!("  {line}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_listed_command_has_detailed_help() {
        for line in USAGE
            .split_once("\n命令:\n")
            .unwrap()
            .1
            .split("\n  list /")
            .next()
            .unwrap()
            .lines()
        {
            if let Some(name) = line
                .strip_prefix("  ")
                .and_then(|line| line.split_once(' '))
                .map(|(name, _)| name)
                .filter(|name| {
                    !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                })
            {
                let (_, topic) = TOPICS.iter().find(|(topic, _)| *topic == name).unwrap();
                assert!(
                    !topic.summary.is_empty()
                        && !topic.usage.is_empty()
                        && !topic.examples.is_empty(),
                    "{name}"
                );
            }
        }
        let mut aliases = HashSet::new();
        for (_, topic) in TOPICS {
            for alias in topic.aliases {
                assert!(aliases.insert(alias) && !known(alias), "{alias}");
            }
        }
    }
}

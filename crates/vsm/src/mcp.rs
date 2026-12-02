//! Port of `internal/cli/mcp.go` (piece 11).

use std::{
    collections::BTreeMap,
    env,
    io::{self, Read},
    path::Path,
    process::{Command, Stdio},
    sync::LazyLock,
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};
use vsm_core::{
    lockfile::parse_target,
    project::{find_project_bounded, project_directory},
    project_command::look_path,
    safety::same_dir,
    tasks::{run_tasks_in_project, TaskOptions, TaskReport},
};
use vsm_mcpserver::{
    cancel_process, configure_process,
    server::{tool_result, CancellationToken, Result as ToolResult, Server, Tool},
};
use vsm_plugin::{registry::get, Target};

use crate::commands::unsupported;

pub(crate) fn mcp(args: &[String]) -> Result<()> {
    let (operation, args) = match args.split_first() {
        Some((first, rest)) if matches!(first.as_str(), "serve" | "config") => {
            (first.as_str(), rest)
        }
        _ => ("serve", args),
    };
    let (mut project, mut client, mut read_only) = ("", "", false);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--project" => project = args.next().context("--project needs a directory")?,
            "--read-only" => read_only = true,
            "--client" if operation == "config" => client = args.next().filter(|arg| !arg.is_empty() && !arg.starts_with("--")).context("--client needs a client name")?,
            "--client" => bail!("--client 仅用于 vsm mcp config"),
            _ => bail!("用法: vsm mcp [serve|config] --project <目录> [--read-only]；config 可加 --client cursor|claude-desktop|claude-code|codex|vscode|windsurf|generic"),
        }
    }
    if project.is_empty() {
        bail!("MCP requires an explicit --project directory");
    }
    let root = project_directory(project)?;
    let exe = env::current_exe()?;
    if operation == "config" {
        let mut args = vec![
            "mcp".into(),
            "serve".into(),
            "--project".into(),
            root.to_string_lossy().into_owned(),
        ];
        if read_only {
            args.push("--read-only".into());
        }
        let configuration = vsm_mcpconfig::config::generate(
            client,
            &Target::current().os,
            &exe.to_string_lossy(),
            &args,
        )?;
        print!("{}", configuration.content);
        return Ok(());
    }
    let tools = mcp_tools(read_only);
    let call = |token: &CancellationToken, name: &str, raw: &RawValue| {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .context("unknown MCP tool")?;
        mcp_call(token, &exe, &root, tool, raw)
    };
    Server {
        version: vsm_buildinfo::VERSION.into(),
        tools: tools.clone(),
        call,
    }
    .serve(&CancellationToken::new(), io::stdin().lock(), io::stdout())
}

fn mcp_tools(read_only: bool) -> Vec<Tool> {
    let field = |description: &str| json!({"type":"string", "description":description});
    let timeout = json!({"type":"integer","minimum":1,"maximum":600});
    let install_timeout = json!({"type":"integer","minimum":1,"maximum":600,"default":600});
    let make =
        |name: &str, description: &str, properties: Value, required: &[&str], read: bool| Tool {
            name: name.into(),
            description: description.into(),
            input_schema: Some(BTreeMap::from([
                ("type".into(), json!("object")),
                ("properties".into(), properties),
                ("required".into(), json!(required)),
                ("additionalProperties".into(), json!(false)),
            ])),
            annotations: Some(BTreeMap::from([
                ("readOnlyHint".into(), json!(read)),
                ("destructiveHint".into(), json!(!read)),
                ("idempotentHint".into(), json!(read)),
                ("openWorldHint".into(), json!(!read)),
            ])),
        };
    let mut tools = vec![
        make("vsm_context", "Read the bound project's required, resolved and active language versions. No configuration changes.", json!({}), &[], true),
        make("vsm_project_status", "Read project isolation mode, paths and Docker image.", json!({}), &[], true),
        make("vsm_list", "List installed versions in this project's environment.", json!({"tool":field("Optional registered tool name")}), &[], true),
        make("vsm_project_inspect", "Inspect workspace tools, task graph and environment names; environment values are redacted.", json!({}), &[], true),
        make("vsm_tasks", "Read named tasks and dependency graph without running them.", json!({}), &[], true),
        make("vsm_lock_status", "Check whether vsm.lock matches the bound project requirements.", json!({}), &[], true),
        make("vsm_catalog", "Search registered tools and available installation backends.", json!({"query":field("Optional search term")}), &[], true),
    ];
    if !read_only {
        tools.extend([
            make("vsm_lock", "Create or refresh vsm.lock from official publisher metadata for selected platforms.", json!({"platforms":{"type":"array","items":field("os/arch")},"update":{"type":"boolean"},"timeout_seconds":install_timeout}), &[], false),
            make("vsm_install_locked", "Install exact verified lockfile artifacts into a local project environment.", json!({"timeout_seconds":install_timeout}), &[], false),
            make("vsm_task_run", "Run a user-trusted named task and its dependencies. MCP cannot grant trust. Returns task results, bounded output and exit status.", json!({"task":field("Task name"),"args":{"type":"array","items":field("Literal argument")},"jobs":{"type":"integer","minimum":1,"maximum":16},"locked":{"type":"boolean"},"no_cache":{"type":"boolean"},"timeout_seconds":timeout}), &["task"], false),
            make("vsm_project_init", "Initialize one environment for the bound project. local is the default; docker needs an explicit image.", json!({"mode":{"type":"string","enum":["local","versions","docker"]},"image":field("Docker image containing the required toolchains")}), &[], false),
            make("vsm_use", "Set a concrete version or numeric prefix in the bound project's .tool-versions. Does not change system settings.", json!({"tool":field("Registered language/tool name"),"version":field("Concrete version, numeric prefix or latest")}), &["tool","version"], false),
            make("vsm_install", "Install a verified tool version in a local project environment. Publisher SHA256 is required. timeout_seconds: 1..600; default 600.", json!({"tool":field("Registered tool name"),"version":field("Version or latest"),"timeout_seconds":install_timeout}), &["tool"], false),
            make("vsm_run", "Execute a command using this project's toolchains. This runs project code and can modify project files. Local mode is an environment boundary, not an OS sandbox.", json!({"command":field("Command name, e.g. go, node or python"),"args":{"type":"array","items":{"type":"string"}},"install_missing":{"type":"boolean"},"locked":{"type":"boolean"},"timeout_seconds":timeout}), &["command"], false),
        ]);
    }
    tools
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Arguments {
    task: String,
    query: String,
    jobs: u32,
    locked: bool,
    no_cache: bool,
    update: bool,
    platforms: Vec<String>,
    tool: String,
    version: String,
    mode: String,
    image: String,
    command: String,
    args: Vec<String>,
    install_missing: bool,
    timeout_seconds: u64,
}

fn mcp_call(
    token: &CancellationToken,
    exe: &Path,
    root: &Path,
    tool: &Tool,
    raw: &RawValue,
) -> Result<ToolResult> {
    let supplied: BTreeMap<String, Value> =
        serde_json::from_str(raw.get()).context("arguments must be an object")?;
    let name = tool.name.as_str();
    let properties = tool
        .input_schema
        .as_ref()
        .and_then(|schema| schema.get("properties"))
        .and_then(Value::as_object)
        .context("missing MCP schema")?;
    for key in supplied.keys() {
        if !properties.contains_key(key) {
            bail!("unexpected argument {key:?} for {name}");
        }
    }
    let params: Arguments = serde_json::from_str(raw.get()).context("invalid arguments")?;
    let timeout = if supplied.contains_key("timeout_seconds") {
        params.timeout_seconds
    } else if matches!(name, "vsm_install" | "vsm_install_locked" | "vsm_lock") {
        600
    } else {
        120
    };
    if !(1..=600).contains(&timeout) {
        bail!("timeout_seconds must be 1..600");
    }
    if !params.tool.is_empty() && get(&params.tool).is_none() {
        return Err(unsupported(&params.tool));
    }
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(latest|(?:temurin-|zulu-)?[0-9][0-9A-Za-z._+-]*)$").unwrap()
    });
    if !params.version.is_empty() && !VERSION.is_match(&params.version) {
        bail!("version must be a concrete version, numeric prefix or latest");
    }
    let project =
        find_project_bounded(root, Some(root))?.filter(|project| same_dir(&project.root, root));
    let mode = project.as_ref().map(|project| project.mode.as_str());
    let mut args = match name {
        "vsm_project_inspect" => vec!["project", "inspect", "--json"],
        "vsm_tasks" => vec!["tasks", "list", "--json"],
        "vsm_lock_status" => vec!["lock", "--check", "--json"],
        "vsm_context" => vec!["context", "--json"],
        "vsm_project_status" => vec!["project", "status", "--json"],
        "vsm_catalog" => {
            let mut args = vec!["tools", "search", "--json"];
            if params.query.starts_with('-') {
                bail!("invalid query");
            }
            if !params.query.is_empty() {
                args.push(&params.query);
            }
            args
        }
        "vsm_lock" => {
            if mode.is_none() || mode == Some("docker") {
                bail!("initialize local/versions project before locking");
            }
            if params.platforms.len() > 6 {
                bail!("too many platforms");
            }
            for platform in &params.platforms {
                parse_target(platform)?;
            }
            let mut args = vec!["lock", "--json"];
            if params.update {
                args.push("--update");
            }
            args
        }
        "vsm_install_locked" => {
            if mode != Some("local") {
                bail!("locked MCP installation requires local mode");
            }
            vec!["install", "--locked"]
        }
        "vsm_task_run" => {
            if mode.is_none() {
                bail!("initialize a project before running tasks");
            }
            if params.task.is_empty() || params.task.starts_with('-') {
                bail!("task is required");
            }
            if supplied.contains_key("jobs") && !(1..=16).contains(&params.jobs) {
                bail!("jobs must be 1..16");
            }
            Vec::new()
        }
        "vsm_list" => {
            let mut args = vec!["list", "--json"];
            if !params.tool.is_empty() {
                args.push(&params.tool);
            }
            args
        }
        "vsm_project_init" => {
            let mut args = vec!["project", "init"];
            if !params.mode.is_empty() {
                args.extend(["--mode", &params.mode]);
            }
            if !params.image.is_empty() {
                args.extend(["--image", &params.image]);
            }
            args
        }
        "vsm_use" => {
            if params.tool.is_empty() || params.version.is_empty() {
                bail!("tool and version are required");
            }
            vec!["use", "--", &params.tool, &params.version]
        }
        "vsm_install" => {
            if mode != Some("local") {
                bail!("initialize --mode local before installing through MCP");
            }
            if params.tool.is_empty() {
                bail!("tool is required");
            }
            let version = if params.version.is_empty() {
                "latest"
            } else {
                &params.version
            };
            vec!["install", &params.tool, version, "--require-checksum"]
        }
        "vsm_run" => {
            if mode.is_none() {
                bail!("initialize a project environment before running commands");
            }
            if params.command.is_empty() || params.command.contains(['/', '\\', '\0', '\r', '\n']) {
                bail!("command must be a command name");
            }
            if params.install_missing && mode == Some("versions") {
                bail!("MCP will not install into the shared global environment; use local mode");
            }
            let mut args = vec!["run"];
            if params.locked {
                args.push("--locked");
            }
            if params.install_missing {
                args.push("--install-missing");
            }
            args.extend(["--", &params.command]);
            args.extend(params.args.iter().map(String::as_str));
            args
        }
        _ => bail!("unknown MCP tool"),
    };
    let platforms = params.platforms.join(",");
    if name == "vsm_lock" && !platforms.is_empty() {
        args.extend(["--platform", &platforms]);
    }
    let mut id = [0; 16];
    getrandom::fill(&mut id)
        .map_err(|err| anyhow::anyhow!("cannot generate MCP request ID: {err}"))?;
    let request_id = hex::encode(id);
    if name == "vsm_task_run" {
        let local_token = CancellationToken::new();
        let done = CancellationToken::new();
        let (mut report, outcome) = thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(timeout);
                while !done.is_cancelled() {
                    if token.is_cancelled() || Instant::now() >= deadline {
                        local_token.cancel();
                        break;
                    }
                    done.wait_timeout(Duration::from_millis(20));
                }
            });
            let options = TaskOptions {
                request_id: request_id.clone(),
                jobs: params.jobs as usize,
                locked: params.locked,
                no_cache: params.no_cache,
                args: params.args,
                ..Default::default()
            };
            let result = run_tasks_in_project(&local_token, root, exe, &[params.task], options);
            done.cancel();
            result
        });
        if outcome.is_err() {
            cleanup_containers(&request_id);
        }
        cap_mcp_task_output(&mut report, 1 << 20);
        let mut data = BTreeMap::from([
            ("project".into(), json!(root)),
            ("report".into(), json!(report)),
        ]);
        let failed = outcome.is_err();
        if let Err(error) = outcome {
            data.insert("error".into(), json!(error.to_string()));
        }
        return Ok(tool_result(data, failed));
    }
    let mut command = Command::new(exe);
    command
        .args(args)
        .current_dir(root)
        .env("VSM_PROJECT_BOUNDARY", root)
        .env("VSM_MCP_REQUEST_ID", &request_id);
    if let Some(mode) = mode {
        command.env("VSM_MCP_EXPECT_MODE", mode);
    } else {
        command.env_remove("VSM_MCP_EXPECT_MODE");
    }
    let output = run_capped(command, token, Duration::from_secs(timeout), 1 << 20);
    if output.cancelled.is_some() && mode == Some("docker") {
        cleanup_containers(&request_id);
    }
    let failed = output.code != 0 || output.cancelled.is_some();
    let stdout = String::from_utf8_lossy(&output.stdout.bytes);
    let stderr = String::from_utf8_lossy(&output.stderr.bytes);
    let error = output.cancelled.map(str::to_owned).or(output.error);
    let mut result = BTreeMap::from([("project".into(), json!(root))]);
    if !failed {
        if let Ok(data) = serde_json::from_slice::<BTreeMap<String, Value>>(&output.stdout.bytes) {
            result.insert("data".into(), json!(data));
        }
    }
    if let Some(error) = error
        .or_else(|| (failed && stderr.is_empty()).then(|| format!("exit status {}", output.code)))
    {
        result.insert("error".into(), json!(error));
    }
    result.extend([
        ("exit_code".into(), json!(output.code)),
        ("stdout".into(), json!(stdout)),
        ("stderr".into(), json!(stderr)),
        (
            "truncated".into(),
            json!(output.stdout.truncated || output.stderr.truncated),
        ),
    ]);
    Ok(tool_result(result, failed))
}

fn cap_mcp_task_output(report: &mut TaskReport, mut budget: usize) {
    for task in &mut report.tasks {
        if task.output.len() > budget {
            let mut end = budget;
            while !task.output.is_char_boundary(end) {
                end -= 1;
            }
            task.output.truncate(end);
            task.truncated = true;
        }
        budget -= task.output.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vsm_core::tasks::TaskResult;

    #[test]
    fn mcp_task_output_budget_preserves_utf8() {
        let original = "界".repeat(21845) + "�";
        let mut report = TaskReport {
            tasks: vec![
                TaskResult {
                    output: original.clone(),
                    ..Default::default()
                };
                17
            ],
            ..Default::default()
        };
        cap_mcp_task_output(&mut report, 1 << 20);
        assert_eq!(
            report
                .tasks
                .iter()
                .map(|task| task.output.len())
                .sum::<usize>(),
            (1 << 20) - 1
        );
        for (i, task) in report.tasks.iter().enumerate() {
            assert!(original.starts_with(&task.output));
            assert_eq!(task.truncated, i >= 15);
        }
    }

    #[test]
    fn mcp_task_output_budget_keeps_untruncated_output() {
        for output in ["ASCII", "界😀", "", "�"] {
            let mut report = TaskReport {
                tasks: vec![TaskResult {
                    output: output.into(),
                    truncated: true,
                    ..Default::default()
                }],
                ..Default::default()
            };
            cap_mcp_task_output(&mut report, output.len());
            assert_eq!(report.tasks[0].output, output);
            assert!(report.tasks[0].truncated);
        }
    }

    #[test]
    fn mcp_task_output_zero_budget() {
        let mut report = TaskReport {
            tasks: ["界", "ASCII", ""]
                .map(|output| TaskResult {
                    output: output.into(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        cap_mcp_task_output(&mut report, 0);
        assert!(report.tasks.iter().all(|task| task.output.is_empty()));
        assert_eq!(
            report
                .tasks
                .iter()
                .map(|task| task.truncated)
                .collect::<Vec<_>>(),
            [true, true, false]
        );
    }

    #[test]
    fn mcp_install_accepts_and_enforces_timeout() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("fixture.rs");
        std::fs::write(
            &source,
            r#"fn main() {
            if std::env::args().any(|arg| arg == "1.0.0-slow") {
                std::thread::sleep(std::time::Duration::from_secs(15));
            }
        }"#,
        )
        .unwrap();
        let exe = root
            .path()
            .join(format!("fixture{}", env::consts::EXE_SUFFIX));
        assert!(
            Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
                .arg(source)
                .arg("-o")
                .arg(&exe)
                .status()
                .unwrap()
                .success()
        );
        vsm_core::project::init_project(root.path(), "local", "").unwrap();
        let tool = mcp_tools(false)
            .into_iter()
            .find(|tool| tool.name == "vsm_install")
            .unwrap();
        let call = |value: Value| {
            let raw = serde_json::value::to_raw_value(&value).unwrap();
            mcp_call(&CancellationToken::new(), &exe, root.path(), &tool, &raw)
        };
        for arguments in [
            json!({"tool":"go","version":"1.0.0","timeout_seconds":600}),
            json!({"tool":"go","version":"1.0.0"}),
        ] {
            assert!(!call(arguments).unwrap().is_error);
        }
        for invalid in [
            json!(0),
            json!(-1),
            json!(601),
            Value::Null,
            json!(1.5),
            json!("600"),
        ] {
            assert!(
                call(json!({"tool":"go","version":"1.0.0","timeout_seconds":invalid})).is_err(),
                "{invalid}"
            );
        }
        let start = Instant::now();
        assert!(
            call(json!({"tool":"go","version":"1.0.0-slow","timeout_seconds":1}))
                .unwrap()
                .is_error
        );
        assert!(start.elapsed() < Duration::from_secs(8));
        let schema = &tool.input_schema.unwrap()["properties"]["timeout_seconds"];
        assert_eq!(schema["default"], 600);
        assert_eq!(schema["maximum"], 600);
    }
}

#[derive(Default)]
struct CappedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

struct Collector {
    worker: thread::JoinHandle<CappedOutput>,
    stop: CancellationToken,
}

impl Collector {
    fn new(mut input: impl ChildPipe + Send + 'static, limit: usize) -> Self {
        let stop = CancellationToken::new();
        let cancelled = stop.clone();
        let worker = thread::spawn(move || {
            let mut result = CappedOutput::default();
            if input.prepare().is_err() {
                result.truncated = true;
                return result;
            }
            let mut chunk = [0; 8192];
            while !cancelled.is_cancelled() {
                match input.read_available(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        let keep = read.min(limit - result.bytes.len());
                        result.bytes.extend_from_slice(&chunk[..keep]);
                        result.truncated |= keep < read;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        cancelled.wait_timeout(Duration::from_millis(10));
                    }
                    Err(_) => {
                        result.truncated = true;
                        break;
                    }
                }
            }
            result
        });
        Self { worker, stop }
    }

    fn finish(self, deadline: Instant) -> CappedOutput {
        while !self.worker.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let complete = self.worker.is_finished();
        self.stop.cancel();
        let mut result = self.worker.join().unwrap_or_else(|_| CappedOutput {
            truncated: true,
            ..CappedOutput::default()
        });
        result.truncated |= !complete;
        result
    }
}

trait ChildPipe {
    fn prepare(&self) -> io::Result<()>;
    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

#[cfg(unix)]
impl<T: Read + std::os::fd::AsFd> ChildPipe for T {
    fn prepare(&self) -> io::Result<()> {
        use rustix::fs::{fcntl_getfl, fcntl_setfl, OFlags};

        fcntl_setfl(self, fcntl_getfl(self)? | OFlags::NONBLOCK)?;
        Ok(())
    }

    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read(buf)
    }
}

#[cfg(windows)]
impl<T: Read + std::os::windows::io::AsRawHandle> ChildPipe for T {
    fn prepare(&self) -> io::Result<()> {
        Ok(())
    }

    fn read_available(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED},
            System::Pipes::PeekNamedPipe,
        };

        let mut available = 0;
        // This worker exclusively owns the read end; no other reader can consume peeked bytes.
        let ok = unsafe {
            PeekNamedPipe(
                self.as_raw_handle(),
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error().map(|code| code as u32) {
                Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => Ok(0),
                _ => Err(err),
            };
        }
        if available == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let length = buf.len().min(available as usize);
        self.read(&mut buf[..length])
    }
}

#[derive(Default)]
struct ProcessOutput {
    code: i32,
    stdout: CappedOutput,
    stderr: CappedOutput,
    cancelled: Option<&'static str>,
    error: Option<String>,
}

fn run_capped(
    mut command: Command,
    token: &CancellationToken,
    timeout: Duration,
    limit: usize,
) -> ProcessOutput {
    let mut output = ProcessOutput {
        code: -1,
        ..Default::default()
    };
    if token.is_cancelled() {
        output.cancelled = Some("context canceled");
        return output;
    }
    configure_process(&mut command);
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            output.error = Some(err.to_string());
            return output;
        }
    };
    let stdout = Collector::new(child.stdout.take().expect("piped stdout"), limit);
    let stderr = Collector::new(child.stderr.take().expect("piped stderr"), 64 << 10);
    let deadline = Instant::now() + timeout;
    loop {
        output.cancelled = if token.is_cancelled() {
            Some("context canceled")
        } else if Instant::now() >= deadline {
            Some("context deadline exceeded")
        } else {
            None
        };
        if output.cancelled.is_some() {
            if cancel_process(&child).is_err() {
                let _ = child.kill();
            }
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                output.code = status.code().unwrap_or(-1);
                break;
            }
            Ok(None) => {
                token.wait_timeout(Duration::from_millis(20));
            }
            Err(err) => {
                output.error = Some(err.to_string());
                if cancel_process(&child).is_err() {
                    let _ = child.kill();
                }
                let _ = child.wait();
                break;
            }
        }
    }
    let drain_deadline = Instant::now() + Duration::from_secs(2);
    output.stdout = stdout.finish(drain_deadline);
    output.stderr = stderr.finish(drain_deadline);
    output
}

fn cleanup_containers(request_id: &str) {
    let Ok(docker) = look_path("docker") else {
        return;
    };
    let mut list = Command::new(&docker);
    list.args([
        "ps",
        "-aq",
        "--filter",
        &format!("label=io.github.hquip.vsm.mcp={request_id}"),
    ]);
    let token = CancellationToken::new();
    let end = Instant::now() + Duration::from_secs(5);
    let output = run_capped(
        list,
        &token,
        end.saturating_duration_since(Instant::now()),
        64 << 10,
    );
    if output.code != 0 {
        return;
    }
    let ids = String::from_utf8_lossy(&output.stdout.bytes);
    let ids: Vec<_> = ids
        .split_whitespace()
        .filter(|id| {
            (12..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        .collect();
    if !ids.is_empty() {
        let mut remove = Command::new(docker);
        remove.args(["rm", "-f"]).args(ids);
        let _ = run_capped(
            remove,
            &token,
            end.saturating_duration_since(Instant::now()),
            0,
        );
    }
}

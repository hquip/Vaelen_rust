use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::Value;
use tempfile::tempdir;

fn invoke(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    command(home, cwd).args(args).output().unwrap()
}

fn command(home: &Path, cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_vsm"));
    cmd.env("VSM_HOME", home)
        .env_remove("VSM_PROJECT_BOUNDARY")
        .env_remove("VSM_MCP_EXPECT_MODE")
        .env_remove("_VSM_ACTIVE_VERSIONS")
        .env_remove("VSM_GO_VERSION")
        .env_remove("VSM_JAVA_VERSION")
        .env_remove("VSM_NODE_VERSION")
        .current_dir(cwd);
    cmd
}

fn executable(dir: &Path, name: &str) -> std::path::PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn node_executable(install: &Path) -> std::path::PathBuf {
    executable(
        &install.join(if cfg!(windows) { "" } else { "bin" }),
        "node",
    )
}

fn assert_same_path(actual: &str, expected: &Path) {
    assert_eq!(
        Path::new(actual).canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
}

fn write_executable(path: &Path, contents: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn rust_fixture(path: &Path, source: &str) {
    let dir = tempdir().unwrap();
    let file = dir.path().join("fixture.rs");
    fs::write(&file, source).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    stdout(
        Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .arg(file)
            .arg("-o")
            .arg(path)
            .output()
            .unwrap(),
    );
}

fn json(output: Output) -> Value {
    serde_json::from_str(&stdout(output)).unwrap()
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn command_help_does_not_initialize_environment() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("blocked");
    fs::write(&home, "keep").unwrap();
    let project = dir.path().join(".vsm");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("project.json"), "{").unwrap();
    let install = stdout(invoke(&home, dir.path(), &["help", "install"]));
    assert_eq!(
        install,
        stdout(invoke(&home, dir.path(), &["i", "go", "-h"]))
    );
    for section in ["用法:", "选项:", "示例:"] {
        assert!(install.contains(section));
    }
    assert!(
        stdout(invoke(&home, dir.path(), &["project", "init", "--help"]))
            .contains("vsm project init - ")
    );
    for args in [
        &["help"][..],
        &["--help"],
        &["-h"],
        &["install", "--help"],
        &["i", "go", "-h"],
        &["project", "init", "--help"],
        &["mcp", "config", "--client", "codex", "-h"],
        &["run", "--install-missing", "--help"],
        &["exec", "--help"],
    ] {
        stdout(invoke(&home, dir.path(), args));
    }
    for args in [
        &["help", "unknown"][..],
        &["help", "install", "node"],
        &["help", "project", "unknown"],
        &["help", "mcp", "unknown"],
        &["unknown", "--help"],
    ] {
        let invalid = invoke(&home, dir.path(), args);
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("未知帮助主题"));
    }
    assert_eq!(fs::read_to_string(&home).unwrap(), "keep");
    assert_eq!(
        fs::read_to_string(project.join("project.json")).unwrap(),
        "{"
    );
}

#[test]
fn completions_cover_supported_shells() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for (shell, marker) in [
        ("bash", "complete "),
        ("zsh", "#compdef"),
        ("fish", "complete -c"),
        ("powershell", "Register-ArgumentCompleter"),
    ] {
        let script = stdout(invoke(home.path(), cwd.path(), &["completion", shell]));
        assert!(script.contains(marker), "{shell}");
    }
    let script = |shell| stdout(invoke(home.path(), cwd.path(), &["completion", shell]));
    assert_eq!(script("powershell"), script("pwsh"));
    assert!(
        !invoke(home.path(), cwd.path(), &["completion", "unsupported"])
            .status
            .success()
    );
}

#[test]
fn broken_project_still_emits_restore_and_allows_explicit_mcp_config() {
    let home = tempdir().unwrap();
    let broken = tempdir().unwrap();
    let target = tempdir().unwrap();
    fs::create_dir(broken.path().join(".vsm")).unwrap();
    fs::write(broken.path().join(".vsm/project.json"), "{").unwrap();
    for shell in ["bash", "fish", "powershell", "cmd"] {
        let output = invoke(home.path(), broken.path(), &["env", shell]);
        assert!(!output.status.success() && !output.stderr.is_empty());
        let script = String::from_utf8(output.stdout).unwrap();
        assert!(
            script.contains("VSM_PATH_BASE") && script.contains("_VSM_ENV_KEYS"),
            "{shell}"
        );
    }
    let config = stdout(invoke(
        home.path(),
        broken.path(),
        &[
            "mcp",
            "config",
            "--project",
            target.path().to_str().unwrap(),
        ],
    ));
    let config: Value = serde_json::from_str(&config).unwrap();
    assert!(config["mcpServers"].is_object());
}

#[test]
fn host_guide_cli_explains_limits_and_refuses_version_actions() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for tool in ["vba", "abap", "verse", "plc"] {
        let output = stdout(invoke(
            home.path(),
            cwd.path(),
            &["tools", "info", tool, "--json"],
        ));
        let tool: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(tool["installable"], false);
        assert!(tool["support"]["guide"].is_object());
    }
    for args in [
        &["install", "vba"][..],
        &["use", "-g", "abap", "1"],
        &["use", "verse", "1"],
    ] {
        let output = invoke(home.path(), cwd.path(), args);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("tools info"));
    }
    assert!(!cwd.path().join(".tool-versions").exists());
}

#[test]
fn update_rejects_bad_options_before_network() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for flag in ["--unknown", "--version"] {
        let output = invoke(home.path(), cwd.path(), &["update", flag]);
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("用法") || error.contains("--version 需要版本号"));
    }
}

#[test]
fn database_cli_configuration_without_daemon() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    fs::create_dir(cwd.path().join(".vsm")).unwrap();
    fs::write(cwd.path().join(".vsm/project.json"), "{").unwrap();
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    let parse = |args: &[&str]| serde_json::from_str::<Value>(&stdout(run(args))).unwrap();

    let configured = parse(&[
        "db", "use", "postgres", "17", "--name", "dev", "--port", "55432", "--json",
    ]);
    assert_eq!(configured["version"], "17");
    assert_eq!(
        parse(&["db", "switch", "dev", "18", "--json"])["version"],
        "18"
    );
    assert!(parse(&["database", "engines"]).is_array());
    let connection = parse(&["db", "connection", "dev", "--json"]);
    assert_eq!(connection["port"], 55432);
    let password = connection["password"].as_str().unwrap();
    assert!(!password.is_empty());
    let status = parse(&["db", "list", "--json"]);
    assert_eq!(status[0]["name"], "dev");
    assert!(!status.to_string().contains(password));
    for args in [
        &["db", "use", "postgres", "latest"][..],
        &["db", "use", "postgres", "17", "--name", "../escape"],
        &["db", "use", "mysql", "8.4", "--port", "bad"],
        &["db", "exec", "dev", "--", "--help"],
        &["db", "switch", "dev"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
    stdout(run(&["db", "stop", "dev"]));
}

#[test]
fn read_only_mcp_has_no_mutation_tools() {
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_vsm"))
        .env("VSM_HOME", home.path())
        .args(["mcp", "serve", "--project"])
        .arg(root.path())
        .arg("--read-only")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input, r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-03-26","capabilities":{{}},"clientInfo":{{"name":"cli-test","version":"1"}}}}}}"#).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert!(serde_json::from_str::<Value>(&line).unwrap()["result"].is_object());
    writeln!(
        input,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .unwrap();
    writeln!(input, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    drop(input);
    assert!(child.wait().unwrap().success());
    let response: Value = serde_json::from_str(&line).unwrap();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "vsm_context"));
    assert!(tools
        .iter()
        .all(|tool| tool["annotations"]["readOnlyHint"] == true));
}

#[test]
fn workspace_tasks_end_to_end() {
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let tool = executable(&home.path().join("installs/go/1.0.0/bin"), "go");
    rust_fixture(
        &tool,
        r#"fn main() {
        use std::{env, fs, process::{Command, exit}, thread::sleep, time::Duration};
        let args: Vec<_> = env::args().collect();
        match args[1].as_str() {
            "write" => fs::write(&args[2], env::var("VALUE").unwrap()).unwrap(),
            "copy" => { fs::copy(&args[2], &args[3]).unwrap(); }
            "fail" => exit(42),
            "sleep" => sleep(Duration::from_secs(10)),
            "spawn" => {
                let _child = Command::new(env::current_exe().unwrap()).args(["delayed", &args[2]]).spawn().unwrap();
                sleep(Duration::from_secs(10));
            }
            "delayed" => { sleep(Duration::from_secs(3)); fs::write(&args[2], "orphan").unwrap(); }
            _ => unreachable!(),
        }
    }"#,
    );
    let dotenv = root.path().join(".env");
    fs::write(
        &dotenv,
        "VALUE=dotenv-value\nPRIVATE_TOKEN=never-show-this-token\n",
    )
    .unwrap();
    fs::write(
        root.path().join("vsm.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "tools": {"go":"1"},
            "env": {"VALUE":"project-value"},
            "env_files": [".env"],
            "tasks": {
                "prepare":{"command":["go","write","base.txt"]},
                "a":{"depends":["prepare"],"command":["go","write","a.txt"],"env":{"VALUE":"task-value"}},
                "b":{"depends":["prepare"],"command":["go","copy","base.txt","b.txt"]},
                "build":{"depends":["a","b"]},
                "cached":{"command":["go","copy","input.txt","output.txt"],"inputs":["input.txt"],"outputs":["output.txt"]},
                "fail":{"command":["go","fail"]},
                "after":{"depends":["fail"],"command":["go","write","should-not-exist.txt"]},
                "timeout":{"command":["go","sleep"],"timeout_seconds":1},
                "tree":{"command":["go","spawn","orphan.txt"],"timeout_seconds":1}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let run = |args: &[&str]| invoke(home.path(), root.path(), args);
    assert!(!run(&["tasks", "run", "build"]).status.success());
    assert!(!root.path().join("base.txt").exists());
    stdout(run(&["project", "trust"]));
    let report = json(run(&["tasks", "run", "build", "--jobs", "2", "--json"]));
    assert_eq!(report["success"], true);
    assert_eq!(report["tasks"][0]["name"], "prepare");
    assert_eq!(report["tasks"][1]["state"], "success");
    assert_eq!(report["tasks"].as_array().unwrap().len(), 4);
    for (name, content) in [
        ("base.txt", "project-value"),
        ("a.txt", "task-value"),
        ("b.txt", "project-value"),
    ] {
        assert_eq!(fs::read_to_string(root.path().join(name)).unwrap(), content);
    }
    let inspected = stdout(run(&["project", "inspect", "--json"]));
    for value in ["never-show-this-token", "task-value", "project-value"] {
        assert!(!inspected.contains(value));
    }
    for (input, state) in [
        ("first", "success"),
        ("first", "cached"),
        ("second", "success"),
    ] {
        fs::write(root.path().join("input.txt"), input).unwrap();
        assert_eq!(
            json(run(&["tasks", "run", "cached", "--json"]))["tasks"][0]["state"],
            state
        );
        assert_eq!(
            fs::read_to_string(root.path().join("output.txt")).unwrap(),
            input
        );
    }
    assert_eq!(
        run(&["tasks", "run", "after", "--json"]).status.code(),
        Some(42)
    );
    assert!(!root.path().join("should-not-exist.txt").exists());
    for task in ["timeout", "tree"] {
        assert!(!run(&["tasks", "run", task]).status.success());
    }
    std::thread::sleep(std::time::Duration::from_millis(3200));
    assert!(!root.path().join("orphan.txt").exists());
    fs::write(dotenv, "VALUE=changed\n").unwrap();
    assert!(!run(&["tasks", "run", "build"]).status.success());
}

#[test]
fn cli_end_to_end() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    let versions = cwd.path().join(".tool-versions");
    for args in [
        &["bogus-cmd"][..],
        &["use", "go", "1.22.0", "1.23.0"],
        &["use", "go", ""],
        &["env", "nosuchshell"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
        assert!(!versions.exists());
    }
    let before = "# 团队约定：勿改\ngo 1.22.0\n\nnode 20.11.1\n";
    fs::write(&versions, before).unwrap();
    stdout(run(&["use", "go", "1.23.0"]));
    assert_eq!(
        fs::read_to_string(&versions).unwrap(),
        before.replace("1.22.0", "1.23.0")
    );
    let missing = run(&["install", "go", "--path"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--path 需要指定目录"));
    fs::remove_file(versions).unwrap();
    assert!(stdout(run(&["env", "bash"])).contains("VSM_PATH_BASE"));
    stdout(run(&["install-root", "rel-dir"]));
    assert!(Path::new(
        fs::read_to_string(home.path().join("install-root"))
            .unwrap()
            .trim()
    )
    .is_absolute());
    stdout(run(&["install-root", "default"]));
    assert!(json(run(&["doctor", "--json"]))["issues"].is_array());
    assert_eq!(json(run(&["list", "go", "--json"]))[0]["tool"], "go");
}

#[test]
fn help_flags_reach_child_commands() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let child = node_executable(&home.path().join("installs/node/1.0.0"));
    write_executable(&child, fs::read(env!("CARGO_BIN_EXE_vsm")).unwrap());
    fs::write(home.path().join(".tool-versions"), "node 1.0.0\n").unwrap();
    for args in [
        &["exec", "node", "--help"][..],
        &["x", "node", "-h"],
        &["exec", "node", "--", "node", "--help"],
        &["run", "--", "node", "--help"],
        &["run", "--", "node", "-h"],
    ] {
        assert!(
            stdout(invoke(home.path(), cwd.path(), args)).contains("vsm <命令> [参数]"),
            "{args:?}"
        );
    }
}

#[test]
fn cli_rejects_nested_install_base_before_remote_resolution() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for tool in ["go", "java"] {
        let base = home.path().join("installs").join(tool).join("nested");
        let out = invoke(
            home.path(),
            cwd.path(),
            &["install", tool, "latest", "--path", base.to_str().unwrap()],
        );
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("安装位置不能嵌套"));
    }
}

#[test]
fn remote_docker_connection_warns_without_changing_the_uri() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let run = |args: &[&str]| {
        command(home.path(), cwd.path())
            .env_remove("DOCKER_CONTEXT")
            .env("DOCKER_HOST", "ssh://docker@example.test")
            .args(args)
            .output()
            .unwrap()
    };
    stdout(run(&[
        "db",
        "use",
        "redis",
        "7.2",
        "--backend",
        "docker",
        "--name",
        "remote",
        "--port",
        "56379",
    ]));
    let report = json(run(&["db", "connection", "remote", "--json"]));
    assert_eq!(report["host"], "127.0.0.1");
    let warning = report["warning"].as_str().unwrap();
    assert!(warning.contains("SSH") && warning.contains("127.0.0.1"));
    let text = run(&["db", "connection", "remote"]);
    assert!(String::from_utf8_lossy(&text.stderr).contains(warning));
    assert_eq!(stdout(text).trim(), report["uri"].as_str().unwrap());
}

#[test]
#[cfg(unix)]
fn doctor_reports_unreadable_download_cache() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let downloads = home.path().join("downloads");
    fs::create_dir(&downloads).unwrap();
    fs::set_permissions(&downloads, fs::Permissions::from_mode(0o000)).unwrap();
    let output = fs::read_dir(&downloads)
        .is_err()
        .then(|| invoke(home.path(), cwd.path(), &["doctor", "--json"]));
    fs::set_permissions(&downloads, fs::Permissions::from_mode(0o700)).unwrap();
    let Some(output) = output else {
        return;
    };
    let report = json(output);
    assert!(
        report["issues"].as_array().unwrap().iter().any(|issue| {
            issue["level"] == "warn" && issue["title"] == "无法读取下载缓存"
        }),
        "{report}"
    );
}

#[test]
fn clean_preserves_existing_install_trees_under_downloads() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let downloads = home.path().join("downloads");
    let binary = executable(&downloads.join("go/1.24.0/bin"), "go");
    write_executable(&binary, b"installed");
    fs::write(downloads.join("archive.zip"), b"archive").unwrap();
    assert_eq!(
        json(invoke(home.path(), cwd.path(), &["clean", "--json"])),
        serde_json::json!({"removed": 1, "freedBytes": 7})
    );
    assert_eq!(fs::read(binary).unwrap(), b"installed");
    assert!(!downloads.join("archive.zip").exists());
    let output = invoke(
        home.path(),
        cwd.path(),
        &[
            "install",
            "go",
            "latest",
            "--path",
            downloads.to_str().unwrap(),
        ],
    );
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("安装位置不能位于下载缓存中"));
}

#[test]
fn exec_preserves_nonleading_separators() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let node = node_executable(&home.path().join("installs/node/1.0.0"));
    rust_fixture(
        &node,
        r#"fn main() {
        for arg in std::env::args().skip(1) { println!("{arg}"); }
    }"#,
    );
    fs::write(home.path().join(".tool-versions"), "node 1.0.0\n").unwrap();
    assert_eq!(
        stdout(invoke(
            home.path(),
            cwd.path(),
            &["exec", "node", "first", "--", "last"]
        )),
        "first\n--\nlast\n"
    );
    assert_eq!(
        stdout(invoke(
            home.path(),
            cwd.path(),
            &["exec", "node", "--", "node", "--", "last"]
        )),
        "--\nlast\n"
    );
    stdout(invoke(home.path(), cwd.path(), &["reshim"]));
    #[cfg(unix)]
    assert_eq!(
        stdout(
            Command::new(home.path().join("shims/node"))
                .current_dir(cwd.path())
                .args(["--", "last"])
                .output()
                .unwrap()
        ),
        "--\nlast\n"
    );
}

#[cfg(unix)]
#[test]
fn proxy_saves_credentials_with_private_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let path = home.path().join("proxy");
    let value = "http://example:fixture@127.0.0.1:8080";
    for existing in [false, true] {
        if existing {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        stdout(invoke(home.path(), cwd.path(), &["proxy", value]));
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{value}\n"));
    }
}

#[test]
fn install_missing_preserves_a_valid_external_python_environment() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let venv = cwd.path().join("venv");
    let bin = venv.join(if cfg!(windows) { "Scripts" } else { "bin" });
    let python = executable(&bin, "python");
    rust_fixture(&python, r#"fn main() { println!("external Python"); }"#);
    fs::write(venv.join("pyvenv.cfg"), "home = fixture\n").unwrap();
    fs::write(home.path().join(".tool-versions"), "python 99.0.0\n").unwrap();
    let run = || {
        command(home.path(), cwd.path())
            .env("VIRTUAL_ENV", &venv)
            .env_remove("_VSM_MANAGED_VIRTUAL_ENV")
            .args(["run", "--install-missing", "--", "python"])
            .output()
            .unwrap()
    };
    assert_eq!(stdout(run()).trim(), "external Python");
    fs::remove_file(venv.join("pyvenv.cfg")).unwrap();
    let invalid = run();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("Python venv 不完整"));
}

#[test]
fn temporary_go_shell_disables_automatic_toolchain_switches() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let install = home.path().join("installs/go/1.25.0");
    write_executable(&executable(&install.join("bin"), "go"), b"fixture");
    let shell = executable(cwd.path(), "bash");
    rust_fixture(
        &shell,
        r#"fn main() {
        println!("{}", std::env::var("GOTOOLCHAIN").unwrap());
        println!("{}", std::env::var("GOROOT").unwrap());
    }"#,
    );
    let output = stdout(
        command(home.path(), cwd.path())
            .env("PATH", cwd.path())
            .env("GOTOOLCHAIN", "auto")
            .args(["shell", "go", "1.25.0", "bash"])
            .output()
            .unwrap(),
    );
    let mut lines = output.lines();
    assert_eq!(lines.next(), Some("local"));
    assert_same_path(lines.next().unwrap(), &install);
}

#[test]
fn install_root_cli_protects_selections_and_reports_restored_default() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let tool = executable(&home.path().join("installs/java/17.0.14/bin"), "java");
    write_executable(&tool, "metadata-only");
    fs::write(home.path().join(".tool-versions"), "java 17.0.14\n").unwrap();
    let empty = cwd.path().join("empty-target");
    let root = home.path().join("install-root");
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    let result = run(&["install-root", empty.to_str().unwrap()]);
    assert!(!result.status.success());
    let error = String::from_utf8_lossy(&result.stderr);
    assert!(error.contains("java 17.0.14") && error.contains(empty.to_str().unwrap()));
    assert!(!root.exists());
    fs::write(root, empty.to_str().unwrap()).unwrap();
    let restored = stdout(run(&["install-root", "default"]));
    assert!(restored.contains(home.path().join("installs").to_str().unwrap()));
    assert!(!restored.contains(empty.to_str().unwrap()));
    assert_same_path(stdout(run(&["which", "java"])).trim(), &tool);
}

#[test]
fn run_automatically_uses_project_version() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let new = executable(&home.path().join("installs/go/1.23.0/bin"), "go");
    rust_fixture(
        &new,
        r#"
fn main() {
    let exe = std::env::current_exe().unwrap();
    println!("SELECTED={}", exe.ancestors().nth(2).unwrap().file_name().unwrap().to_string_lossy());
    println!("OVERRIDE={}", std::env::var("VSM_GO_VERSION").unwrap_or_default());
    if std::env::args().any(|arg| arg == "fail") { std::process::exit(42); }
}"#,
    );
    let old = executable(&home.path().join("installs/go/1.22.0/bin"), "go");
    write_executable(&old, fs::read(&new).unwrap());
    fs::write(cwd.path().join(".tool-versions"), "go 1.23.0\n").unwrap();
    let run = |args: &[&str]| {
        command(home.path(), cwd.path())
            .env("VSM_GO_VERSION", "1.22.0")
            .args(["run", "--", "go"])
            .args(args)
            .output()
            .unwrap()
    };
    let output = stdout(run(&[]));
    assert!(output.contains("SELECTED=1.23.0") && output.contains("OVERRIDE=1.23.0"));
    assert_eq!(run(&["fail"]).status.code(), Some(42));
    fs::remove_file(new).unwrap();
    assert!(!run(&[]).status.success());
}

#[test]
fn context_reports_without_changing_project() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let file = cwd.path().join(".tool-versions");
    let content = "# project requirement\ngo 1.23.0\n";
    fs::write(&file, content).unwrap();
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    let context = json(run(&["context", "--json"]));
    assert_eq!(context["schema_version"], 1);
    assert_eq!(context["read_only"], true);
    let tools = context["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["tool"], "go");
    assert_eq!(tools[0]["state"], "missing_version");
    assert_eq!(tools[0]["project_requirement"], "1.23.0");
    assert!(!tools[0]["suggestions"].as_array().unwrap().is_empty());
    assert!(!run(&["context", "--json", "--check"]).status.success());
    assert!(!home.path().join("installs").exists());
    assert_eq!(fs::read_to_string(file).unwrap(), content);
}

#[test]
fn cli_logs_end_to_end() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let run = |args: &[&str]| {
        command(home.path(), cwd.path())
            .env("VSM_LOG_LEVEL", "info")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(!run(&["use", "go", ""]).status.success());
    stdout(run(&[
        "proxy",
        "http://fixture-user:fixture-password@localhost:7890",
    ]));
    assert!(!run(&["proxy", "fixture-user:fixture-password@%invalid"])
        .status
        .success());
    let read = || {
        let output = stdout(run(&["logs", "--json"]));
        assert!(!output.contains("fixture-user") && !output.contains("fixture-password"));
        serde_json::from_str::<Value>(&output).unwrap()
    };
    let first = read();
    let entries = first["entries"].as_array().unwrap();
    assert!(entries
        .iter()
        .any(|entry| entry["event"] == "command.failed"
            && entry["fields"]["command"] == "use"
            && entry["fields"]["exit_code"] == 1));
    assert_eq!(read()["entries"], first["entries"]);
    fs::create_dir(cwd.path().join(".vsm")).unwrap();
    fs::write(cwd.path().join(".vsm/project.json"), "{").unwrap();
    fs::write(
        home.path().join("install-root"),
        home.path().ancestors().last().unwrap().to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(read()["entries"], first["entries"]);
    let export = cwd.path().join("diagnostics.jsonl");
    stdout(run(&["logs", "export", export.to_str().unwrap()]));
    assert!(fs::read_to_string(export)
        .unwrap()
        .contains("command.failed"));
    for args in [
        &["logs", "--tail", "0"][..],
        &["logs", "--tail", "1001"],
        &["logs", "--tail"],
        &["logs", "--level", "invalid"],
        &["logs", "--level"],
        &["logs", "clear", "extra"],
        &["logs", "export"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
    stdout(run(&["logs", "clear"]));
    assert!(read()["entries"].as_array().unwrap().is_empty());
}

#[test]
fn logging_failure_does_not_change_command_output() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    fs::write(home.path().join("logs"), "blocked").unwrap();
    json(invoke(home.path(), cwd.path(), &["current", "--json"]));
    assert_eq!(
        fs::read_to_string(home.path().join("logs")).unwrap(),
        "blocked"
    );
}

#[test]
fn logs_diagnose_records_current_process_without_executing_tools() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let tool = executable(&home.path().join("installs/java/17.0.14/bin"), "java");
    write_executable(&tool, "not executable code");
    let run = |args: &[&str]| {
        command(home.path(), cwd.path())
            .env("VSM_LOG_LEVEL", "info")
            .args(args)
            .output()
            .unwrap()
    };
    stdout(run(&["use", "-g", "java", "17.0.14"]));
    assert!(stdout(run(&["logs", "diagnose", "java"])).contains("编号"));
    let read = || json(run(&["logs", "--json"]));
    assert!(read()["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["event"] == "command.route"
            && entry["fields"]["scope"] == "current-process"
            && entry["fields"]["effective_version"] == "17.0.14"));
    fs::write(
        home.path().join("install-root"),
        home.path().to_str().unwrap(),
    )
    .unwrap();
    let capture = run(&["logs", "_capture-cmd", "after", "ON"]);
    assert!(capture.stderr.is_empty() && stdout(capture).is_empty());
    let before = read();
    assert!(before["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(
            |entry| entry["event"] == "capture.failed" && entry["fields"]["scope"] == "cmd-session"
        ));
    let off = command(home.path(), cwd.path())
        .env("VSM_LOG_LEVEL", "off")
        .args(["logs", "_capture-cmd", "before", "OFF"])
        .output()
        .unwrap();
    assert!(off.stderr.is_empty() && stdout(off).is_empty());
    assert_eq!(read()["entries"], before["entries"]);
}

#[test]
fn issue10_network_settings_and_current() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    stdout(run(&["project", "init", "--mode", "local"]));
    stdout(run(&["mirror", "set", "github", "https://mirror.example/"]));
    stdout(run(&[
        "mirror",
        "set",
        "github-api",
        "https://api.example/",
    ]));
    stdout(run(&["proxy", "socks5h://127.0.0.1:1080"]));
    assert!(home.path().join("mirror-sources.json").exists());
    assert_eq!(
        fs::read_to_string(home.path().join("mirror"))
            .unwrap()
            .trim(),
        "custom"
    );
    assert!(!cwd.path().join(".vsm/env/proxy").exists());
    json(run(&["mirror", "list", "--json"]));
    json(run(&["proxy", "--json"]));
    assert!(stdout(run(&["current"])).trim().is_empty());
    assert!(stdout(run(&["current", "--all"])).contains("go"));
}

#[test]
fn colors_can_be_disabled() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    fs::write(cwd.path().join(".tool-versions"), "go 1.23.0\n").unwrap();
    let run = |off| {
        let mut cmd = command(home.path(), cwd.path());
        cmd.env("FORCE_COLOR", "1")
            .env("TERM", "xterm")
            .env_remove("NO_COLOR");
        if off {
            cmd.env("NO_COLOR", "");
        }
        stdout(cmd.arg("current").output().unwrap())
    };
    assert!(run(false).contains("\x1b["));
    assert!(!run(true).contains("\x1b["));
}

#[test]
fn cli_adopts_named_path_outside_path() {
    use zip::{write::SimpleFileOptions, ZipWriter};
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let root = cwd.path().join("Maven outside PATH");
    let name = if cfg!(windows) { "mvn.cmd" } else { "mvn" };
    write_executable(&root.join("bin").join(name), "metadata-only");
    let jar = root.join("lib/maven-core-3.9.6.jar");
    fs::create_dir_all(jar.parent().unwrap()).unwrap();
    let mut zip = ZipWriter::new(fs::File::create(&jar).unwrap());
    zip.start_file(
        "META-INF/maven/org.apache.maven/maven-core/pom.properties",
        SimpleFileOptions::default(),
    )
    .unwrap();
    zip.write_all(b"version=3.9.6\n").unwrap();
    zip.finish().unwrap();
    let root_arg = root.to_str().unwrap();
    let run = |args: &[&str]| invoke(home.path(), cwd.path(), args);
    stdout(run(&[
        "adopt",
        "maven",
        "--path",
        root_arg,
        "--name",
        "office-maven",
    ]));
    stdout(run(&["use", "-g", "maven", "office-maven"]));
    assert_same_path(
        stdout(run(&["which", "maven"])).trim(),
        &home
            .path()
            .join("installs/maven/office-maven/bin")
            .join(name),
    );
    for args in [
        &["adopt", "--all", "extra"][..],
        &["adopt", "maven", "--path"],
        &["adopt", "maven", "--bad", "value"],
        &["adopt", "maven", "--path", root_arg, "--name", "../escape"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
    stdout(run(&["uninstall", "maven", "office-maven"]));
    assert!(jar.is_file());
}

#[test]
fn mcp_client_configuration_output() {
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let project = root.path().to_str().unwrap();
    let run = |args: &[&str]| invoke(home.path(), root.path(), args);
    for client in [
        "generic",
        "cursor",
        "claude-desktop",
        "claude-code",
        "codex",
        "vscode",
        "windsurf",
    ] {
        let output = stdout(run(&[
            "mcp",
            "config",
            "--project",
            project,
            "--client",
            client,
            "--read-only",
        ]));
        if client == "codex" {
            assert!(output.starts_with("[mcp_servers.vsm]") && output.contains("--read-only"));
        } else {
            let config: Value = serde_json::from_str(&output).unwrap();
            let key = if client == "vscode" {
                "servers"
            } else {
                "mcpServers"
            };
            let server = &config[key]["vsm"];
            let args = server["args"].as_array().unwrap();
            assert_eq!(&args[..3], ["mcp", "serve", "--project"]);
            assert_eq!(args.len(), 5);
            assert_eq!(args[4], "--read-only");
            for (actual, expected) in [
                (
                    server["command"].as_str().unwrap(),
                    env!("CARGO_BIN_EXE_vsm"),
                ),
                (args[3].as_str().unwrap(), project),
            ] {
                assert_eq!(
                    fs::canonicalize(actual).unwrap(),
                    fs::canonicalize(expected).unwrap()
                );
            }
        }
    }
    for args in [
        &["mcp", "config", "--project", project, "--client", "unknown"][..],
        &["mcp", "config", "--project", project, "--client"],
        &["mcp", "config", "--project", project, "--client", ""],
        &["mcp", "serve", "--project", project, "--client", "cursor"],
    ] {
        assert!(!run(args).status.success(), "{args:?}");
    }
}

struct Mcp {
    child: std::process::Child,
    input: std::process::ChildStdin,
    messages: std::sync::mpsc::Receiver<Value>,
    id: u64,
}

impl Mcp {
    fn start(home: &Path, cwd: &Path, root: &Path, read_only: bool) -> Self {
        Self::start_with(command(home, cwd), root, read_only)
    }

    fn start_with(mut cmd: Command, root: &Path, read_only: bool) -> Self {
        cmd.args(["mcp", "serve", "--project"]).arg(root);
        if read_only {
            cmd.arg("--read-only");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let (send, messages) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in output.lines() {
                let response = serde_json::from_str(&line.unwrap()).unwrap();
                if send.send(response).is_err() {
                    break;
                }
            }
        });
        let mut server = Self {
            child,
            input,
            messages,
            id: 0,
        };
        let response = server.request("initialize", serde_json::json!({"protocolVersion":"2025-11-25","clientInfo":{"name":"cli-test","version":"1"},"capabilities":{}}));
        assert!(response["result"].is_object(), "{response}");
        server.send(serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(
            serde_json::json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}),
        );
        let response = self
            .messages
            .recv_timeout(std::time::Duration::from_secs(20))
            .unwrap();
        assert_eq!(response["id"], self.id);
        response
    }

    fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            serde_json::json!({"name":name,"arguments":arguments}),
        )["result"]
            .clone()
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_manages_only_its_bound_project() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let other = tempdir().unwrap();
    let root = tempdir().unwrap();
    let mut server = Mcp::start(home.path(), other.path(), root.path(), false);
    assert_eq!(
        server.request("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .len(),
        14
    );
    for (tool, args) in [
        ("vsm_project_init", json!({})),
        ("vsm_use", json!({"tool":"node","version":"1.0.0"})),
        ("vsm_context", json!({})),
    ] {
        let result = server.call(tool, args);
        assert_ne!(result["isError"], true, "{tool}: {result}");
    }
    assert!(root.path().join(".vsm/project.json").exists());
    assert!(!other.path().join(".vsm").exists());
    assert!(!home.path().join(".tool-versions").exists());
    assert_eq!(
        server.call(
            "vsm_use",
            json!({"tool":"node","version":"2.0.0","project":other.path()})
        )["isError"],
        true
    );
    let target = node_executable(&root.path().join(".vsm/env/installs/node/1.0.0"));
    rust_fixture(
        &target,
        r#"fn main() {
        let arg = std::env::args().nth(1).unwrap();
        if arg == "sleep" { std::thread::sleep(std::time::Duration::from_secs(15)); }
        println!("{}", arg);
        println!("{}", std::env::var("VSM_PROJECT_ROOT").unwrap());
        println!("{}", std::env::var("npm_config_cache").unwrap());
    }"#,
    );
    let result = server.call(
        "vsm_run",
        json!({"command":"node","args":["a; literal & argument"]}),
    );
    assert_ne!(result["isError"], true, "{result}");
    let output = result["structuredContent"]["stdout"].as_str().unwrap();
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines[0], "a; literal & argument");
    assert_eq!(
        fs::canonicalize(lines[1]).unwrap(),
        fs::canonicalize(root.path()).unwrap()
    );
    assert!(lines[2].contains(".vsm"));
    let start = std::time::Instant::now();
    assert_eq!(
        server.call(
            "vsm_run",
            json!({"command":"node","args":["sleep"],"timeout_seconds":1})
        )["isError"],
        true
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(8));
}

#[test]
fn mcp_workspace_tools_respect_trust_and_project_boundary() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let ancestor = tempdir().unwrap();
    let root = ancestor.path().join("child");
    fs::create_dir(&root).unwrap();
    stdout(invoke(
        home.path(),
        &root,
        &["project", "init", "--mode", "versions"],
    ));
    let probe = executable(&home.path().join("installs/go/1.0.0/bin"), "go");
    rust_fixture(&probe, r#"fn main() { println!("task fixture"); }"#);
    let config = json!({"schema_version":1,"tools":{"go":"1.0.0"},"tasks":{"leaf":{"command":["go"],"env":{"API_TOKEN":"never-leak-fixture"}},"all":{"depends":["leaf"]}}});
    fs::write(ancestor.path().join("vsm.json"), config.to_string()).unwrap();
    stdout(invoke(home.path(), ancestor.path(), &["project", "trust"]));
    let mut server = Mcp::start(home.path(), ancestor.path(), &root, false);
    assert_eq!(
        server.call("vsm_task_run", json!({"task":"all"}))["isError"],
        true
    );
    fs::write(root.join("vsm.json"), config.to_string()).unwrap();
    let inspection = server.call("vsm_project_inspect", json!({}));
    assert_ne!(inspection["isError"], true, "{inspection}");
    assert!(!inspection.to_string().contains("never-leak-fixture"));
    assert_eq!(
        server.call("vsm_task_run", json!({"task":"all"}))["isError"],
        true
    );
    for arguments in [
        json!({"task":"all","project":"outside"}),
        json!({"task":"all","jobs":0}),
        json!({"task":"all","trust":true}),
    ] {
        assert_eq!(server.call("vsm_task_run", arguments)["isError"], true);
    }
    stdout(invoke(home.path(), &root, &["project", "trust"]));
    let report = server.call("vsm_task_run", json!({"task":"all"}));
    assert_ne!(report["isError"], true, "{report}");
    assert_eq!(report["structuredContent"]["report"]["success"], true);
}

#[test]
fn mcp_cleans_up_docker_after_a_task_deadline() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let bin = tempdir().unwrap();
    rust_fixture(
        &executable(bin.path(), "docker"),
        r#"fn main() {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let root = std::path::PathBuf::from(std::env::var_os("DOCKER_FIXTURE_ROOT").unwrap());
        std::fs::write(root.join(format!("docker-{}", args[0])), args.join(" ")).unwrap();
        match args[0].as_str() {
            "image" => println!("sha256:{}", "a".repeat(64)),
            "run" => {
                let label = args.windows(2).find(|p| p[0] == "--label").unwrap();
                std::fs::write(root.join("container-label"), &label[1]).unwrap();
                std::thread::sleep(std::time::Duration::from_secs(30));
            }
            "ps" => {
                if let Ok(label) = std::fs::read_to_string(root.join("container-label")) {
                    assert_eq!(args[3], format!("label={label}"));
                    println!("abcdef012345");
                }
            }
            "rm" => {
                assert_eq!(args[1..], ["-f", "abcdef012345"]);
                std::fs::remove_file(root.join("container-label")).unwrap();
                std::fs::write(root.join("container-removed"), "").unwrap();
            }
            _ => panic!("{args:?}"),
        }
    }"#,
    );
    stdout(invoke(
        home.path(),
        root.path(),
        &["project", "init", "--mode", "docker", "--image", "alpine:3"],
    ));
    fs::write(
        root.path().join("vsm.json"),
        json!({"schema_version":1,"tasks":{
            "slow":{"command":["sleep","30"],"timeout_seconds":2}
        }})
        .to_string(),
    )
    .unwrap();
    stdout(invoke(home.path(), root.path(), &["project", "trust"]));
    let mut cmd = command(home.path(), root.path());
    cmd.env("DOCKER_FIXTURE_ROOT", root.path()).env(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )),
        )
        .unwrap(),
    );
    let mut server = Mcp::start_with(cmd, root.path(), false);
    let result = server.call("vsm_task_run", json!({"task":"slow","timeout_seconds":30}));
    assert_eq!(result["isError"], true, "{result}");
    assert!(result.to_string().contains("deadline exceeded"), "{result}");
    assert!(
        root.path().join("container-removed").is_file(),
        "{result}; Docker calls: {:?}",
        ["image", "run", "ps", "rm"]
            .map(|call| { fs::read_to_string(root.path().join(format!("docker-{call}"))).ok() })
    );
    assert!(!root.path().join("container-label").exists());
}

#[test]
fn mcp_closes_output_pipes_held_by_background_processes() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let node = node_executable(&home.path().join("installs/node/1.0.0"));
    rust_fixture(
        &node,
        r#"fn main() {
        use std::{fs, io::{self, Write}, process::Command, thread, time::Duration};
        if std::env::args().nth(1).as_deref() == Some("background") {
            for _ in 0..500 {
                if std::path::Path::new("probe-pipes").exists() {
                    let stdout_closed = writeln!(io::stdout(), "late output").is_err();
                    let stderr_closed = writeln!(io::stderr(), "late error").is_err();
                    fs::write("pipe-status", format!("{stdout_closed} {stderr_closed}")).unwrap();
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
        } else {
            let _background = Command::new(std::env::current_exe().unwrap())
                .arg("background").spawn().unwrap();
            println!("foreground output");
            eprintln!("foreground error");
        }
    }"#,
    );
    fs::write(root.path().join(".tool-versions"), "node 1.0.0\n").unwrap();
    stdout(invoke(
        home.path(),
        root.path(),
        &["project", "init", "--mode", "versions"],
    ));
    let mut server = Mcp::start(home.path(), root.path(), root.path(), false);
    let result = server.call("vsm_run", json!({"command":"node","timeout_seconds":8}));
    assert_ne!(result["isError"], true, "{result}");
    assert_eq!(result["structuredContent"]["truncated"], true, "{result}");
    assert_eq!(result["structuredContent"]["stdout"], "foreground output\n");
    assert_eq!(result["structuredContent"]["stderr"], "foreground error\n");
    fs::write(root.path().join("probe-pipes"), "").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        if let Ok(status) = fs::read_to_string(root.path().join("pipe-status")) {
            if !status.is_empty() {
                assert_eq!(status, "true true");
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "background process did not report"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn workspace_task_cache_uses_execution_boundary() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let ancestor = tempdir().unwrap();
    let root = ancestor.path().join("workspace");
    fs::create_dir(&root).unwrap();
    fs::write(ancestor.path().join(".tool-versions"), "go 1.0.0\n").unwrap();
    let tool = |version| {
        executable(
            &home.path().join(format!("installs/go/{version}/bin")),
            "go",
        )
    };
    rust_fixture(
        &tool("1.0.0"),
        r#"fn main() {
        let exe = std::env::current_exe().unwrap();
        let version = exe.ancestors().nth(2).unwrap().file_name().unwrap().to_str().unwrap();
        std::fs::write("output.txt", version).unwrap();
    }"#,
    );
    for version in ["1.1.0", "1.2.0"] {
        write_executable(&tool(version), fs::read(tool("1.0.0")).unwrap());
    }
    fs::write(root.join("vsm.json"), json!({"schema_version":1,"tasks":{"build":{"command":["go"],"inputs":["input.txt"],"outputs":["output.txt"]}}}).to_string()).unwrap();
    fs::write(root.join("input.txt"), "unchanged input").unwrap();
    let run = |args: &[&str]| invoke(home.path(), &root, args);
    stdout(run(&["project", "trust"]));
    for (version, state) in [
        ("1.1.0", "success"),
        ("1.1.0", "cached"),
        ("1.2.0", "success"),
        ("1.2.0", "cached"),
    ] {
        fs::write(
            home.path().join(".tool-versions"),
            format!("go {version}\n"),
        )
        .unwrap();
        let report: Value =
            serde_json::from_str(&stdout(run(&["tasks", "run", "build", "--json"]))).unwrap();
        assert_eq!(report["success"], true);
        assert_eq!(report["tasks"][0]["state"], state);
        assert_eq!(
            fs::read_to_string(root.join("output.txt")).unwrap(),
            version
        );
    }
}

#[test]
fn lock_install_and_run_use_the_same_artifact_without_metadata() {
    use sha2::{Digest, Sha256};
    use std::{
        io::Cursor,
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use zip::{write::SimpleFileOptions, ZipWriter};
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let binary = executable(root.path(), "fixture");
    rust_fixture(&binary, r#"fn main() { println!("LOCKED-TOOL"); }"#);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        format!("fixture/bin/fixture{}", std::env::consts::EXE_SUFFIX),
        SimpleFileOptions::default().unix_permissions(0o755),
    )
    .unwrap();
    zip.write_all(&fs::read(binary).unwrap()).unwrap();
    let data = zip.finish().unwrap().into_inner();
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let address = server.local_addr().unwrap();
    let request_count = AtomicUsize::new(0);
    let checksum = hex::encode(Sha256::digest(&data));
    std::thread::scope(|scope| {
        let done = vsm_mcpserver::server::CancellationToken::new();
        let worker_done = done.clone();
        let count = &request_count;
        scope.spawn(move || {
            while !worker_done.is_cancelled() {
                let (mut stream, _) = match server.accept() {
                    Ok(conn) => conn,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        worker_done.wait_timeout(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(err) => panic!("{err}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut range_probe = false;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap() == 0 || header == "\r\n" {
                        break;
                    }
                    range_probe |= header.trim_end().eq_ignore_ascii_case("range: bytes=0-0");
                }
                count.fetch_add(1, Ordering::Relaxed);
                assert_eq!(first.split_whitespace().nth(1), Some("/fixture-1.0.0.zip"));
                let response = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                )
                .and_then(|()| {
                    if first.starts_with("GET ") {
                        stream.write_all(&data)
                    } else {
                        Ok(())
                    }
                });
                if let Err(err) = response {
                    assert!(
                        range_probe
                            && matches!(
                                err.kind(),
                                std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::ConnectionReset
                            ),
                        "{first}: {err}"
                    );
                }
            }
        });
        struct Stop(vsm_mcpserver::server::CancellationToken);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let _stop = Stop(done);
        let target = vsm_plugin::Target::current();
        let platform = format!("{}/{}", target.os, target.arch);
        let mut manifest = serde_json::json!({"name":"fixture","source":{"type":"github-releases","repo":"unused/metadata"},"url":format!("http://{address}/fixture-{{version}}.zip"),"assets":{(&platform):"unused"},"bin":"bin","env":{},"checksums":{(format!("1.0.0/{platform}")):checksum}});
        let file = home.path().join("plugins/fixture.json");
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::write(&file, manifest.to_string()).unwrap();
        let config = root.path().join("vsm.json");
        let spec = |version| {
            serde_json::json!({"schema_version":1,"tools":{"fixture":version}}).to_string()
        };
        fs::write(&config, spec("1.0.0")).unwrap();
        let run = |args: &[&str]| {
            command(home.path(), root.path())
                .env("NO_PROXY", "127.0.0.1")
                .args(args)
                .output()
                .unwrap()
        };
        stdout(run(&["lock", "--json"]));
        assert_eq!(request_count.load(Ordering::Relaxed), 0);
        stdout(run(&["install", "--locked"]));
        let before = request_count.load(Ordering::Relaxed);
        assert!(before > 0);
        assert!(stdout(run(&["run", "--locked", "--", "fixture"])).contains("LOCKED-TOOL"));
        stdout(run(&["install", "--locked"]));
        assert_eq!(request_count.load(Ordering::Relaxed), before);
        fs::write(&config, spec("2.0.0")).unwrap();
        assert!(!run(&["lock", "--check"]).status.success());
        assert!(!run(&["install", "--locked"]).status.success());
        fs::write(config, spec("1.0.0")).unwrap();
        manifest["bin"] = "different".into();
        fs::write(file, manifest.to_string()).unwrap();
        assert!(!run(&["run", "--locked", "--", "fixture"]).status.success());
    });
}

fn locked_task_fixture(home: &Path, root: &Path, requested: &str) -> impl Fn(&Path, &str) {
    use serde_json::json;
    use vsm_plugin::{github_backend::definition_id, registry::get, Target};

    let binary = |version: &str| executable(&home.join(format!("installs/go/{version}/bin")), "go");
    rust_fixture(
        &binary("1.25.0"),
        r#"fn main() {
        let exe = std::env::current_exe().unwrap();
        let version = exe.ancestors().nth(2).unwrap().file_name().unwrap().to_str().unwrap();
        std::fs::write("output.txt", version).unwrap();
    }"#,
    );
    write_executable(&binary("1.25.1"), fs::read(binary("1.25.0")).unwrap());
    let artifact = json!({"url":"https://example.com/archive.zip","sha256":"aa".repeat(32)});
    for version in ["1.25.0", "1.25.1"] {
        fs::write(
            home.join(format!("installs/go/{version}/.vsm-artifact.json")),
            artifact.to_string(),
        )
        .unwrap();
    }
    let target = Target::current();
    let platform = format!("{}/{}", target.os, target.arch);
    let definition = definition_id(get("go").unwrap().as_ref());
    let requested = requested.to_owned();
    fs::create_dir(root.join("backend")).unwrap();
    fs::write(root.join("input.txt"), "input").unwrap();
    move |at, version| {
        fs::write(at.join("vsm.lock"), json!({"schema_version":1,"tools":{"go":{
            "requested":requested,"definition":definition,"version":version,"platforms":{(platform.as_str()):artifact}
        }}}).to_string()).unwrap();
    }
}

#[test]
fn locked_tasks_validate_requirements_from_the_task_directory() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let backend = root.path().join("backend");
    let lock = locked_task_fixture(home.path(), root.path(), "1.25");
    fs::write(root.path().join("vsm.json"), json!({"schema_version":1,"tools":{"go":"1.24"},"tasks":{"build":{"command":["go"],"dir":"backend"}}}).to_string()).unwrap();
    fs::write(backend.join(".tool-versions"), "go 1.25\n").unwrap();
    lock(root.path(), "1.25.0");
    stdout(invoke(home.path(), root.path(), &["project", "trust"]));
    let report = json(invoke(
        home.path(),
        &backend,
        &["tasks", "run", "build", "--locked", "--json"],
    ));
    assert_eq!(report["tasks"][0]["state"], "success");
    assert_eq!(
        fs::read_to_string(backend.join("output.txt")).unwrap(),
        "1.25.0"
    );
}

#[test]
fn nested_task_lock_changes_invalidate_cached_outputs() {
    use serde_json::json;
    let home = tempdir().unwrap();
    let root = tempdir().unwrap();
    let backend = root.path().join("backend");
    let lock = locked_task_fixture(home.path(), root.path(), "1.25");
    fs::write(root.path().join("vsm.json"), json!({
        "schema_version":1,"tools":{"go":"1.25"},"tasks":{"build":{
            "command":["go"],"dir":"backend","inputs":["input.txt"],"outputs":["backend/output.txt"]
        }}
    }).to_string()).unwrap();
    fs::write(
        backend.join("vsm.json"),
        json!({"schema_version":1,"tools":{"go":"1.25"}}).to_string(),
    )
    .unwrap();
    lock(root.path(), "1.25.0");
    stdout(invoke(home.path(), root.path(), &["project", "trust"]));
    for (pin, state) in [
        ("1.25.0", "success"),
        ("1.25.0", "cached"),
        ("1.25.1", "success"),
    ] {
        lock(&backend, pin);
        let report = json(invoke(
            home.path(),
            root.path(),
            &["tasks", "run", "build", "--locked", "--json"],
        ));
        assert_eq!(report["tasks"][0]["state"], state);
        assert_eq!(fs::read_to_string(backend.join("output.txt")).unwrap(), pin);
    }
}

#[cfg(unix)]
#[test]
fn temporary_shell_selection_survives_startup_hook() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let user_home = tempdir().unwrap();
    for version in ["17", "21"] {
        let target = executable(
            &home.path().join(format!("installs/java/{version}/bin")),
            "java",
        );
        write_executable(&target, format!("#!/bin/sh\nprintf 'JAVA_{version}\\n'\n"));
    }
    let selection = home.path().join(".tool-versions");
    fs::write(&selection, "java 17\n").unwrap();
    fs::write(
        user_home.path().join(".bashrc"),
        r#"
eval "$("$VSM_TEST_CLI" activate bash)"
java -version
_vsm_hook
java -version
exit
"#,
    )
    .unwrap();
    let output = stdout(
        command(home.path(), cwd.path())
            .env("HOME", user_home.path())
            .env("VSM_TEST_CLI", env!("CARGO_BIN_EXE_vsm"))
            .env("VSM_JAVA_VERSION", "17")
            .env("VSM_PATH_BASE", "/usr/bin:/bin")
            .args(["shell", "java", "21", "bash"])
            .output()
            .unwrap(),
    );
    assert_eq!(output.matches("JAVA_21").count(), 2, "{output}");
    assert!(!output.contains("JAVA_17"));
    assert_eq!(fs::read_to_string(selection).unwrap(), "java 17\n");
}

#[cfg(windows)]
#[test]
fn cmd_global_selection_changes_in_same_running_session() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let tool = |version| {
        executable(
            &home.path().join(format!("installs/java/{version}/bin")),
            "java",
        )
    };
    rust_fixture(
        &tool("17.0.14"),
        r#"fn main() {
        println!("{}", std::env::current_exe().unwrap().ancestors().nth(2).unwrap().file_name().unwrap().to_string_lossy());
    }"#,
    );
    write_executable(&tool("21.0.1"), fs::read(tool("17.0.14")).unwrap());
    stdout(invoke(
        home.path(),
        cwd.path(),
        &["use", "-g", "java", "17.0.14"],
    ));
    let startup = cwd.path().join("same-session.cmd");
    fs::write(&startup, "@echo off\r\n\"%VSM_TEST_CLI%\" use -g java 17.0.14 || exit /b 21\r\ncall java -version || exit /b 22\r\n\"%VSM_TEST_CLI%\" use -g java 21.0.1 || exit /b 23\r\ncall java -version || exit /b 24\r\n\"%VSM_TEST_CLI%\" use -g java 17.0.14 || exit /b 25\r\ncall java -version || exit /b 26\r\n").unwrap();
    let path = std::env::join_paths(
        [
            home.path().join("shims"),
            tool("21.0.1").parent().unwrap().to_owned(),
        ]
        .into_iter()
        .chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )
    .unwrap();
    let shell = Path::new(&std::env::var_os("SystemRoot").unwrap())
        .join("System32")
        .join("cmd.exe");
    let directory = vsm_core::project::project_directory(cwd.path()).unwrap();
    let result = Command::new(shell)
        .current_dir(&directory)
        .env("VSM_HOME", home.path())
        .env("PATH", path)
        .env("PATHEXT", ".EXE;.CMD")
        .env("VSM_TEST_CLI", env!("CARGO_BIN_EXE_vsm"))
        .env("VSM_PROJECT_BOUNDARY", &directory)
        .env_remove("VSM_JAVA_VERSION")
        .args(["/D", "/V:OFF", "/C", "same-session.cmd"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let output = stdout(result);
    assert_eq!(
        output
            .lines()
            .filter(|line| matches!(*line, "17.0.14" | "21.0.1"))
            .collect::<Vec<_>>(),
        ["17.0.14", "21.0.1", "17.0.14"],
        "{output}"
    );
}

#[test]
fn global_switch_in_real_powershell() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    for version in ["17.0.12", "21.0.1"] {
        write_executable(
            &executable(
                &home.path().join(format!("installs/java/{version}/bin")),
                "java",
            ),
            "fixture",
        );
    }
    let mut shell = ["pwsh", "powershell"].into_iter().find_map(|name| {
        match Command::new(name)
            .args(["-NoProfile", "-Command", "exit 0"])
            .output()
        {
            Ok(out) if out.status.success() => Some(Command::new(name)),
            Ok(out) => panic!("{name}: {}", String::from_utf8_lossy(&out.stderr)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => panic!("{name}: {err}"),
        }
    });
    let args = ["env", "powershell"];
    let assert_home = |actual: &str, version: &str| {
        assert_same_path(
            actual,
            &home.path().join(format!("installs/java/{version}")),
        );
    };
    for (scope, version) in [
        (Some("-g"), "17.0.12"),
        (Some("-g"), "21.0.1"),
        (None, "17.0.12"),
    ] {
        let args_use = ["use"]
            .into_iter()
            .chain(scope)
            .chain(["java", version])
            .collect::<Vec<_>>();
        stdout(invoke(home.path(), cwd.path(), &args_use));
        let output = stdout(invoke(home.path(), cwd.path(), &args));
        let actual = output
            .lines()
            .find_map(|line| {
                line.strip_prefix("$env:JAVA_HOME = '")
                    .and_then(|path| path.strip_suffix('\''))
            })
            .unwrap();
        assert_home(actual, version);
    }
    let Some(ref mut shell) = shell else { return };
    fs::remove_file(cwd.path().join(".tool-versions")).unwrap();
    let directory = vsm_core::project::project_directory(cwd.path()).unwrap();
    let result = stdout(
        shell
            .current_dir(&directory)
            .env("VSM_HOME", home.path())
            .env("VSM_PROJECT_BOUNDARY", &directory)
            .env("VSM_TEST_CLI", env!("CARGO_BIN_EXE_vsm"))
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                r#"
$ErrorActionPreference='Stop'
Remove-Item env:VSM_PATH_BASE,env:VSM_JAVA_VERSION,env:_VSM_ENV_KEYS -ErrorAction SilentlyContinue
function global:prompt { 'dev> ' }
& $env:VSM_TEST_CLI use -g java 17.0.12
if ($LASTEXITCODE) {exit $LASTEXITCODE}
& $env:VSM_TEST_CLI activate powershell | Out-String | Invoke-Expression
[Console]::Out.WriteLine('FIRST='+$env:JAVA_HOME)
& $env:VSM_TEST_CLI use -g java 21.0.1
if ($LASTEXITCODE) {exit $LASTEXITCODE}
$null=prompt
[Console]::Out.WriteLine('SECOND='+$env:JAVA_HOME)
& $env:VSM_TEST_CLI use java 17.0.12
if ($LASTEXITCODE) {exit $LASTEXITCODE}
$null=prompt
[Console]::Out.WriteLine('PROJECT='+$env:JAVA_HOME)
"#,
            ])
            .output()
            .unwrap(),
    );
    for (label, version) in [
        ("FIRST=", "17.0.12"),
        ("SECOND=", "21.0.1"),
        ("PROJECT=", "17.0.12"),
    ] {
        assert_home(
            result
                .lines()
                .find_map(|line| line.strip_prefix(label))
                .unwrap(),
            version,
        );
    }
}

#[test]
fn real_ide_venv_keeps_python_and_pip_after_shell_refresh() {
    let mut python = Command::new(
        std::env::var_os("VSM_TEST_PYTHON")
            .unwrap_or_else(|| (if cfg!(windows) { "python" } else { "python3" }).into()),
    );
    for (key, _) in std::env::vars_os() {
        let name = key.to_string_lossy();
        if name.starts_with("_VSM_")
            || name.starts_with("VSM_PYTHON_")
            || matches!(
                name.as_ref(),
                "VIRTUAL_ENV" | "PYTHONHOME" | "PYTHONPATH" | "VSM_PATH_BASE"
            )
        {
            python.env_remove(key);
        }
    }
    let base = json(python.args(["-c", "import json,sys; print(json.dumps({'executable':sys.executable,'root':sys.base_prefix,'version':'.'.join(map(str,sys.version_info[:3]))}))"]).output().unwrap());
    let base_exe = base["executable"].as_str().unwrap();
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let cwd = vsm_core::project::project_directory(cwd.path()).unwrap();
    let sterile = |cmd: &mut Command| {
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("_VSM_")
                || name.starts_with("VSM_PYTHON_")
                || matches!(
                    name.as_ref(),
                    "VIRTUAL_ENV" | "PYTHONHOME" | "PYTHONPATH" | "VSM_PATH_BASE"
                )
            {
                cmd.env_remove(key);
            }
        }
        cmd.current_dir(&cwd)
            .env("VSM_HOME", home.path())
            .env("VSM_PROJECT_BOUNDARY", &cwd);
    };
    let cli = |args: &[&str]| {
        let mut cmd = command(home.path(), &cwd);
        sterile(&mut cmd);
        cmd.args(args);
        cmd
    };
    stdout(
        cli(&["adopt", "python", "--path", base_exe])
            .output()
            .unwrap(),
    );
    stdout(
        cli(&["use", "-g", "python", base["version"].as_str().unwrap()])
            .output()
            .unwrap(),
    );
    stdout(cli(&["reshim"]).output().unwrap());
    let wheel = cwd.join("vsm_venv_probe-0.0.0-py3-none-any.whl");
    let mut zip = zip::ZipWriter::new(fs::File::create(&wheel).unwrap());
    for (name, contents) in [
        ("vsm_venv_probe/__init__.py", "VALUE = 'venv-only'\n"),
        (
            "vsm_venv_probe-0.0.0.dist-info/METADATA",
            "Metadata-Version: 2.1\nName: vsm-venv-probe\nVersion: 0.0.0\n",
        ),
        (
            "vsm_venv_probe-0.0.0.dist-info/WHEEL",
            "Wheel-Version: 1.0\nGenerator: vsm-test\nRoot-Is-Purelib: true\nTag: py3-none-any\n",
        ),
        ("vsm_venv_probe-0.0.0.dist-info/RECORD", ""),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
    let probe = cwd.join("probe.py");
    fs::write(&probe, "import importlib.util,json,pathlib,sys\npathlib.Path(sys.argv[1]).write_text(json.dumps({'prefix':sys.prefix,'package':importlib.util.find_spec('vsm_venv_probe') is not None}),encoding='utf-8')\n").unwrap();
    let create_venv = |venv: &Path, options: &[&str]| {
        let mut cmd = Command::new(base_exe);
        sterile(&mut cmd);
        stdout(
            cmd.args(["-m", "venv"])
                .args(options)
                .arg(venv)
                .output()
                .unwrap(),
        );
    };
    let venv = cwd.join(if cfg!(windows) {
        "IDE project/.venv"
    } else {
        "IDE & project/.venv"
    });
    create_venv(&venv, &[]);
    let mut shell = if cfg!(windows) {
        Command::new("cmd")
    } else {
        Command::new("bash")
    };
    sterile(&mut shell);
    shell
        .env("VSM_TEST_CLI", env!("CARGO_BIN_EXE_vsm"))
        .env("VENV", &venv)
        .env("WHEEL", wheel)
        .env("PROBE", probe);
    if cfg!(windows) {
        let file = cwd.join("fixture.cmd");
        fs::write(&file, r#"@echo off
call :refresh || exit /b 21
call "%VENV%\Scripts\activate.bat" || exit /b 22
call :refresh || exit /b 23
call pip install --no-index --no-deps --no-compile --disable-pip-version-check "%WHEEL%" || exit /b 24
call python "%PROBE%" active.json || exit /b 25
"%VSM_TEST_CLI%" exec python -- python "%PROBE%" shim.json || exit /b 26
call :refresh || exit /b 27
call "%VENV%\Scripts\deactivate.bat" || exit /b 28
call :refresh || exit /b 29
if defined VIRTUAL_ENV exit /b 30
call python "%PROBE%" after.json
exit /b %errorlevel%
:refresh
"%VSM_TEST_CLI%" env cmd > refresh.cmd || exit /b 31
call refresh.cmd
"#.replace('\n', "\r\n")).unwrap();
        shell.args(["/D", "/V:OFF", "/C", "fixture.cmd"]);
    } else {
        shell.args([
            "--noprofile",
            "--norc",
            "-c",
            r#"
set -e
refresh() { local script; script=$("$VSM_TEST_CLI" env bash); eval "$script"; }
refresh
. "$VENV/bin/activate"
refresh
pip install --no-index --no-deps --no-compile --disable-pip-version-check "$WHEEL"
python "$PROBE" active.json
"$VSM_TEST_CLI" exec python -- python "$PROBE" shim.json
refresh
deactivate
refresh
test -z "${VIRTUAL_ENV:-}"
python "$PROBE" after.json
"#,
        ]);
    }
    stdout(shell.output().unwrap());
    for (label, path, package) in [
        ("active", venv.as_path(), true),
        ("shim", venv.as_path(), true),
        ("after", Path::new(base["root"].as_str().unwrap()), false),
    ] {
        let data: Value =
            serde_json::from_slice(&fs::read(cwd.join(format!("{label}.json"))).unwrap()).unwrap();
        assert_eq!(
            Path::new(data["prefix"].as_str().unwrap())
                .canonicalize()
                .unwrap(),
            path.canonicalize().unwrap(),
            "{label}"
        );
        assert_eq!(data["package"], package, "{label}");
    }
    let no_pip = cwd.join("without-pip");
    create_venv(&no_pip, &["--without-pip"]);
    for pip in ["pip", "pip3"] {
        let out = cli(&["exec", "python", "--", pip, "--version"])
            .env("VIRTUAL_ENV", &no_pip)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("No module named pip"),
            "{out:?}"
        );
    }
    let status = cli(&[
        "exec",
        "python",
        "--",
        "python",
        "-c",
        "import sys;sys.exit(42)",
    ])
    .env("VIRTUAL_ENV", no_pip)
    .status()
    .unwrap();
    assert_eq!(status.code(), Some(42));
}

#[test]
fn context_accepts_owned_shim_and_rejects_foreign_or_changed_shim() {
    let home = tempdir().unwrap();
    let cwd = tempdir().unwrap();
    let tool = executable(&home.path().join("installs/java/17/bin"), "java");
    write_executable(&tool, "metadata-only");
    fs::write(home.path().join(".tool-versions"), "java 17\n").unwrap();
    stdout(invoke(home.path(), cwd.path(), &["reshim"]));
    let owned = home.path().join("shims");
    let name = if cfg!(windows) { "java.cmd" } else { "java" };
    let shim = owned.join(name);
    let original = fs::read_to_string(&shim).unwrap();
    for mode in [
        "owned",
        "owned-stale-label",
        "modified",
        "stale-cli",
        "foreign",
    ] {
        let foreign = tempdir().unwrap();
        let search = if mode == "foreign" {
            foreign.path()
        } else {
            &owned
        };
        let content = match mode {
            "modified" => format!("{original}\necho changed\n"),
            "stale-cli" => original.replace(
                env!("CARGO_BIN_EXE_vsm"),
                &format!("{}-old", env!("CARGO_BIN_EXE_vsm")),
            ),
            _ => original.clone(),
        };
        if mode == "stale-cli" {
            assert_ne!(content, original);
        }
        write_executable(&search.join(name), content);
        let result = command(home.path(), cwd.path())
            .env(
                "_VSM_ACTIVE_VERSIONS",
                if mode == "owned-stale-label" {
                    "java@21"
                } else {
                    ""
                },
            )
            .env(
                "PATH",
                std::env::join_paths(std::iter::once(search.to_path_buf()).chain(
                    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
                ))
                .unwrap(),
            )
            .args(["context", "--json", "--check"])
            .output()
            .unwrap();
        let ready = mode.starts_with("owned");
        assert_eq!(
            result.status.success(),
            ready,
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let response: Value = serde_json::from_slice(&result.stdout).unwrap();
        let tools = response["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["state"] == "ready", ready, "{mode}");
        if ready {
            assert_eq!(tools[0]["active_version"], "17");
        }
    }
}

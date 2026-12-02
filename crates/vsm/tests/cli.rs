use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::Value;
use tempfile::tempdir;

fn invoke(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vsm"))
        .env("VSM_HOME", home)
        .env_remove("VSM_PROJECT_BOUNDARY")
        .env_remove("VSM_MCP_EXPECT_MODE")
        .current_dir(cwd)
        .args(args)
        .output()
        .unwrap()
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
    let invalid = invoke(&home, dir.path(), &["help", "project", "unknown"]);
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("未知帮助主题"));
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
    let command = if cfg!(windows) {
        serde_json::json!(["cmd.exe", "/D", "/C", "exit", "0"])
    } else {
        serde_json::json!(["sh", "-c", "exit 0"])
    };
    fs::write(
        root.path().join("vsm.json"),
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "tasks": {"prepare": {"command": command}, "build": {"depends": ["prepare"]}}
        }))
        .unwrap(),
    )
    .unwrap();
    let run = |args: &[&str]| invoke(home.path(), root.path(), args);
    assert!(!run(&["tasks", "run", "build"]).status.success());
    stdout(run(&["project", "trust"]));
    let report: Value =
        serde_json::from_str(&stdout(run(&["tasks", "run", "build", "--json"]))).unwrap();
    assert_eq!(report["success"], true);
    assert_eq!(report["tasks"][0]["name"], "prepare");
    assert_eq!(report["tasks"][1]["state"], "success");
}

//! Port of `internal/core/terminal_windows.go` (piece 7).

use std::{
    env, fs,
    io::Write,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde_json::json;
use vsm_config::workspace::read_bounded;
use vsm_logging::{record, start};
use vsm_plugin::{
    registry::{detect_commands, get, is_service_tool, names},
    sdk_metadata::{metadata_kind, read_sdk_metadata},
};

use crate::{
    activation_diagnostics::windows_executable_exts,
    activation_status::same_command_file,
    activator::path_dirs,
    cmd_activation_check::{CmdActivationCheck, CmdToolActivation},
    cmd_profile::{cmd_activation_command, windows_cmd_path},
    install_root::find_executable,
    safety::same_dir,
    sysproc_windows::command_output,
    version_unavailable::VersionUnavailableError,
    Activator,
};

fn find_cmd_command(dirs: &[String], name: &str, extensions: &[String]) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|dir| {
            extensions
                .iter()
                .map(move |ext| Path::new(dir).join(format!("{name}{ext}")))
        })
        .find(|p| p.is_file())
}

struct ProbeEnvironment<'a> {
    dir: &'a Path,
    home: &'a Path,
    dirs: &'a [String],
    path_ext: &'a str,
    trace_id: &'a str,
}

fn probe_cmd_lookup_version(tool: &str, name: &str, env: &ProbeEnvironment<'_>) -> Result<String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c))
    {
        bail!("无法安全验证 cmd 命令名");
    }
    let mut file = tempfile::Builder::new()
        .prefix("vsm-command-check-")
        .suffix(".cmd")
        .tempfile()?;
    write!(file, "@echo off\r\n@call {name} %*\r\n")?;
    let file = file.into_temp_path();
    probe_version(tool, &file, Some(env))
}

impl Activator {
    fn cmd_activation_environment(&self, dir: &Path, mode: &str) -> Result<(Vec<String>, String)> {
        let mut fields = self.activation_fields();
        fields.insert("scope".into(), json!("controlled-cmd"));
        fields.insert("cmd_mode".into(), json!(mode));
        fields.insert("directory".into(), json!(dir));
        let finish = start("activation", "cmd.verify.environment", fields.clone());
        let result = (|| {
            let activation = cmd_activation_command(&self.paths.root)?;
            let mut cmd = Command::new(windows_cmd_path());
            cmd.current_dir(dir)
                .env("VSM_HOME", &self.paths.root)
                .env("_VSM_CMD_SCOPE", "controlled-cmd")
                .env("VSM_ACTIVATION_OPERATION", &self.trace_id)
                .raw_arg(format!(
                    "/D /U /V:{mode} /S /C \"{activation} >nul & set PATH\""
                ));
            let (status, out, err) = command_output(&mut cmd, Duration::from_secs(10))
                .with_context(|| format!("cmd /V:{mode} 激活验证失败"))?;
            if !status.success() {
                bail!(
                    "cmd /V:{mode} 激活验证失败: {status} ({})",
                    normalize_probe_text(&err).trim()
                );
            }
            if out.len() % 2 != 0 {
                bail!("cmd /V:{mode} 返回无效的 Unicode PATH");
            }
            let text = decode_utf16(&out, false);
            let mut dirs = Vec::new();
            let mut extensions = String::new();
            for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
                if key.eq_ignore_ascii_case("PATH") {
                    dirs = env::split_paths(value)
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                } else if key.eq_ignore_ascii_case("PATHEXT") {
                    extensions = value.into();
                }
            }
            if !dirs
                .first()
                .is_some_and(|dir: &String| same_dir(dir, self.paths.shims()))
            {
                bail!("cmd /V:{mode} 激活后 VSM shims 仍未排在 PATH 最前面");
            }
            fields.insert("path_head".into(), json!(&dirs[..dirs.len().min(12)]));
            fields.insert("pathext".into(), json!(extensions));
            fields.insert("shims_first".into(), json!(true));
            record(
                "info",
                "activation",
                "cmd.verify.environment.result",
                fields,
            );
            Ok((dirs, extensions))
        })();
        finish(result.as_ref().err());
        result
    }

    pub fn verify_cmd_activation(&self, dir: impl AsRef<Path>) -> Result<CmdActivationCheck> {
        let dir = dir.as_ref();
        let mut a = self.clone();
        if a.trace_id.is_empty() {
            a.trace_id = vsm_logging::new_operation_id();
        }
        let (dirs, path_ext) = a.cmd_activation_environment(dir, "OFF")?;
        if a.cmd_activation_environment(dir, "ON")? != (dirs.clone(), path_ext.clone()) {
            bail!("cmd /V:OFF 与 /V:ON 的激活环境不一致");
        }
        let extensions = windows_executable_exts(&path_ext);
        let mut check = CmdActivationCheck {
            passed: true,
            path_ext_repaired: !has_cmd_extension(&env::var("PATHEXT").unwrap_or_default())
                && has_cmd_extension(&path_ext),
            path_ext,
            cmd_modes: vec!["OFF".into(), "ON".into()],
            ..CmdActivationCheck::default()
        };
        let home = tempfile::Builder::new()
            .prefix("vsm-shim-home-check-")
            .tempdir()
            .context("创建命令入口验证环境失败")?;
        let lookup = std::iter::once(dir.to_string_lossy().into_owned())
            .chain(dirs.iter().cloned())
            .collect::<Vec<_>>();
        let probe_env = ProbeEnvironment {
            dir,
            home: home.path(),
            dirs: &dirs,
            path_ext: &check.path_ext,
            trace_id: &a.trace_id,
        };
        let commands = detect_commands();
        let ambient = path_dirs();
        for tool in names() {
            if is_service_tool(&tool) {
                continue;
            }
            let resolved = a.resolver.resolve(&tool, dir);
            if resolved.spec.is_empty() && resolved.error.is_empty() {
                continue;
            }
            let name = commands
                .get(&tool)
                .and_then(|commands| commands.first())
                .unwrap_or(&tool);
            let before = find_executable(&ambient, name).unwrap_or_default();
            let command = find_cmd_command(&lookup, name, &extensions).unwrap_or_default();
            let mut row = CmdToolActivation {
                tool: tool.clone(),
                version: resolved.version,
                requested_version: resolved.spec,
                source: resolved.source,
                error: resolved.error,
                install_root: a.paths.installs().to_string_lossy().into_owned(),
                installed_versions: a.registry.installed(&tool).unwrap_or_default(),
                before: before.to_string_lossy().into_owned(),
                command: command.to_string_lossy().into_owned(),
                ..CmdToolActivation::default()
            };
            let executable = match a.which(&tool, dir) {
                Ok(path) => path,
                Err(err) => {
                    row.error = err.to_string();
                    if err.is::<VersionUnavailableError>() {
                        row.code = "version-not-installed".into();
                        row.action = "在当前安装目录安装或纳管所需版本。若刚更改过安装目录，请恢复原目录；更改目录不会迁移已有安装。".into();
                    }
                    PathBuf::new()
                }
            };
            row.executable = executable.to_string_lossy().into_owned();
            let shim = a.paths.shims().join(format!("{name}.cmd"));
            row.passed = row.error.is_empty()
                && (same_command_file(&command, &shim) || same_command_file(&command, &executable));
            if row.passed {
                a.verify_cmd_tool(name, &command, &executable, &probe_env, &mut row);
            }
            if !row.passed && row.error.is_empty() {
                let (code, error, action) = if command.parent().is_some_and(|p| same_dir(p, dir)) {
                    ("current-directory-override", "当前工作目录中的同名程序优先于版本管理器，版本尚未切换", "在不含该程序的项目目录执行命令，或确认用途后自行移动该同名文件。VSM 不会删除原程序。")
                } else if command
                    .parent()
                    .is_some_and(|p| same_dir(p, a.paths.shims()))
                {
                    ("shim-shadowed", "VSM 入口目录中存在优先级更高的同名程序，版本尚未切换", "确认实际命中的文件用途后移出该入口目录，再点击「激活 PATH」。VSM 不会删除该文件。")
                } else if !shim.is_file() {
                    (
                        "shim-missing",
                        "版本管理器的命令入口没有生成，版本尚未切换",
                        "检查安全软件是否拦截写入，允许 VSM 写入数据目录后重试「激活 PATH」。",
                    )
                } else {
                    ("command-bypassed", "系统仍优先运行原来的程序，版本尚未切换", "点击「重新验证」；若仍失败，可复制下方诊断详情反馈，包含实际命中的程序和所选程序。")
                };
                row.code = code.into();
                row.error = error.into();
                row.action = action.into();
            }
            if !row.passed && row.code.is_empty() {
                row.code = "runtime-failed".into();
                row.action =
                    "检查下方所选程序是否可以运行；可重新检测并纳管正确版本后重试。".into();
            }
            check.passed &= row.passed;
            let mut fields = a.activation_fields();
            for (key, value) in [
                ("scope", json!("controlled-cmd")),
                ("tool", json!(row.tool)),
                ("selected_version", json!(row.version)),
                ("passed", json!(row.passed)),
                ("command", json!(row.command)),
                ("selected_executable", json!(row.executable)),
                ("owner_home_verified", json!(row.passed)),
                ("expected_version", json!(row.expected_version)),
                ("actual_version", json!(row.actual_version)),
                ("source", json!(row.source)),
                ("requested_version", json!(row.requested_version)),
                ("installed_versions", json!(row.installed_versions)),
                ("code", json!(row.code)),
                ("error", json!(row.error)),
                ("action", json!(row.action)),
                ("verification", json!(row.verification)),
            ] {
                fields.insert(key.into(), value);
            }
            record(
                if row.passed { "info" } else { "warn" },
                "activation",
                "cmd.verify.tool",
                fields,
            );
            check.tools.push(row);
        }
        Ok(check)
    }

    fn verify_cmd_tool(
        &self,
        name: &str,
        command: &Path,
        executable: &Path,
        env: &ProbeEnvironment<'_>,
        row: &mut CmdToolActivation,
    ) {
        let plugin = get(&row.tool);
        let manual = plugin
            .as_ref()
            .and_then(|p| p.manifest())
            .is_some_and(|m| m.version_manual);
        if manual {
            row.expected_version.clone_from(&row.version);
            row.verification = "path".into();
            row.action =
                "已核验所选命令入口；版本标识由用户提供，未自动读取或核验软件版本。".into();
        } else {
            let metadata = !metadata_kind(&row.tool).is_empty();
            let expected = expected_version(&row.tool, executable, metadata);
            match expected {
                Ok(expected) => row.expected_version = expected,
                Err(e) => {
                    row.error = format!("无法执行所选程序读取版本: {e}");
                    row.passed = false;
                    return;
                }
            }
            if metadata {
                row.verification = "metadata".into();
                row.action = "已核验命令入口、所属配置和 SDK 版本元数据；未启动宿主软件，运行及授权状态需在使用时确认。".into();
            } else {
                match probe_cmd_lookup_version(&row.tool, name, env) {
                    Ok(version) => {
                        row.actual_version = version;
                        if row.actual_version != row.expected_version {
                            row.error = format!(
                                "经 shim 返回 {}，所选程序返回 {}",
                                row.actual_version, row.expected_version
                            );
                            row.passed = false;
                        }
                    }
                    Err(e) => {
                        row.error = format!("经 shim 执行失败: {e}");
                        row.code = "shim-dispatch-failed".into();
                        row.action = "命令入口未能使用所属配置运行程序；请点击「激活 PATH」重建入口，仍失败时复制诊断信息反馈。".into();
                        row.passed = false;
                    }
                }
                return;
            }
        }
        row.passed = self.command_matches(&row.tool, command, executable);
        if row.passed && !manual {
            row.actual_version.clone_from(&row.expected_version);
        } else if !row.passed {
            row.error = "命令入口与当前 VSM 配置不一致".into();
            row.code = "shim-dispatch-failed".into();
        }
    }
}

fn expected_version(tool: &str, bin: &Path, metadata: bool) -> Result<String> {
    if metadata {
        return Ok(read_sdk_metadata(tool, &bin.to_string_lossy())?.1);
    }
    if tool == "flutter" {
        let cache = fs::canonicalize(bin).ok().and_then(|path| {
            path.parent()
                .map(|path| path.join("cache/flutter.version.json"))
        });
        if let Some(version) = cache
            .and_then(|path| read_bounded(path, 64 << 10).ok())
            .and_then(|data| serde_json::from_slice::<serde_json::Value>(&data).ok())
            .and_then(|json| json.get("frameworkVersion")?.as_str().map(str::to_owned))
        {
            return Ok(version);
        }
        bail!(
            "Flutter 缺少缓存版本元数据；请先在自己的终端完成 flutter --version 初始化后重新检测"
        );
    }
    probe_version(tool, bin, None)
}

fn has_cmd_extension(value: &str) -> bool {
    value
        .split(';')
        .any(|ext| ext.trim().eq_ignore_ascii_case(".CMD"))
}

fn probe_version(tool: &str, bin: &Path, env: Option<&ProbeEnvironment<'_>>) -> Result<String> {
    let plugin = get(tool);
    let manifest = plugin.as_ref().and_then(|p| p.manifest());
    let custom_flag = manifest
        .map(|m| m.version_flag.as_str())
        .filter(|s| !s.is_empty());
    let custom_pattern = manifest
        .map(|m| m.version_pattern.as_str())
        .filter(|s| !s.is_empty());
    let flags = if let Some(flag) = custom_flag {
        vec![flag]
    } else {
        match tool {
            "go" | "ballerina" | "hare" => vec!["version"],
            "maven" => vec!["--version", "-version"],
            "python" => vec!["--version", "-V"],
            "lua" => vec!["-v"],
            "java" => vec!["-version", "--version"],
            "dotnet" => vec!["--list-sdks"],
            "msvc" | "tcl" | "erlang" => vec![""],
            _ => vec!["--version", "version", "-version"],
        }
    };
    let pattern = custom_pattern.unwrap_or(match tool {
        "go" => r"(?m)^go version go(\d+\.\d+(?:\.\d+)?(?:(?:beta|rc)\d+)?)\s",
        "maven" => r"(?m)^Apache Maven\s+(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)",
        "python" => r"(?m)^Python\s+(\d+\.\d+(?:\.\d+)?(?:(?:a|b|rc)\d+)?)",
        "lua" => {
            r"(?m)^(?:Lua|LuaJIT)[ \t]+(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.-]+)?)(?:[ \t\r\n]|$)"
        }
        "msvc" => r"(?im)Microsoft.*C/C\+\+.*Compiler Version\s+(\d+(?:\.\d+)+)",
        "erlang" => r"^\s*(\d+(?:\.\d+)*)\s*$",
        "dotnet" => r"(?m)^\s*(\d+\.\d+\.\d+)\s+\[",
        _ => r"(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.-]+)?)",
    });
    let pattern = Regex::new(pattern)?;
    let ansi = Regex::new(r"\x1b\[[0-9;]*m")?;
    let mut failure = anyhow!("版本命令未返回可识别的版本号");
    for flag in flags {
        let args = match tool {
            "godot" => vec!["--headless", "--version"],
            "j" => vec!["-jprofile"],
            "rebol" => vec![
                "-w",
                "--do",
                "print rejoin [{Rebol } mold system/version] quit",
            ],
            "erlang" => vec![
                "-noshell",
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-eval",
                r#"io:format("~s~n",[erlang:system_info(otp_release)]),halt()."#,
            ],
            _ if flag.is_empty() => vec![],
            _ => vec![flag],
        };
        let mut cmd = version_command(bin, &args)?;
        if let Some(env) = env {
            cmd.current_dir(env.dir)
                .env("VSM_HOME", env.home)
                .env("PATH", env.dirs.join(";"))
                .env("PATHEXT", env.path_ext)
                .env("_VSM_CMD_SCOPE", "controlled-cmd")
                .env("VSM_ACTIVATION_OPERATION", env.trace_id);
        }
        if tool == "go" {
            cmd.env("GOTOOLCHAIN", "local").env_remove("GOROOT");
        }
        if tool == "python" && env.is_none() {
            cmd.env_remove("PYTHONHOME").env_remove("PYTHONPATH");
        }
        if tool == "erlang" || tool == "msvc" {
            for key in [
                "ERL_FLAGS",
                "ERL_AFLAGS",
                "ERL_ZFLAGS",
                "ERL_LIBS",
                "CL",
                "_CL_",
            ] {
                cmd.env_remove(key);
            }
        }
        if tool == "dotnet" {
            cmd.env("DOTNET_MULTILEVEL_LOOKUP", "0");
            for (key, _) in env::vars_os().filter(|(k, _)| {
                k.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("DOTNET_ROOT")
            }) {
                cmd.env_remove(key);
            }
        }
        let (status, out, err) = match command_output(&mut cmd, Duration::from_secs(4)) {
            Ok(output) => output,
            Err(e) => {
                failure = e.into();
                continue;
            }
        };
        let text = format!(
            "{}\n{}",
            normalize_probe_text(&out),
            normalize_probe_text(&err)
        );
        let text = ansi.replace_all(&text, "");
        if !status.success()
            && !matches!(
                (tool, status.code()),
                ("msvc", Some(2)) | ("delphi", Some(1))
            )
        {
            failure = anyhow!(
                "{flag}: {status}；{}",
                text.trim().chars().take(512).collect::<String>()
            );
            continue;
        }
        let versions = pattern
            .captures_iter(&text)
            .filter_map(|m| m.get(1).map(|s| s.as_str()));
        let version = if tool == "dotnet" {
            versions.max_by(|a, b| crate::versions::compare_versions(a, b))
        } else {
            versions.into_iter().next()
        };
        if let Some(version) = version {
            return Ok(version.into());
        }
    }
    Err(failure)
}

fn version_command(bin: &Path, args: &[&str]) -> Result<Command> {
    let extension = bin
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default();
    if extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat") {
        let path = bin.to_string_lossy();
        if path.contains(['%', '"', '\r', '\n', '\0'])
            || args.iter().any(|arg| {
                !arg.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b" _.-+".contains(&b))
            })
        {
            bail!("批处理版本探测不支持该路径，请选择安装目录以读取元数据");
        }
        let mut cmd = Command::new(windows_cmd_path());
        cmd.raw_arg(format!("/D /V:OFF /S /C \"\"{path}\" {}\"", args.join(" ")));
        Ok(cmd)
    } else {
        let mut cmd = Command::new(bin);
        cmd.args(args);
        Ok(cmd)
    }
}

fn normalize_probe_text(data: &[u8]) -> String {
    if let Some(tail) = data.strip_prefix(b"\xff\xfe") {
        return decode_utf16(tail, false);
    }
    if let Some(tail) = data.strip_prefix(b"\xfe\xff") {
        return decode_utf16(tail, true);
    }
    if data.len() >= 4 && data.len() % 2 == 0 {
        let odd = data.iter().skip(1).step_by(2).filter(|b| **b == 0).count();
        let even = data.iter().step_by(2).filter(|b| **b == 0).count();
        if odd.max(even) >= data.len() / 4 {
            return decode_utf16(data, even > odd);
        }
    }
    String::from_utf8_lossy(data).replace('\0', "")
}

fn decode_utf16(data: &[u8], big_endian: bool) -> String {
    let units = (0..data.len() / 2)
        .map(|i| {
            let pair = [data[2 * i], data[2 * i + 1]];
            if big_endian {
                u16::from_be_bytes(pair)
            } else {
                u16::from_le_bytes(pair)
            }
        })
        .collect::<Vec<_>>();
    String::from_utf16_lossy(&units)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        activator::tests::{fixture, write_executable},
        cmd_profile::cmd_startup_script,
    };
    use vsm_config::toolversions::set_in;

    fn activate(root: &Path, tools: &[(&str, &str)]) -> Activator {
        let mut a = fixture(root);
        for (tool, version) in tools {
            set_in(a.paths.global_tool_versions(), tool, version).unwrap();
            let plugin = get(tool).unwrap();
            let install = a.paths.install_dir(tool, version);
            let bin = plugin.bin_paths(&install.to_string_lossy())[0].clone();
            let executable = Path::new(&bin).join(format!("{tool}.cmd"));
            let banner = if *tool == "python" {
                format!("Python {version}")
            } else {
                format!("v{version}")
            };
            write_executable(&executable, &format!("@echo off\r\necho {banner}\r\n"));
            if *tool == "java" {
                fs::remove_file(Path::new(&bin).join("java.exe")).unwrap();
            }
        }
        let cli = root.join("test-cli.cmd");
        let mut script = String::from("@echo off\r\n");
        for (tool, version) in tools {
            let banner = if *tool == "python" {
                format!("Python {version}")
            } else {
                format!("v{version}")
            };
            script.push_str(&format!("@if \"%2\"==\"{tool}\" if exist \"%VSM_HOME%\\installs\\{tool}\" (echo {banner} & exit /b 0)\r\n"));
        }
        script.push_str("exit /b 1\r\n");
        write_executable(&cli, &script);
        a.vsm_exe = cli.to_string_lossy().into_owned();
        a.generate_shims().unwrap();
        fs::write(root.join("vsm-cmd-init.cmd"), cmd_startup_script(root)).unwrap();
        a
    }

    #[test]
    fn normalize_probe_text_decodes_windows_utf16() {
        let text = "bash v1\r\n";
        let le: Vec<_> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<_> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(normalize_probe_text(&le), text);
        assert_eq!(normalize_probe_text(&be), text);
        assert_eq!(normalize_probe_text(b"plain output\n"), "plain output\n");
    }

    #[test]
    fn cmd_activation_discovers_all_configured_tools() {
        let home = tempfile::tempdir().unwrap();
        let a = activate(
            home.path(),
            &[
                ("java", "17.0.12"),
                ("node", "22.22.0"),
                ("python", "3.13.0"),
            ],
        );
        let project = tempfile::tempdir().unwrap();
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert!(check.passed && check.tools.len() == 3, "{check:?}");
        for row in check.tools {
            assert!(
                Path::new(&row.command).starts_with(a.paths.shims()),
                "{row:?}"
            );
            assert_eq!(row.actual_version, row.version);
        }
        let local = project.path().join("java.cmd");
        write_executable(&local, "@echo wrong\r\n");
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert_eq!(
            check
                .tools
                .iter()
                .find(|row| row.tool == "java")
                .unwrap()
                .code,
            "current-directory-override",
            "{check:?}"
        );
        fs::remove_file(local).unwrap();
        let shadow = a.paths.shims().join("java.exe");
        write_executable(&shadow, "shadow");
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert_eq!(
            check
                .tools
                .iter()
                .find(|row| row.tool == "java")
                .unwrap()
                .code,
            "shim-shadowed",
            "{check:?}"
        );
    }

    #[test]
    fn cmd_activation_explains_missing_versions_in_changed_install_root() {
        let home = tempfile::tempdir().unwrap();
        let mut a = activate(home.path(), &[("java", "17.0.12"), ("node", "22.22.0")]);
        let project = tempfile::tempdir().unwrap();
        let new = home.path().join("new-installs");
        a.paths.installs_root = Some(new.clone());
        a.registry.paths = a.paths.clone();
        a.resolver.paths = a.paths.clone();
        a.resolver.registry = a.registry.clone();
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert!(!check.passed && check.tools.len() == 2, "{check:?}");
        for row in check.tools {
            assert_eq!(row.code, "version-not-installed", "{row:?}");
            assert_eq!(row.install_root, new.to_string_lossy());
            assert!(
                row.error.contains(&row.install_root) && row.action.contains("恢复原目录"),
                "{row:?}"
            );
        }
    }

    #[test]
    fn cmd_activation_rejects_wrong_runtime_behind_shim() {
        let home = tempfile::tempdir().unwrap();
        let a = activate(home.path(), &[("java", "17.0.12")]);
        let project = tempfile::tempdir().unwrap();
        write_executable(&a.paths.shims().join("java.cmd"), "@echo v21.0.1\r\n");
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert!(
            !check.passed
                && check.tools[0].error.contains("21.0.1")
                && check.tools[0].error.contains("17.0.12"),
            "{check:?}"
        );
    }

    #[test]
    fn cmd_activation_rejects_shim_that_depends_on_inherited_home() {
        let home = tempfile::tempdir().unwrap();
        let a = activate(home.path(), &[("java", "17.0.12")]);
        let project = tempfile::tempdir().unwrap();
        write_executable(&a.paths.shims().join("java.cmd"), "@if exist \"%VSM_HOME%\\installs\\java\" (echo v17.0.12 & exit /b 0)\r\n@exit /b 1\r\n");
        let check = a.verify_cmd_activation(project.path()).unwrap();
        assert!(
            !check.passed && check.tools[0].code == "shim-dispatch-failed",
            "{check:?}"
        );
    }

    #[test]
    fn cmd_activation_repairs_missing_cmd_extension() {
        const HOME: &str = "VSM_CMD_EXT_CHECK_HOME";
        if let Some(home) = env::var_os(HOME) {
            let home = Path::new(&home);
            let a = activate(home, &[("java", "17.0.12")]);
            let project = tempfile::tempdir().unwrap();
            let check = a.verify_cmd_activation(project.path()).unwrap();
            assert!(check.passed && check.path_ext_repaired, "{check:?}");
            assert_eq!(check.cmd_modes, ["OFF", "ON"]);
            assert_eq!(check.tools[0].actual_version, "17.0.12");
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let out = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "terminal_windows::tests::cmd_activation_repairs_missing_cmd_extension",
            ])
            .env(HOME, home.path())
            .env("VSM_HOME", home.path())
            .env("PATHEXT", ".EXE")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"));
    }

    #[test]
    fn cmd_existing_session_with_system_java_before_shims() {
        let home = tempfile::tempdir().unwrap();
        let a = activate(home.path(), &[("java", "17.0.12")]);
        let system = home.path().join("system java");
        write_executable(&system.join("java.cmd"), "@echo v21.0.1\r\n");
        let script = home.path().join("existing.cmd");
        fs::write(
            &script,
            format!(
                "@echo off\r\ncall java -version\r\n{}\r\ncall java -version\r\n",
                cmd_activation_command(&a.paths.root).unwrap()
            ),
        )
        .unwrap();
        let paths = env::join_paths([system, a.paths.shims()]).unwrap();
        let output = Command::new(windows_cmd_path())
            .env("PATH", paths)
            .env("PATHEXT", ".EXE;.CMD")
            .raw_arg(format!("/D /V:OFF /S /C \"\"{}\"\"", script.display()))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .replace("\r\n", "\n"),
            "v21.0.1\nv17.0.12"
        );
    }
}

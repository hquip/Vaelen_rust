//! Port of `internal/core/detect.go` (piece 6). `SystemVersion` is a cross-crate contract.

use anyhow::{anyhow, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{mpsc, Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use crate::detect_conda::{describe_runtime, detect_conda_python, runtime_identity};
use crate::detect_go::{go_probe_env, parse_go_version_output, probe_go_version};
use crate::detect_maven::probe_maven_metadata;
#[cfg(not(windows))]
use crate::detect_process_unix::version_probe_command;
#[cfg(windows)]
use crate::detect_process_windows::version_probe_command;
use crate::safety::{canonical_path, clean_path, path_within};
use crate::versions::compare_versions;

/// A language runtime found on the system (not managed by vsm).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemVersion {
    pub tool: String,
    pub command: String,
    pub path: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub environment: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub managed_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_origin: String,
}

impl SystemVersion {
    pub fn registry_version(&self) -> &str {
        if self.managed_version.is_empty() {
            &self.version
        } else {
            &self.managed_version
        }
    }
}

static VERSION_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d+(\.\d+)+").unwrap());
/// Quoted `java -version` banner: keeps legacy update suffixes (`1.8.0_392`)
/// and feature-only releases (`17`, `21-ea`).
static JAVA_VERSION_BANNER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^(?:java|openjdk) version "(\d+(?:\.\d+)*(?:_\d+)?(?:[-+][0-9A-Za-z.-]+)?)""#)
        .unwrap()
});

/// Discovers language runtimes already on the machine: every PATH directory with
/// every executable suffix (several versions of one language side by side,
/// skipping 0-byte Windows app execution aliases), then `*_HOME`-style
/// environment variables and Conda environments. `exclude_dir` skips vsm's shims.
pub fn detect_system(
    commands: &BTreeMap<String, Vec<String>>,
    exclude_dir: &str,
) -> Vec<SystemVersion> {
    let probe_commands = vsm_plugin::registry::probe_commands();
    let exclude = norm_dir(exclude_dir);
    let path = getenv("PATH");
    let dirs: Vec<PathBuf> = if path.is_empty() {
        Vec::new()
    } else {
        std::env::split_paths(&path).collect()
    };
    let exts = executable_exts();

    let mut out = Vec::new();
    let mut seen_bin = BTreeSet::new();
    let mut seen_key = BTreeSet::new();

    for (tool, names) in commands {
        let names = if vsm_plugin::registry::is_service_tool(tool) {
            probe_commands.get(tool).cloned().unwrap_or_default()
        } else {
            names.clone()
        };
        for dir in &dirs {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let dir_text = dir.to_string_lossy();
            if !exclude.is_empty() && path_within(&exclude, norm_dir(&dir_text)) {
                continue;
            }
            for name in &names {
                for ext in &exts {
                    let full = dir.join(format!("{name}{ext}"));
                    if cfg!(windows)
                        && tool == "bash"
                        && dir
                            .file_name()
                            .is_some_and(|b| b.eq_ignore_ascii_case("System32"))
                    {
                        continue; // Windows' WSL launcher is not a Bash runtime.
                    }
                    if cfg!(windows)
                        && tool == "j"
                        && full
                            .file_stem()
                            .is_some_and(|s| s.eq_ignore_ascii_case("jconsole"))
                    {
                        continue; // JDK jconsole is unrelated to the J language engine.
                    }
                    match fs::metadata(&full) {
                        Ok(info) if !info.is_dir() && info.len() > 0 => {}
                        _ => continue,
                    }
                    let full = full.to_string_lossy().into_owned();
                    let real = runtime_identity(tool, &full);
                    if seen_bin.contains(&real) {
                        continue;
                    }
                    let (ver, probe_err) = match probe_version(tool, &full) {
                        Ok(v) => (v, None),
                        Err(e) => (String::new(), Some(e)),
                    };
                    let mut sv = describe_runtime(tool, &format!("{name}{ext}"), &full, &ver);
                    if !ver.is_empty()
                        && !seen_key.insert(format!("{tool}@{}", sv.registry_version()))
                    {
                        continue;
                    }
                    seen_bin.insert(real);
                    if let Some(e) = probe_err {
                        sv.version_error = e.to_string();
                    }
                    out.push(sv);
                }
            }
        }
    }

    let mut extra = detect_from_env(Some(commands));
    extra.extend(detect_conda_python(commands));
    for sv in extra {
        let parent = Path::new(&sv.path).parent().unwrap_or(Path::new(""));
        if !exclude.is_empty() && path_within(&exclude, norm_dir(&parent.to_string_lossy())) {
            continue;
        }
        let real = runtime_identity(&sv.tool, &sv.path);
        if seen_bin.contains(&real) {
            continue;
        }
        if !sv.version.is_empty()
            && !seen_key.insert(format!("{}@{}", sv.tool, sv.registry_version()))
        {
            continue;
        }
        seen_bin.insert(real);
        out.push(sv);
    }
    out
}

/// Environment variables pointing at an install root; the main command lives in
/// the root or its `bin/` directory.
const ENV_RUNTIME_HINTS: &[(&str, &str, &str)] = &[
    ("JAVA_HOME", "java", "java"),
    ("JDK_HOME", "java", "java"),
    ("GOROOT", "go", "go"),
    ("NODE_HOME", "node", "node"),
    ("DENO_INSTALL", "deno", "deno"),
    ("BUN_INSTALL", "bun", "bun"),
    ("ZIG", "zig", "zig"),
    ("ZIG_HOME", "zig", "zig"),
    ("PYTHONHOME", "python", "python"),
    ("VIRTUAL_ENV", "python", "python"),
    ("MAVEN_HOME", "maven", "mvn"),
    ("M2_HOME", "maven", "mvn"),
    ("GRADLE_HOME", "gradle", "gradle"),
    ("KOTLIN_HOME", "kotlin", "kotlinc"),
    ("SCALA_HOME", "scala", "scala"),
    ("GROOVY_HOME", "groovy", "groovy"),
];

pub(crate) fn detect_from_env(
    filter: Option<&BTreeMap<String, Vec<String>>>,
) -> Vec<SystemVersion> {
    let exts = executable_exts();
    let mut out = Vec::new();
    for (env, tool, cmd) in ENV_RUNTIME_HINTS {
        if filter.is_some_and(|f| !f.contains_key(*tool)) {
            continue;
        }
        let root = getenv(env).trim().to_owned();
        if root.is_empty() {
            continue;
        }
        let mut bases = vec![PathBuf::from(&root), Path::new(&root).join("bin")];
        if *tool == "python" {
            if let Some(p) = vsm_plugin::registry::get("python") {
                bases.extend(p.bin_paths(&root).into_iter().map(PathBuf::from));
            }
        }
        let found = bases.iter().find_map(|base| {
            exts.iter()
                .map(|ext| base.join(format!("{cmd}{ext}")))
                .find(|full| fs::metadata(full).is_ok_and(|info| !info.is_dir() && info.len() > 0))
        });
        let Some(found) = found else { continue };
        let found = found.to_string_lossy().into_owned();
        let command = file_name(&found);
        let mut sv = match probe_version(tool, &found) {
            Ok(v) => describe_runtime(tool, &command, &found, &v),
            Err(e) => {
                let mut sv = describe_runtime(tool, &command, &found, "");
                sv.version_error = e.to_string();
                sv
            }
        };
        sv.tool = (*tool).to_owned();
        out.push(sv);
    }
    out
}

/// Executable suffixes for this platform: PATHEXT on Windows, `""` elsewhere.
pub fn executable_exts() -> Vec<String> {
    if !cfg!(windows) {
        return vec![String::new()];
    }
    windows_executable_exts(&getenv("PATHEXT"))
}

pub fn windows_executable_exts(raw: &str) -> Vec<String> {
    let raw = if raw.is_empty() {
        ".COM;.EXE;.BAT;.CMD"
    } else {
        raw
    };
    let exts: Vec<String> = raw
        .split(';')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|e| {
            let e = if e.starts_with('.') {
                e.to_owned()
            } else {
                format!(".{e}")
            };
            e.to_lowercase()
        })
        .collect();
    if exts.is_empty() {
        vec![".exe".into()]
    } else {
        exts
    }
}

/// Resolves symlinks/junctions, falling back to the cleaned path.
pub fn real_path(p: &str) -> String {
    let path = Path::new(p);
    if fs::symlink_metadata(path).is_ok() && fs::metadata(path).is_ok() {
        if let Ok(real) = canonical_path(path) {
            return real.to_string_lossy().into_owned();
        }
    }
    clean_path(path).to_string_lossy().into_owned()
}

/// Normalizes a directory for prefix comparisons (case-insensitive on Windows).
pub fn norm_dir(p: &str) -> String {
    if p.is_empty() {
        return String::new();
    }
    let p = clean_path(Path::new(p)).to_string_lossy().into_owned();
    if cfg!(windows) {
        p.to_lowercase()
    } else {
        p
    }
}

pub(crate) fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(crate) fn file_exists(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| !m.is_dir())
}

/// Reads a runtime's version from metadata or by running its version flags.
pub fn probe_version(tool: &str, bin: &str) -> Result<String> {
    let result = probe_version_inner(tool, bin);
    let mut fields = vsm_logging::Fields::new();
    fields.insert("tool".into(), json!(tool));
    fields.insert("path".into(), json!(bin));
    fields.insert(
        "version".into(),
        json!(result.as_ref().map(String::as_str).unwrap_or("")),
    );
    let level = match &result {
        Ok(_) => "debug",
        Err(e) => {
            fields.insert("error".into(), json!(e.to_string()));
            "warn"
        }
    };
    vsm_logging::record(level, "detect", "version.probe", fields);
    result
}

fn probe_version_inner(tool: &str, bin: &str) -> Result<String> {
    if !vsm_plugin::sdk_metadata::metadata_kind(tool).is_empty() {
        return vsm_plugin::sdk_metadata::read_sdk_metadata(tool, bin).map(|(_, v)| v);
    }
    if tool == "go" {
        return probe_go_version(bin);
    }
    if tool == "maven" {
        if let Ok(version) = probe_maven_metadata(bin) {
            return Ok(version);
        }
    }
    if tool == "flutter" {
        static FLUTTER: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?$").unwrap());
        let real = real_path(bin);
        let root = Path::new(&real)
            .parent()
            .and_then(Path::parent)
            .unwrap_or(Path::new(""));
        let file = root.join("bin").join("cache").join("flutter.version.json");
        if let Ok(data) = vsm_config::workspace::read_bounded(&file, 64 << 10) {
            #[derive(Deserialize)]
            struct Info {
                #[serde(rename = "frameworkVersion", default)]
                version: String,
            }
            if let Ok(info) = serde_json::from_slice::<Info>(&data) {
                if FLUTTER.is_match(&info.version) {
                    return Ok(info.version);
                }
            }
        }
        return Err(anyhow!(
            "Flutter 缺少缓存版本元数据；请先在自己的终端完成 flutter --version 初始化后重新检测"
        ));
    }
    run_version_probe(tool, bin, None, "", true)
}

/// Always executes the supplied command. Activation checks must exercise the
/// shim/dispatcher chain instead of reading target metadata.
pub fn probe_version_command(
    tool: &str,
    bin: &str,
    env: Option<Vec<(String, String)>>,
    dir: &str,
) -> Result<String> {
    run_version_probe(tool, bin, env, dir, false)
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).to_owned()).collect()
}

fn without_keys(env: &[(String, String)], drop: impl Fn(&str) -> bool) -> Vec<(String, String)> {
    env.iter().filter(|(k, _)| !drop(k)).cloned().collect()
}

fn run_version_probe(
    tool: &str,
    bin: &str,
    env: Option<Vec<(String, String)>>,
    dir: &str,
    discovery: bool,
) -> Result<String> {
    if vsm_plugin::support::version_mode(tool) == "label" {
        return Err(anyhow!("{tool} 使用用户标注版本，不自动启动程序探测"));
    }
    let mut flags = match tool {
        "go" => strings(&["version"]),
        "maven" => strings(&["--version", "-version"]),
        "python" => strings(&["--version", "-V"]),
        // Lua interprets a bare "version" as a script filename.
        "lua" => strings(&["-v"]),
        "java" => strings(&["-version", "--version"]),
        // Never try the generic "version" argument: Redis treats it as a config file.
        "redis" => strings(&["--version", "-v"]),
        "postgres" | "mysql" | "mariadb" | "valkey" => strings(&["--version"]),
        _ => strings(&["--version", "version", "-version"]),
    };
    let (custom_flag, custom_pattern) = vsm_plugin::support::version_probe(tool);
    if !custom_flag.is_empty() {
        flags = vec![custom_flag];
    }
    match tool {
        "dotnet" => flags = strings(&["--list-sdks"]),
        "ballerina" | "hare" => flags = strings(&["version"]),
        "msvc" | "tcl" | "erlang" => flags = vec![String::new()],
        _ => {}
    }
    if tool == "j" && discovery {
        let base = Path::new(bin)
            .file_stem()
            .map(|s| s.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if base != "jamalgam" {
            let real = real_path(bin);
            let dir = Path::new(&real).parent().unwrap_or(Path::new(""));
            if !["j.dll", "libj.so", "libj.dylib"]
                .iter()
                .any(|lib| file_exists(&dir.join(lib)))
            {
                return Err(anyhow!(
                    "路径中缺少 J 引擎库；不会启动可能属于 JDK 的 jconsole"
                ));
            }
        }
    }
    let explicit_env = env.is_some();
    let base_env = env.unwrap_or_else(environ);
    let mut last_err: Option<String> = None;
    let mut redis_errors: Vec<String> = Vec::new();
    for flag in &flags {
        let probe_args: Vec<String> = match tool {
            "j" => strings(&["-jprofile"]),
            "rebol" => strings(&[
                "-w",
                "--do",
                "print rejoin [{Rebol } mold system/version] quit",
            ]),
            "godot" => strings(&["--headless", "--version"]),
            "msvc" | "tcl" => Vec::new(),
            "erlang" => strings(&[
                "-noshell",
                "-noinput",
                "-boot",
                "no_dot_erlang",
                "-eval",
                "io:format(\"~s~n\",[erlang:system_info(otp_release)]),halt().",
            ]),
            "mysql" | "mariadb" => vec!["--no-defaults".into(), flag.clone()],
            _ => vec![flag.clone()],
        };
        let batch_flag = match tool {
            "godot" => "--headless --version".to_owned(),
            "j" => "-jprofile".to_owned(),
            "rebol" => r#"-w --do "print rejoin [{Rebol } mold system/version] quit""#.to_owned(),
            _ => flag.clone(),
        };
        let mut cmd = version_probe_command(bin, &probe_args, &batch_flag)?;
        if !dir.is_empty() {
            cmd.current_dir(dir);
        }
        #[cfg(test)]
        if dir.is_empty() {
            if let Some(dir) = test_dir() {
                cmd.current_dir(dir);
            }
        }
        let mut child_env = base_env.clone();
        let mut stdin: Option<&str> = None;
        let mut _rebol_home = None;
        match tool {
            "j" => stdin = Some("9!:14''\n2!:55''\n"),
            "tcl" => stdin = Some("puts [info patchlevel]\nexit\n"),
            "rebol" => {
                // Older Windows builds mistake NUL stdin for a console.
                stdin = Some("");
                let private = tempfile::Builder::new()
                    .prefix("vsm-rebol-version-")
                    .tempdir()?;
                child_env = without_keys(&base_env, |k| k.eq_ignore_ascii_case("REBOL_HOME"));
                child_env.push((
                    "REBOL_HOME".into(),
                    private.path().to_string_lossy().into_owned(),
                ));
                _rebol_home = Some(private);
            }
            "eiffel" if discovery => {
                let root = vsm_plugin::sdk_metadata::sdk_install_root(tool, bin);
                if !root.is_empty() {
                    if let Some(p) = vsm_plugin::registry::get(tool) {
                        child_env = build_env(&p.bin_paths(&root), &p.exec_env(&root));
                    }
                }
            }
            "erlang" | "msvc" => {
                child_env = without_keys(&base_env, |k| {
                    matches!(
                        k.to_uppercase().as_str(),
                        "ERL_FLAGS" | "ERL_AFLAGS" | "ERL_ZFLAGS" | "ERL_LIBS" | "CL" | "_CL_"
                    )
                });
            }
            "dotnet" => {
                child_env = without_keys(&base_env, |k| {
                    k.to_uppercase().starts_with("DOTNET_ROOT")
                        || k.eq_ignore_ascii_case("DOTNET_MULTILEVEL_LOOKUP")
                });
                child_env.push(("DOTNET_MULTILEVEL_LOOKUP".into(), "0".into()));
            }
            "go" => child_env = go_probe_env(&base_env),
            "python" if !explicit_env => {
                let mut root = Path::new(bin)
                    .parent()
                    .unwrap_or(Path::new(""))
                    .to_path_buf();
                if root
                    .file_name()
                    .is_some_and(|b| b == "bin" || b.eq_ignore_ascii_case("Scripts"))
                {
                    root = root.parent().unwrap_or(Path::new("")).to_path_buf();
                }
                let root = root.to_string_lossy();
                if let Some(p) = vsm_plugin::registry::get("python") {
                    child_env = build_env(&p.bin_paths(&root), &p.exec_env(&root));
                }
                child_env.retain(|(k, _)| {
                    !k.eq_ignore_ascii_case("PYTHONHOME") && !k.eq_ignore_ascii_case("PYTHONPATH")
                });
            }
            _ => {}
        }
        cmd.env_clear().envs(child_env);
        vsm_mcpserver::configure_process(&mut cmd);
        let timeout = Duration::from_secs(if tool == "mysql" { 12 } else { 4 });
        let run = run_probe(cmd, stdin, timeout);
        let timed_out = run.timed_out;
        let err: Option<String> = if timed_out {
            Some("版本探测超时".into())
        } else {
            run.error.clone()
        };
        let exit_code = run.status.and_then(|s| s.code());
        let probe_text = normalize_probe_text(&run.output);
        if tool == "msvc" && !timed_out {
            static MSVC: LazyLock<Regex> = LazyLock::new(|| {
                Regex::new(r"(?im)Microsoft.*C/C\+\+.*Compiler Version\s+(\d+(?:\.\d+)+)").unwrap()
            });
            let banner_exit = err.is_none() || exit_code == Some(2);
            if let Some(m) = MSVC.captures(&probe_text) {
                if banner_exit {
                    return Ok(m[1].to_owned());
                }
            }
        }
        if tool == "delphi" && !timed_out && (err.is_none() || exit_code == Some(1)) {
            if let Ok(re) = Regex::new(&custom_pattern) {
                if let Some(m) = re.captures(&strip_ansi(&probe_text)) {
                    if m.len() == 2 {
                        return Ok(m[1].to_owned());
                    }
                }
            }
        }
        // Some Windows Redis probes print their version but never exit before the
        // deadline. Discovery accepts a complete banner; command checks stay strict.
        if discovery && tool == "redis" && timed_out {
            let version = complete_redis_version_banner(&probe_text);
            if !version.is_empty() {
                let mut fields = vsm_logging::Fields::new();
                fields.insert("path".into(), json!(bin));
                fields.insert("version".into(), json!(version));
                fields.insert("flag".into(), json!(flag));
                fields.insert(
                    "detail".into(),
                    json!("已读取完整版本；探测进程退出超时并已终止"),
                );
                vsm_logging::record("warn", "detect", "redis.exit_timeout", fields);
                return Ok(version);
            }
        }
        let mut message = probe_text.split_whitespace().collect::<Vec<_>>().join(" ");
        truncate_bytes(&mut message, 512);
        if let Some(err) = err {
            if tool == "node"
                && probe_text
                    .to_lowercase()
                    .contains("no active node.js version is configured")
            {
                last_err = Some(
                    "检测到 nvm 的 Node.js 入口，但当前没有激活版本；请先执行 nvm use <版本>"
                        .into(),
                );
                continue;
            }
            let text = format!("{flag}: {err}；{message}");
            if tool == "redis" {
                redis_errors.push(text.clone());
            }
            last_err = Some(text);
            continue;
        }
        let text = strip_ansi(&probe_text);
        if tool == "dotnet" {
            static SDK: LazyLock<Regex> =
                LazyLock::new(|| Regex::new(r"^(\d+\.\d+\.\d+)\s+\[").unwrap());
            let mut best = String::new();
            for line in text.split('\n') {
                if let Some(m) = SDK.captures(line.trim()) {
                    if best.is_empty() || compare_versions(&m[1], &best).is_gt() {
                        best = m[1].to_owned();
                    }
                }
            }
            if !best.is_empty() {
                return Ok(best);
            }
            last_err = Some("未找到 .NET SDK（只有运行时不能编译 C#/F#/VB.NET）".into());
            continue;
        }
        if !custom_pattern.is_empty() {
            match Regex::new(&custom_pattern) {
                Ok(re) => {
                    if let Some(m) = re.captures(&text) {
                        if let Some(v) = m.get(1) {
                            return Ok(v.as_str().to_owned());
                        }
                    }
                    last_err = Some(format!("未返回 {tool} 的版本横幅；{message}"));
                }
                Err(e) => last_err = Some(e.to_string()),
            }
            continue;
        }
        if tool == "erlang" {
            static OTP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(?:\.\d+)*$").unwrap());
            let value = text.trim();
            if OTP.is_match(value) {
                return Ok(value.to_owned());
            }
            continue;
        }
        if tool == "go" {
            match parse_go_version_output(&text) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    last_err = Some(e.to_string());
                    continue;
                }
            }
        }
        if tool == "java" {
            if let Some(m) = JAVA_VERSION_BANNER.captures(&text) {
                return Ok(java_release_identity(&m[1], &text));
            }
        }
        if let Some(pattern) = specific_probe_pattern(tool) {
            if let Some(m) = pattern.captures(&text) {
                return Ok(m[1].to_owned());
            }
            let text = format!("{flag} 未返回 {tool} 自身的版本信息；{message}");
            if tool == "redis" {
                redis_errors.push(text.clone());
            }
            last_err = Some(text);
            continue;
        }
        if let Some(m) = VERSION_RE.find(&text) {
            return Ok(m.as_str().to_owned());
        }
    }
    if !redis_errors.is_empty() {
        return Err(anyhow!(redis_errors.join("\n")));
    }
    Err(anyhow!(
        last_err.unwrap_or_else(|| "版本命令未返回可识别的版本号".into())
    ))
}

/// Maps legacy `1.8.0_<update>` banners to the identity the Java plugin gives
/// managed Java 8 installs (`8.0.<update>+<build>`), so `_<update>` is not
/// read as a prerelease. Other underscore updates become a dotted component.
fn java_release_identity(version: &str, banner: &str) -> String {
    static JAVA8_BUILD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\(build 1\.8\.0_(\d+)-b(\d+)\)").unwrap());
    let Some(update) = version.strip_prefix("1.8.0_").filter(|u| is_digits(u)) else {
        return version.replace('_', ".");
    };
    let update = update.trim_start_matches('0');
    let update = if update.is_empty() { "0" } else { update };
    let build = JAVA8_BUILD
        .captures_iter(banner)
        .find(|m| m[1].trim_start_matches('0') == update.trim_start_matches('0'))
        .and_then(|m| m[2].parse::<u32>().ok());
    match build {
        Some(build) => format!("8.0.{update}+{build}"),
        None => format!("8.0.{update}"),
    }
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

fn truncate_bytes(text: &mut String, limit: usize) {
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
}

static PROBE_ANSI_ESCAPE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;]*m").unwrap());

fn strip_ansi(text: &str) -> String {
    PROBE_ANSI_ESCAPE.replace_all(text, "").into_owned()
}

fn specific_probe_pattern(tool: &str) -> Option<&'static Regex> {
    static MAVEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^Apache Maven\s+(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.-]+)?)").unwrap()
    });
    static PYTHON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^Python\s+(\d+\.\d+(?:\.\d+)?(?:(?:a|b|rc)\d+)?)").unwrap()
    });
    static LUA: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?m)^(?:Lua|LuaJIT)[ \t]+(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.-]+)?)(?:[ \t\r\n]|$)",
        )
        .unwrap()
    });
    static REDIS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^Redis server\s+v=(\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.-]+)?)(?:\s|$)")
            .unwrap()
    });
    match tool {
        "maven" => Some(&MAVEN),
        "python" => Some(&PYTHON),
        "lua" => Some(&LUA),
        "redis" => Some(&REDIS),
        _ => None,
    }
}

/// Timeout recovery requires a complete Redis server banner ending in a line break.
pub(crate) fn complete_redis_version_banner(output: &str) -> String {
    static BANNER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^Redis server[ \t]+v=(\d+(?:\.\d+)+(?:[-+][0-9A-Za-z.-]+)?)[ \t]+sha=\S+[ \t]+malloc=\S+[ \t]+bits=(?:32|64)(?:[ \t]+build=\S+)?[ \t]*\r?\n").unwrap()
    });
    BANNER
        .captures(&strip_ansi(output))
        .map(|m| m[1].to_owned())
        .unwrap_or_default()
}

const PROBE_OUTPUT_LIMIT: usize = 64 << 10;

struct ProbeRun {
    output: Vec<u8>,
    status: Option<ExitStatus>,
    error: Option<String>,
    timed_out: bool,
}

fn exit_error(status: &ExitStatus) -> Option<String> {
    if status.success() {
        return None;
    }
    Some(match status.code() {
        Some(code) => format!("exit status {code}"),
        None => status.to_string(),
    })
}

/// Runs a probe with combined, bounded stdout/stderr and a hard deadline.
fn run_probe(mut cmd: Command, stdin: Option<&str>, timeout: Duration) -> ProbeRun {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            return ProbeRun {
                output: Vec::new(),
                status: None,
                error: Some(e.to_string()),
                timed_out: false,
            }
        }
    };
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        let text = text.to_owned();
        std::thread::spawn(move || {
            let _ = pipe.write_all(text.as_bytes());
        });
    }
    let output = Arc::new(Mutex::new(Vec::new()));
    let (done, finished) = mpsc::channel();
    let mut readers = 0;
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ];
    for mut stream in streams.into_iter().flatten() {
        readers += 1;
        let output = Arc::clone(&output);
        let done = done.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let mut out = output.lock().unwrap();
                let remaining = PROBE_OUTPUT_LIMIT.saturating_sub(out.len());
                out.extend_from_slice(&buf[..n.min(remaining)]);
            }
            let _ = done.send(());
        });
    }
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() >= deadline => {
                timed_out = true;
                if vsm_mcpserver::cancel_process(&child).is_err() {
                    let _ = child.kill();
                }
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break None,
        }
    };
    let wait_until = Instant::now() + Duration::from_millis(250);
    for _ in 0..readers {
        let left = wait_until.saturating_duration_since(Instant::now());
        if finished.recv_timeout(left).is_err() {
            break;
        }
    }
    let output = output.lock().unwrap().clone();
    let error = status.as_ref().and_then(exit_error);
    ProbeRun {
        output,
        status,
        error,
        timed_out,
    }
}

/// Runs a probe without stdin: combined output, exit error and whether it timed out.
pub(crate) fn run_probe_output(cmd: Command, timeout: Duration) -> (Vec<u8>, Option<String>, bool) {
    let run = run_probe(cmd, None, timeout);
    (run.output, run.error, run.timed_out)
}

/// Decodes Windows tools that write UTF-16 directly to a redirected pipe.
pub(crate) fn normalize_probe_text(raw: &[u8]) -> String {
    let decode = |data: &[u8], big: bool| {
        let units: Vec<u16> = (0..data.len() / 2)
            .map(|i| {
                let pair = [data[2 * i], data[2 * i + 1]];
                if big {
                    u16::from_be_bytes(pair)
                } else {
                    u16::from_le_bytes(pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    if raw.len() >= 2 && (raw[..2] == [0xff, 0xfe] || raw[..2] == [0xfe, 0xff]) {
        return decode(&raw[2..], raw[0] == 0xfe);
    }
    if raw.len() >= 4 && raw.len() & 1 == 0 {
        let (mut odd_zero, mut even_zero) = (0, 0);
        for (i, value) in raw.iter().enumerate() {
            if *value == 0 {
                if i % 2 == 0 {
                    even_zero += 1;
                } else {
                    odd_zero += 1;
                }
            }
        }
        if odd_zero >= raw.len() / 4 || even_zero >= raw.len() / 4 {
            return decode(raw, even_zero > odd_zero);
        }
    }
    String::from_utf8_lossy(raw).replace('\0', "")
}

/// Copies the current environment, prepends `path_dirs` to PATH and overlays `extra`.
pub(crate) fn build_env(
    path_dirs: &[String],
    extra: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut extra = extra.clone();
    if extra.contains_key("GOROOT") {
        extra.insert("GOTOOLCHAIN".into(), "local".into());
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let prefix = path_dirs.join(sep);
    let same = |a: &str, b: &str| a == b || cfg!(windows) && a.eq_ignore_ascii_case(b);
    let mut env = Vec::new();
    let mut path_set = false;
    for (k, v) in environ() {
        if k.eq_ignore_ascii_case("PATH") {
            env.push((k, format!("{prefix}{sep}{v}")));
            path_set = true;
        } else if !extra.keys().any(|key| same(&k, key)) {
            env.push((k, v));
        }
    }
    if !path_set {
        env.push(("PATH".into(), prefix));
    }
    env.extend(extra.into_iter().filter(|(_, v)| !v.is_empty()));
    env
}

/// Language-related environment variables that are currently set.
pub fn detect_env_vars() -> BTreeMap<String, String> {
    [
        "GOROOT",
        "GOPATH",
        "JAVA_HOME",
        "JDK_HOME",
        "PYTHONHOME",
        "NODE_HOME",
        "DENO_INSTALL",
        "BUN_INSTALL",
        "ZIG",
        "ZIG_HOME",
        "MAVEN_HOME",
        "M2_HOME",
        "GRADLE_HOME",
        "KOTLIN_HOME",
        "SCALA_HOME",
        "GROOVY_HOME",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "PYENV_ROOT",
        "DOTNET_ROOT",
    ]
    .into_iter()
    .filter_map(|k| {
        let v = getenv(k);
        (!v.is_empty()).then(|| (k.to_owned(), v))
    })
    .collect()
}

#[cfg(test)]
thread_local! {
    static TEST_ENV: std::cell::RefCell<BTreeMap<String, Option<String>>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
}

#[cfg(test)]
thread_local! {
    static TEST_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// Working directory for probes started on the current test thread.
#[cfg(test)]
pub(crate) fn test_dir() -> Option<PathBuf> {
    TEST_DIR.with_borrow(Clone::clone)
}

#[cfg(test)]
pub(crate) fn set_test_dir(dir: Option<PathBuf>) {
    TEST_DIR.with_borrow_mut(|d| *d = dir);
}

/// Overrides an environment variable for detection on the current test thread only.
#[cfg(test)]
pub(crate) fn set_test_env(key: &str, value: Option<&str>) {
    TEST_ENV.with_borrow_mut(|env| env.insert(key.into(), value.map(str::to_owned)));
}

#[cfg(test)]
pub(crate) fn clear_test_env() {
    TEST_ENV.with_borrow_mut(BTreeMap::clear);
    set_test_dir(None);
}

#[cfg(test)]
fn same_key(a: &str, b: &str) -> bool {
    a == b || cfg!(windows) && a.eq_ignore_ascii_case(b)
}

/// The value of an environment variable as detection sees it ("" when unset).
pub(crate) fn getenv(key: &str) -> String {
    #[cfg(test)]
    if let Some(value) = TEST_ENV.with_borrow(|env| {
        env.iter()
            .find(|(k, _)| same_key(k, key))
            .map(|(_, v)| v.clone())
    }) {
        return value.unwrap_or_default();
    }
    std::env::var(key).unwrap_or_default()
}

/// The process environment as detection sees it.
pub(crate) fn environ() -> Vec<(String, String)> {
    #[allow(unused_mut)]
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    #[cfg(test)]
    TEST_ENV.with_borrow(|overrides| {
        for (key, value) in overrides {
            env.retain(|(k, _)| !same_key(k, key));
            if let Some(value) = value {
                env.push((key.clone(), value.clone()));
            }
        }
    });
    env
}

pub(crate) fn home_dir() -> String {
    getenv(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
}

#[cfg(test)]
#[path = "detect_tests.rs"]
pub(crate) mod tests;

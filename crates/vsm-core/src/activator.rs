//! Port of `internal/core/activator.go` (piece 7). `Activator` is a cross-crate contract.

use crate::{paths::Paths, registry::Registry, resolver::Resolver};

#[derive(Debug, Clone, Default)]
pub struct Activator {
    pub paths: Paths,
    pub resolver: Resolver,
    pub registry: Registry,
    /// Absolute path of the vsm CLI used by shims; empty falls back to `vsm` on PATH.
    pub vsm_exe: String,
    /// Connects one GUI/CLI action to its core diagnostic steps.
    pub trace_id: String,
}

use std::{
    collections::{BTreeMap, HashMap},
    env,
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{bail, Context, Result};
use serde_json::json;
use vsm_config::{root_write::write_root_atomic, workspace::read_bounded};
use vsm_plugin::{
    registry::{detect_commands, get, is_service_tool, shim_commands},
    Plugin,
};

use crate::{
    env_state::{quote_cmd, quote_posix},
    environment::external_python_venv,
    install_root::find_executable,
    safety::{absolute_path, open_root, same_dir, validate_component, validate_install},
};

#[derive(Debug, thiserror::Error)]
#[error("exit status {code}")]
pub struct ExitCodeError {
    pub code: i32,
}

impl ExitCodeError {
    pub fn exit_code(&self) -> i32 {
        self.code
    }
}

impl Activator {
    pub fn which(&self, tool: &str, start_dir: impl AsRef<Path>) -> Result<PathBuf> {
        let plugin = get(tool).with_context(|| format!("不支持的工具: {tool}"))?;
        let commands = detect_commands();
        let names = commands.get(tool).map(Vec::as_slice).unwrap_or_default();
        let find = |root: &str| {
            let bins = plugin.bin_paths(root);
            names.iter().find_map(|name| find_executable(&bins, name))
        };
        if tool == "python" && !matches!(self.paths.project_mode.as_str(), "local" | "docker") {
            if let Some(exe) = external_python_venv()?.and_then(|venv| find(&venv)) {
                return Ok(exe);
            }
        }
        let res = self.resolver.resolve(tool, start_dir);
        if !res.error.is_empty() {
            bail!("{}", res.error);
        }
        if res.version.is_empty() {
            return Err(self.unavailable_version(tool, &res).into());
        }
        validate_install(tool, &res.version)?;
        find(&self.paths.install_dir(tool, &res.version).to_string_lossy())
            .with_context(|| format!("在 {tool} {} 中找不到 {tool} 可执行文件", res.version))
    }

    pub fn run(
        &self,
        tool: &str,
        start_dir: impl AsRef<Path>,
        cmd_name: &str,
        args: &[String],
    ) -> Result<()> {
        let start_dir = start_dir.as_ref();
        if matches!(self.paths.project_mode.as_str(), "local" | "docker") {
            bail!("隔离项目请使用 vsm run 执行命令");
        }
        let plugin = get(tool).with_context(|| format!("不支持的工具: {tool}"))?;
        let venv = if tool == "python" {
            external_python_venv()?
        } else {
            None
        };
        let (version, source, install) = if let Some(venv) = venv {
            ("venv".into(), "VIRTUAL_ENV".into(), venv)
        } else {
            let res = self.resolver.resolve(tool, start_dir);
            if !res.error.is_empty() {
                bail!("{}", res.error);
            }
            if res.version.is_empty() {
                bail!(
                    "{tool} 未找到可用版本（要求 {:?}），请先 vsm install / vsm use",
                    res.spec
                );
            }
            validate_install(tool, &res.version)?;
            let install = self
                .paths
                .install_dir(tool, &res.version)
                .to_string_lossy()
                .into_owned();
            (res.version, res.source, install)
        };
        let bins = plugin.bin_paths(&install);
        let python_name = python_command_name(cmd_name);
        let is_pip = tool == "python" && matches!(python_name.as_str(), "pip" | "pip3");
        let name =
            if is_pip || tool == "python" && matches!(python_name.as_str(), "python" | "python3") {
                "python"
            } else {
                cmd_name
            };
        let exe = find_executable(&bins, name)
            .or_else(|| {
                (name == tool)
                    .then(|| {
                        detect_commands()
                            .get(tool)?
                            .iter()
                            .find_map(|alias| find_executable(&bins, alias))
                    })
                    .flatten()
            })
            .with_context(|| format!("在 {tool} {version} 中找不到可执行文件 {name:?}"))?;
        let (dirs, vars) = self.runtime_environment(tool, start_dir, &install, &*plugin, &bins)?;
        let mut command = Command::new(&exe);
        if is_pip {
            command.args(["-m", "pip"]);
        }
        command.args(args).env_clear().envs(build_env(&dirs, &vars));
        let mut fields = self.activation_fields();
        if self.trace_id.is_empty() {
            let op = env::var("VSM_ACTIVATION_OPERATION")
                .ok()
                .filter(|id| !id.is_empty())
                .unwrap_or_else(vsm_logging::new_operation_id);
            fields.insert("operation_id".into(), json!(op));
        }
        let scope = if env::var("_VSM_CMD_SCOPE").as_deref() == Ok("controlled-cmd") {
            "controlled-cmd"
        } else {
            "runtime-process"
        };
        for (key, val) in [
            ("scope", json!(scope)),
            ("tool", json!(tool)),
            ("selected_version", json!(version)),
            ("source", json!(source)),
            ("selected_executable", json!(exe)),
            ("directory", json!(start_dir)),
        ] {
            fields.insert(key.into(), val);
        }
        if tool == "python" {
            fields.insert(
                "virtual_env".into(),
                json!(vars.get("VIRTUAL_ENV").map_or("", String::as_str)),
            );
            fields.insert("pip_module_dispatch".into(), json!(is_pip));
        }
        let finish = vsm_logging::start("activation", "runtime.dispatch", fields);
        let result = command
            .status()
            .map_err(anyhow::Error::from)
            .and_then(|status| {
                if status.success() {
                    Ok(())
                } else {
                    Err(ExitCodeError {
                        code: status.code().unwrap_or(-1),
                    }
                    .into())
                }
            });
        finish(result.as_ref().err());
        result
    }

    pub(crate) fn runtime_environment(
        &self,
        tool: &str,
        start_dir: &Path,
        install_dir: &str,
        plugin: &dyn Plugin,
        bins: &[String],
    ) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        let mut dirs = bins.to_vec();
        let mut vars = plugin.exec_env(install_dir);
        if tool == "maven" {
            let java = get("java").context("Maven 需要 Java，但 VSM 未加载 Java 工具定义")?;
            let resolved = self.resolver.resolve("java", start_dir);
            if !resolved.error.is_empty() {
                bail!("Maven 依赖的 Java 版本解析失败: {}", resolved.error);
            }
            if !resolved.version.is_empty() {
                validate_install("java", &resolved.version)?;
                let dir = self.paths.install_dir("java", &resolved.version);
                let dir = dir.to_string_lossy();
                dirs.splice(0..0, java.bin_paths(&dir));
                vars.extend(java.exec_env(&dir));
            }
        }
        Ok((dirs, vars))
    }

    pub fn generate_shims(&self) -> Result<()> {
        if self.paths.root.as_os_str().is_empty() {
            bail!("生成 shim 需要明确的 VSM 数据目录");
        }
        let mut a = self.clone();
        a.paths.root = absolute_path(&self.paths.root)?;
        fs::create_dir_all(a.paths.shims())?;
        if !a.vsm_exe.is_empty() {
            a.generate_cli_shim()?;
        }
        let mut owners = HashMap::new();
        for tool in a.registry.tools()? {
            if is_service_tool(&tool) {
                let commands = detect_commands();
                for name in std::iter::once(&tool).chain(commands.get(&tool).into_iter().flatten())
                {
                    a.remove_shim_if(name, |text| {
                        (text.starts_with("@echo off") || text.starts_with("#!/bin/sh"))
                            && text.contains(&format!(" exec {tool} "))
                    })?;
                }
                continue;
            }
            if get(&tool).is_none() {
                continue;
            }
            let commands = shim_commands(&tool);
            if a.registry.installed(&tool)?.is_empty() {
                for alias in commands.iter().filter(|name| *name != &tool) {
                    a.remove_shim_if(alias, |text| text.contains(&format!(" exec {tool} -- ")))?;
                }
                remove_if_present(a.paths.shims().join(shim_name(&tool)))?;
                continue;
            }
            a.write_shim(&tool, "")?;
            for alias in commands {
                let key = if cfg!(windows) {
                    alias.to_ascii_lowercase()
                } else {
                    alias.clone()
                };
                if let Some(owner) = owners
                    .insert(key, tool.clone())
                    .filter(|owner| owner != &tool)
                {
                    bail!("command {alias} belongs to both {owner} and {tool}");
                }
                if alias != tool {
                    if get(&alias).is_some() {
                        bail!("command alias {alias} conflicts with another registered tool");
                    }
                    a.write_shim(&tool, &alias)?;
                }
            }
        }
        Ok(())
    }

    pub fn generate_cli_shim(&self) -> Result<()> {
        if self.paths.root.as_os_str().is_empty() || self.vsm_exe.is_empty() {
            bail!("生成 vsm 命令入口需要明确的数据目录和 CLI 路径");
        }
        let mut a = self.clone();
        a.paths.root = absolute_path(&self.paths.root)?;
        if Path::new(&a.vsm_exe)
            .parent()
            .is_some_and(|dir| same_dir(dir, a.paths.shims()))
        {
            bail!("CLI 不能位于 shims 目录，否则会递归调用自身");
        }
        fs::create_dir_all(a.paths.shims())?;
        let preamble = a.shim_preamble();
        let body = if cfg!(windows) {
            format!("{preamble}\"{}\" %*\r\n", quote_cmd(&a.vsm_exe))
        } else {
            format!("{preamble}exec {} \"$@\"\n", quote_posix(&a.vsm_exe))
        };
        a.save_shim(&shim_name("vsm"), &body)
    }

    fn write_shim(&self, tool: &str, alias: &str) -> Result<()> {
        validate_component(tool)?;
        if !alias.is_empty() {
            validate_component(alias)?;
        }
        let (name, script) = self.shim_script(tool, alias);
        self.save_shim(&name, &script)
    }

    pub(crate) fn shim_script(&self, tool: &str, alias: &str) -> (String, String) {
        self.render_shim(tool, alias, false)
    }

    pub(crate) fn legacy_primary_shim(&self, tool: &str) -> String {
        self.render_shim(tool, "", true).1
    }

    fn render_shim(&self, tool: &str, alias: &str, legacy_primary: bool) -> (String, String) {
        let name = shim_name(if alias.is_empty() { tool } else { alias });
        let vsm = if self.vsm_exe.is_empty() {
            "vsm"
        } else {
            &self.vsm_exe
        };
        let preamble = self.shim_preamble();
        let command = if alias.is_empty() { tool } else { alias };
        let script = if cfg!(windows) {
            let dispatch = if legacy_primary {
                String::new()
            } else {
                format!(" -- {command}")
            };
            format!(
                "{preamble}\"{}\" exec {tool}{dispatch} %*\r\n",
                quote_cmd(vsm)
            )
        } else {
            let dispatch = if legacy_primary {
                String::new()
            } else {
                format!(" -- {}", quote_posix(command))
            };
            format!(
                "{preamble}exec {} exec {tool}{dispatch} \"$@\"\n",
                quote_posix(vsm)
            )
        };
        (name, script)
    }

    fn shim_preamble(&self) -> String {
        let root = self.paths.root.to_string_lossy();
        if cfg!(windows) {
            format!(
                "@echo off\r\nsetlocal DisableDelayedExpansion\r\nset \"VSM_HOME={}\"\r\n",
                quote_cmd(&root)
            )
        } else {
            format!("#!/bin/sh\nexport VSM_HOME={}\n", quote_posix(&root))
        }
    }

    fn save_shim(&self, name: &str, content: &str) -> Result<()> {
        write_root_atomic(
            &open_root(self.paths.shims())?,
            name,
            content.as_bytes(),
            0o755,
        )
    }

    fn remove_shim_if(&self, name: &str, owns: impl FnOnce(&str) -> bool) -> Result<()> {
        let path = self.paths.shims().join(shim_name(name));
        match read_bounded(&path, 64 << 10) {
            Ok(data) if owns(&String::from_utf8_lossy(&data)) => remove_if_present(path),
            Ok(_) => Ok(()),
            Err(e) if not_found(&e) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

pub(crate) fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn python_command_name(name: &str) -> String {
    if cfg!(windows) {
        let name = name.to_ascii_lowercase();
        if let Some((stem, ext)) = name.rsplit_once('.') {
            if matches!(ext, "exe" | "cmd" | "bat" | "com") {
                return stem.into();
            }
        }
        name
    } else {
        name.into()
    }
}

fn remove_if_present(path: PathBuf) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => Ok(result?),
    }
}

fn shim_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.cmd")
    } else {
        name.into()
    }
}

pub(crate) fn executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    true
}

pub(crate) fn path_dirs() -> Vec<String> {
    env::var_os("PATH")
        .map(|path| {
            env::split_paths(&path)
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn build_env(
    dirs: &[String],
    extra: &BTreeMap<String, String>,
) -> BTreeMap<OsString, OsString> {
    let sep = if cfg!(windows) { ";" } else { ":" };
    let mut prefix = OsString::from(dirs.join(sep));
    let mut values = BTreeMap::new();
    for (key, val) in env::vars_os() {
        let key_text = key.to_string_lossy();
        if key_text.eq_ignore_ascii_case("PATH") {
            prefix.push(sep);
            prefix.push(val);
        } else if !extra
            .keys()
            .any(|k| *k == key_text || cfg!(windows) && k.eq_ignore_ascii_case(&key_text))
        {
            values.insert(key, val);
        }
    }
    values.insert("PATH".into(), prefix);
    values.extend(extra.iter().map(|(k, v)| (k.into(), v.into())));
    if extra.contains_key("GOROOT") {
        values.insert("GOTOOLCHAIN".into(), "local".into());
    }
    values
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use vsm_config::toolversions::set_in;

    pub(crate) fn fixture(root: &Path) -> Activator {
        let paths = Paths {
            root: root.to_path_buf(),
            ..Paths::default()
        };
        paths.ensure_dirs().unwrap();
        let registry = Registry {
            paths: paths.clone(),
        };
        let resolver = Resolver {
            paths: paths.clone(),
            registry: registry.clone(),
            ..Resolver::default()
        };
        let vsm_exe = root
            .join("new cli")
            .join(if cfg!(windows) { "vsm.exe" } else { "vsm" })
            .to_string_lossy()
            .into_owned();
        for version in ["17.0.12", "21.0.1"] {
            let java = paths
                .install_dir("java", version)
                .join("bin")
                .join(if cfg!(windows) { "java.exe" } else { "java" });
            write_executable(&java, "fixture");
        }
        Activator {
            paths,
            registry,
            resolver,
            vsm_exe,
            trace_id: String::new(),
        }
    }

    pub(crate) fn write_executable(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn maven_runtime_environment_uses_selected_java() {
        let home = tempfile::tempdir().unwrap();
        let a = fixture(home.path());
        let project = tempfile::tempdir().unwrap();
        set_in(a.paths.global_tool_versions(), "java", "17.0.12").unwrap();
        let maven = get("maven").unwrap();
        let maven_dir = a.paths.install_dir("maven", "3.9.9");
        let maven_bin = maven_dir.join("bin");
        let command = maven_bin.join(if cfg!(windows) { "mvn.cmd" } else { "mvn" });
        write_executable(&command, "fixture");
        let install = maven_dir.to_string_lossy();
        let (dirs, vars) = a
            .runtime_environment(
                "maven",
                project.path(),
                &install,
                &*maven,
                &maven.bin_paths(&install),
            )
            .unwrap();
        let java = a.paths.install_dir("java", "17.0.12");
        assert_eq!(vars["JAVA_HOME"], java.to_string_lossy());
        assert!(same_dir(&dirs[0], java.join("bin")));
        assert!(same_dir(dirs.last().unwrap(), maven_bin));
    }

    #[test]
    fn shims_use_their_owning_home_in_an_existing_terminal() {
        let home = tempfile::tempdir().unwrap();
        let (root, other) = (
            home.path().join("owner's tools & home"),
            home.path().join("other"),
        );
        let mut a = fixture(&root);
        let cli = if cfg!(windows) {
            home.path().join("download !cache!/cli.cmd")
        } else {
            home.path().join("download 'xyz'/cli")
        };
        let body = if cfg!(windows) {
            "@echo off\r\nif \"%5\"==\"exit42\" exit /b 42\r\nset VSM_HOME\r\necho ARGS=%*\r\n"
        } else {
            "#!/bin/sh\nif [ \"$5\" = exit42 ]; then exit 42; fi\nprintf 'VSM_HOME=%s\\nARGS=%s\\n' \"$VSM_HOME\" \"$*\"\n"
        };
        write_executable(&cli, body);
        a.vsm_exe = cli.to_string_lossy().into_owned();
        a.generate_shims().unwrap();
        let paths = env::join_paths([a.paths.shims()]).unwrap();
        let modes: &[&str] = if cfg!(windows) {
            &["OFF", "ON"]
        } else {
            &["POSIX"]
        };
        for mode in modes {
            #[cfg(windows)]
            let mut cmd = {
                let mut cmd = Command::new(crate::cmd_profile::windows_cmd_path());
                let test = home.path().join("run.cmd");
                fs::write(&test, "@echo off\r\ncall java -version\r\ncall vsm which java\r\ncall java exit42\r\necho FAILURE_CODE=%errorlevel%\r\necho ORIGINAL_HOME=%VSM_HOME%\r\n").unwrap();
                cmd.args(["/D", &format!("/V:{mode}"), "/C"]).arg(test);
                cmd.env("PATHEXT", ".EXE;.CMD");
                cmd
            };
            #[cfg(not(windows))]
            let mut cmd = {
                let mut cmd = Command::new("/bin/sh");
                cmd.args(["-c", "java -version\nvsm which java\njava exit42\nprintf 'FAILURE_CODE=%s\\nORIGINAL_HOME=%s\\n' \"$?\" \"$VSM_HOME\""]);
                cmd
            };
            let got = cmd
                .env("PATH", &paths)
                .env("VSM_HOME", &other)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&got.stdout);
            assert!(got.status.success(), "{mode}: {got:?}");
            for expected in [
                format!("VSM_HOME={}", root.display()),
                "ARGS=exec java -- java -version".into(),
                "ARGS=which java".into(),
                "FAILURE_CODE=42".into(),
                format!("ORIGINAL_HOME={}", other.display()),
            ] {
                assert!(
                    stdout.lines().any(|line| line == expected),
                    "{mode}: missing {expected:?} in {stdout}"
                );
            }
        }
    }
}

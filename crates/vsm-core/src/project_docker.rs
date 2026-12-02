//! Port of `internal/core/project_docker.go` (piece 8).

use anyhow::{bail, Context, Result};
use regex::Regex;
use std::{
    collections::BTreeMap,
    env,
    path::Path,
    process::{Command, Stdio},
    sync::LazyLock,
    time::Duration,
};
use vsm_config::workspace::valid_user_env;
use vsm_mcpserver::server::CancellationToken;
use vsm_plugin::{mirror::npm_registry, registry::detect_commands, support::version_mode};

use crate::{
    constraints::version_matches,
    lockfile::project_requirements_bounded,
    project::project_boundary,
    project_command::{append_bounded, capture, look_path, run_status, success},
    safety::{canonical_path, open_root, relative_within, validate_component},
    Project,
};

const CACHE_DIRS: [&str; 6] = ["home", "go", "go-build", "go-mod", "npm", "pip"];

impl Project {
    pub fn docker_args(
        &self,
        dir: impl AsRef<Path>,
        image: &str,
        command: &str,
        args: &[String],
    ) -> Result<Vec<String>> {
        self.docker_args_environment(dir.as_ref(), image, command, args, &BTreeMap::new())
    }

    fn docker_args_environment(
        &self,
        dir: &Path,
        image: &str,
        command: &str,
        args: &[String],
        vars: &BTreeMap<String, String>,
    ) -> Result<Vec<String>> {
        self.validate()?;
        validate_component(command)?;
        if image.is_empty() || image.starts_with('-') || image.contains(char::is_whitespace) {
            bail!("invalid Docker image ID");
        }
        let root = canonical_path(&self.root)?;
        let dir = canonical_path(dir)?;
        let relative = relative_within(&root, &dir)
            .context("Docker working directory must be in the project")?;
        let relative = if relative.as_os_str().is_empty() {
            ".".into()
        } else {
            relative
                .components()
                .map(|part| part.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/")
        };
        let source = format!("src={}", self.root);
        let source = if source.contains([',', '"', '\r', '\n']) {
            format!("\"{}\"", source.replace('"', "\"\""))
        } else {
            source
        };
        #[cfg(unix)]
        let user = format!(
            "{}:{}",
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw()
        );
        #[cfg(not(unix))]
        let user = "1000:1000".to_owned();
        let mut flags: Vec<String> = [
            "run",
            "--rm",
            "--init",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=256",
            "--read-only",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev",
            "--user",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        flags.extend([
            user,
            "--mount".into(),
            format!("type=bind,{source},dst=/workspace"),
            "--workdir".into(),
            format!("/workspace/{relative}"),
        ]);
        if let Ok(request) = env::var("VSM_MCP_REQUEST_ID") {
            if !request.is_empty() {
                flags.extend([
                    "--label".into(),
                    format!("io.github.hquip.vsm.mcp={request}"),
                ]);
            }
        }
        for pair in [
            "GOTOOLCHAIN=local",
            "PYTHONNOUSERSITE=1",
            "HOME=/workspace/.vsm/docker-cache/home",
            "GOPATH=/workspace/.vsm/docker-cache/go",
            "GOCACHE=/workspace/.vsm/docker-cache/go-build",
            "GOMODCACHE=/workspace/.vsm/docker-cache/go-mod",
            "npm_config_cache=/workspace/.vsm/docker-cache/npm",
            "PIP_CACHE_DIR=/workspace/.vsm/docker-cache/pip",
        ] {
            flags.extend(["--env".into(), pair.into()]);
        }
        let registry = npm_registry();
        if !registry.is_empty() {
            flags.extend(["--env".into(), format!("npm_config_registry={registry}")]);
        }
        for (key, value) in vars {
            if !valid_user_env(key, value) {
                bail!("unsafe Docker project variable {key}");
            }
            flags.extend(["--env".into(), format!("{key}={value}")]);
        }
        flags.extend([image.into(), command.into()]);
        flags.extend_from_slice(args);
        Ok(flags)
    }

    pub fn run_docker(&self, dir: impl AsRef<Path>, command: &str, args: &[String]) -> Result<()> {
        let mut cmd = self.docker_command(
            dir.as_ref(),
            command,
            args,
            &BTreeMap::new(),
            project_boundary().as_deref(),
            None,
        )?;
        success(cmd.status()?)
    }

    pub(crate) fn docker_command(
        &self,
        dir: &Path,
        command: &str,
        args: &[String],
        vars: &BTreeMap<String, String>,
        boundary: Option<&Path>,
        token: Option<&CancellationToken>,
    ) -> Result<Command> {
        self.validate_state_root()?;
        self.validate()?;
        validate_component(command)?;
        let requirements = project_requirements_bounded(dir, boundary)?;
        for tool in requirements.keys() {
            if version_mode(tool) != "probe" {
                bail!("{tool} 使用本机元数据或用户标注版本，不能通过 Docker 的自动版本检查；请使用 versions 模式纳管完整本机安装");
            }
        }
        let docker = look_path("docker")
            .context("Docker 模式需要安装并启动 Docker Desktop / Docker Engine")?;
        let root = open_root(&self.root)?;
        for name in CACHE_DIRS {
            root.create_dir_all(Path::new(".vsm/docker-cache").join(name))?;
        }
        let inspect = || -> Result<String> {
            let mut data = Vec::new();
            let mut cmd = Command::new(&docker);
            cmd.args(["image", "inspect", "--format", "{{.Id}}", &self.image]);
            success(capture(&mut cmd, token, None, false, |chunk| {
                append_bounded(&mut data, chunk, 1024);
            })?)?;
            Ok(String::from_utf8_lossy(&data).trim().into())
        };
        let image = match inspect() {
            Ok(image) => image,
            Err(_) => {
                let mut pull = Command::new(&docker);
                pull.args(["pull", &self.image])
                    .stdin(Stdio::null())
                    .stdout(Stdio::from(std::io::stderr()));
                let status = run_status(&mut pull, token, Some(Duration::from_secs(300)));
                status
                    .and_then(success)
                    .context("Docker 镜像不可用（确认 Docker 已启动）")?;
                inspect()?
            }
        };
        static IMAGE_ID: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^sha256:[a-f0-9]{64}$").unwrap());
        if !IMAGE_ID.is_match(&image) {
            bail!("Docker did not return a content-addressed image ID");
        }
        let commands = detect_commands();
        let mut selected = command;
        static VERSION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"[0-9]+(\.[0-9]+)+").unwrap());
        for (tool, spec) in &requirements {
            let mut found = false;
            for name in commands.get(tool).into_iter().flatten() {
                let version_flag = match tool.as_str() {
                    "go" | "zig" => "version",
                    "java" => "-version",
                    _ => "--version",
                };
                let flags = self.docker_args(dir, &image, name, &[version_flag.into()])?;
                let mut probe = Command::new(&docker);
                probe.args(flags);
                let mut data = Vec::new();
                let status = capture(
                    &mut probe,
                    token,
                    Some(Duration::from_secs(20)),
                    true,
                    |chunk| {
                        append_bounded(&mut data, chunk, 64 << 10);
                    },
                );
                if token.is_some_and(CancellationToken::is_cancelled) {
                    bail!("context canceled");
                }
                if !status.is_ok_and(|status| status.success()) {
                    continue;
                }
                let data = String::from_utf8_lossy(&data);
                let Some(version) = VERSION.find(&data).map(|m| m.as_str()) else {
                    continue;
                };
                if !version_matches(spec, version) {
                    bail!("Docker 镜像中的 {tool} {version} 不满足项目要求 {spec}，请选择匹配镜像");
                }
                found = true;
                if command == tool {
                    selected = name;
                }
                break;
            }
            if !found {
                bail!("Docker 镜像缺少项目要求的 {tool} {spec}，请在自定义镜像中安装");
            }
        }
        let mut cmd = Command::new(docker);
        cmd.args(self.docker_args_environment(dir, &image, selected, args, vars)?);
        Ok(cmd)
    }
}

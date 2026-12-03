//! Port of `internal/database/docker.go` (piece 9).

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use vsm_config::toolversions::write_file_atomic;

use crate::context::Context;
use crate::manager::{wait_ready, Env, Manager};
use crate::model::{engine, Credential, Driver, Instance, DIGEST_PATTERN};
use crate::versions::check_reported_version;

pub(crate) struct DockerDriver;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ContainerState {
    #[serde(rename = "Running")]
    pub running: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ContainerConfig {
    #[serde(rename = "Labels")]
    pub labels: Option<HashMap<String, String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct ContainerInfo {
    #[serde(rename = "Image")]
    pub image: String,
    #[serde(rename = "State")]
    pub state: ContainerState,
    #[serde(rename = "Config")]
    pub config: ContainerConfig,
}

pub(crate) const OWNER_LABEL: &str = "io.github.hquip.vsm.database.owner";
const VERSION_LABEL: &str = "io.github.hquip.vsm.database.version";
const SERVER_CONF: &str = "/etc/vsm-server.conf";

pub(crate) fn container_name(i: &Instance) -> String {
    let hash = Sha256::digest(i.version.as_bytes());
    let owner = i.owner.get(..12).unwrap_or(&i.owner);
    format!("vsm-db-{owner}-{}-{}", i.name, hex::encode(&hash[..4]))
}

pub(crate) fn volume_name(i: &Instance) -> String {
    container_name(i) + "-data"
}

pub(crate) fn look_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter().find_map(|ext| {
            let candidate = dir.join(format!("{program}{ext}"));
            candidate.is_file().then_some(candidate)
        })
    })
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

pub(crate) fn missing_docker_object(err: &anyhow::Error) -> bool {
    let s = format!("{err:#}").to_lowercase();
    s.contains("no such object") || s.contains("no such container") || s.contains("no such volume")
}

pub(crate) fn client_settings(i: &Instance, c: &Credential, port: i64) -> (Vec<String>, Env) {
    let port = port.to_string();
    if i.engine == "postgres" {
        return (
            strings(&[
                "-h",
                "127.0.0.1",
                "-p",
                &port,
                "-U",
                "vsm",
                "-d",
                "app",
                "-v",
                "ON_ERROR_STOP=1",
            ]),
            Env::from([
                ("PGPASSWORD".into(), c.password.clone()),
                ("PGCONNECT_TIMEOUT".into(), "3".into()),
                ("PGSSLMODE".into(), "disable".into()),
            ]),
        );
    }
    if i.engine == "mysql" || i.engine == "mariadb" {
        return (
            strings(&[
                "--no-defaults",
                "--protocol=tcp",
                "-h",
                "127.0.0.1",
                "-P",
                &port,
                "-u",
                "root",
                "--connect-timeout=3",
                "-D",
                "app",
            ]),
            Env::from([("MYSQL_PWD".into(), c.password.clone())]),
        );
    }
    (
        strings(&["-e", "--no-auth-warning", "-h", "127.0.0.1", "-p", &port]),
        Env::from([
            ("REDISCLI_AUTH".into(), c.password.clone()),
            ("VALKEYCLI_AUTH".into(), c.password.clone()),
        ]),
    )
}

pub(crate) fn ready_args(engine: &str) -> Vec<String> {
    match engine {
        "postgres" => strings(&["-Atc", "SELECT 1"]),
        "mysql" | "mariadb" => strings(&["-Nse", "SELECT 1"]),
        _ => strings(&["PING"]),
    }
}

impl DockerDriver {
    pub(crate) fn remote_endpoint(&self, m: &Manager) -> bool {
        uses_remote_endpoint(
            std::env::var("DOCKER_CONTEXT").ok().as_deref(),
            std::env::var("DOCKER_HOST").ok().as_deref(),
            || {
                let ctx = Context::background().with_timeout(Duration::from_secs(2));
                let output = self
                    .cmd(
                        m,
                        &ctx,
                        &[
                            "context",
                            "inspect",
                            "--format",
                            "{{.Endpoints.docker.Host}}",
                        ],
                    )
                    .ok()?;
                String::from_utf8(output).ok()
            },
        )
    }

    pub(crate) fn command(
        &self,
        m: &Manager,
        ctx: &Context,
        args: &[String],
        env: &Env,
    ) -> Result<Vec<u8>> {
        let mut program = PathBuf::from("docker");
        if m.runner.is_none() {
            program = look_path("docker").ok_or_else(|| {
                anyhow!("Docker 模式需要安装并启动 Docker Desktop / Docker Engine")
            })?;
        }
        m.run(ctx, Path::new(&program), args, env)
    }

    fn cmd(&self, m: &Manager, ctx: &Context, args: &[&str]) -> Result<Vec<u8>> {
        self.command(m, ctx, &strings(args), &Env::new())
    }

    pub(crate) fn inspect(
        &self,
        m: &Manager,
        ctx: &Context,
        i: &Instance,
    ) -> Result<Option<ContainerInfo>> {
        let out = match self.cmd(
            m,
            ctx,
            &[
                "container",
                "inspect",
                "--format",
                "{{json .}}",
                &container_name(i),
            ],
        ) {
            Ok(out) => out,
            Err(err) if missing_docker_object(&err) => return Ok(None),
            Err(err) => return Err(err),
        };
        let c: ContainerInfo = serde_json::from_slice(&out)?;
        let labels = c.config.labels.clone().unwrap_or_default();
        if labels.get(OWNER_LABEL) != Some(&i.owner)
            || labels.get(VERSION_LABEL) != Some(&i.version)
        {
            bail!("同名容器不属于该 VSM 实例，已停止操作");
        }
        let pin = &i.current().image_id;
        if !pin.is_empty() && c.image != *pin {
            bail!("容器镜像与锁定版本不一致");
        }
        Ok(Some(c))
    }

    fn launch(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()> {
        m.prepare_version(i)?;
        let creds = m.credentials(i)?;
        let e = engine(&i.engine)?;
        if i.current().image_id.is_empty() {
            let image = format!("{}:{}", e.image, i.version);
            m.progress(&format!("正在拉取官方镜像 {image}"));
            self.cmd(m, ctx, &["pull", &image])?;
            let out = self.cmd(m, ctx, &["image", "inspect", "--format", "{{.Id}}", &image])?;
            let id = String::from_utf8_lossy(&out).trim().to_owned();
            i.current_mut().image_id = id;
            if !DIGEST_PATTERN.is_match(&i.current().image_id) {
                bail!("Docker 未返回有效镜像摘要");
            }
            m.save_version(i)?;
        }
        let image_id = i.current().image_id.clone();
        // Named volumes survive stop/remove; never attach a volume without our label.
        if i.current().actual_version.is_empty() {
            let out = self.cmd(
                m,
                ctx,
                &[
                    "run",
                    "--rm",
                    "--network",
                    "none",
                    "--read-only",
                    "--entrypoint",
                    &e.server,
                    &image_id,
                    "--version",
                ],
            )?;
            i.current_mut().actual_version = check_reported_version(&i.version, &out)?;
            m.save_version(i)?;
        }
        match self.cmd(
            m,
            ctx,
            &[
                "volume",
                "inspect",
                "--format",
                "{{json .Labels}}",
                &volume_name(i),
            ],
        ) {
            Ok(out) => {
                let labels: Option<HashMap<String, String>> = serde_json::from_slice(&out)?;
                if labels.unwrap_or_default().get(OWNER_LABEL) != Some(&i.owner) {
                    bail!("数据库卷不属于此实例，拒绝复用");
                }
            }
            Err(err) if missing_docker_object(&err) => {
                if i.current().allocated {
                    bail!("已有数据库数据卷丢失，拒绝创建空库替代：{}", volume_name(i));
                }
                self.cmd(
                    m,
                    ctx,
                    &[
                        "volume",
                        "create",
                        "--label",
                        &format!("{OWNER_LABEL}={}", i.owner),
                        &volume_name(i),
                    ],
                )?;
            }
            Err(err) => return Err(err),
        }
        i.current_mut().allocated = true;
        m.save_version(i)?;
        if let Some(old) = self.inspect(m, ctx, i)? {
            if old.state.running {
                bail!("实例状态已变化，请刷新重试");
            }
            self.cmd(m, ctx, &["container", "rm", &container_name(i)])?;
        }
        let env: Vec<String> = match i.engine.as_str() {
            "postgres" => vec![
                "POSTGRES_USER=vsm".into(),
                format!("POSTGRES_PASSWORD={}", creds.password),
                "POSTGRES_DB=app".into(),
            ],
            "mysql" => vec![
                format!("MYSQL_ROOT_PASSWORD={}", creds.password),
                "MYSQL_ROOT_HOST=%".into(),
                "MYSQL_DATABASE=app".into(),
            ],
            "mariadb" => vec![
                format!("MARIADB_ROOT_PASSWORD={}", creds.password),
                "MARIADB_ROOT_HOST=%".into(),
                "MARIADB_DATABASE=app".into(),
            ],
            _ => Vec::new(),
        };
        let env_path = m.version_path(i, &["docker.env"]);
        write_file_atomic(&env_path, format!("{}\n", env.join("\n")).as_bytes(), 0o600)?;
        let mut target = e.data_mount.clone();
        if i.engine == "postgres" {
            let major: i64 = i
                .version
                .split('-')
                .next()
                .unwrap_or_default()
                .split('.')
                .next()
                .unwrap_or_default()
                .parse()
                .unwrap_or(0);
            if major < 18 {
                target = "/var/lib/postgresql/data".into();
            }
        }
        let mut args = strings(&[
            "create",
            "--name",
            &container_name(i),
            "--label",
            &format!("{OWNER_LABEL}={}", i.owner),
            "--label",
            &format!("{VERSION_LABEL}={}", i.version),
            "--publish",
            &format!("127.0.0.1:{}:{}", i.port, e.port),
            "--mount",
            &format!("type=volume,source={},target={target}", volume_name(i)),
            "--env-file",
            &env_path.display().to_string(),
            "--restart",
            "no",
            "--pull",
            "never",
            &image_id,
        ]);
        let redis = i.engine == "redis" || i.engine == "valkey";
        if redis {
            args.extend(strings(&[&e.server, SERVER_CONF]));
        }
        m.progress(&format!("正在启动 {} {} 并等待就绪", i.engine, i.version));
        self.command(m, ctx, &args, &Env::new())?;
        if redis {
            // The password travels in a file copied through the Docker API, never
            // on a command line; this also works for remote daemons and SELinux.
            let conf = m.version_path(i, &["docker-server.conf"]);
            let settings = format!("appendonly yes\nrequirepass {}\n", creds.password);
            // Readable by the container's server user once copied; the 0700
            // instance directory keeps it private on the host.
            write_file_atomic(&conf, settings.as_bytes(), 0o644)?;
            let target = format!("{}:{SERVER_CONF}", container_name(i));
            self.cmd(m, ctx, &["cp", &conf.display().to_string(), &target])?;
        }
        self.cmd(m, ctx, &["start", &container_name(i)])?;
        let result = wait_ready(ctx, || {
            let probe = ctx.with_timeout(Duration::from_secs(4));
            self.exec(m, &probe, i, &ready_args(&i.engine)).map(drop)
        })
        .and_then(|()| {
            i.current_mut().initialized = true;
            m.save_version(i)
        });
        if result.is_err() {
            let cleanup = Context::background().with_timeout(Duration::from_secs(15));
            let _ = self.stop(m, &cleanup, i);
        }
        result
    }
}

fn uses_remote_endpoint(
    context: Option<&str>,
    host: Option<&str>,
    inspect: impl FnOnce() -> Option<String>,
) -> bool {
    let endpoint = match (context, host) {
        (None | Some(""), Some(host)) if !host.is_empty() => host.to_owned(),
        _ => match inspect() {
            Some(endpoint) => endpoint,
            None => return false,
        },
    };
    let Ok(url) = url::Url::parse(endpoint.trim()) else {
        return false;
    };
    match url.scheme() {
        "unix" | "npipe" => false,
        "tcp" => match url.host() {
            Some(url::Host::Domain(host)) => {
                !host.trim_end_matches('.').eq_ignore_ascii_case("localhost")
                    && !host
                        .parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
            }
            Some(url::Host::Ipv4(ip)) => !ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => {
                !ip.is_loopback() && !ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
            }
            None => false,
        },
        _ => true,
    }
}

#[cfg(test)]
mod endpoints {
    use super::uses_remote_endpoint;

    #[test]
    fn docker_endpoint_respects_context_and_host_precedence() {
        let local = || Some("unix:///var/run/docker.sock\n".into());
        let remote = || Some("ssh://docker@example.test\n".into());
        assert!(!uses_remote_endpoint(None, None, local));
        assert!(uses_remote_endpoint(None, None, remote));
        assert!(uses_remote_endpoint(
            Some("remote"),
            Some("unix:///docker.sock"),
            remote
        ));
        assert!(!uses_remote_endpoint(
            Some("local"),
            Some("ssh://example.test"),
            local
        ));
        for host in [
            "unix:///docker.sock",
            "npipe:////./pipe/docker_engine",
            "tcp://localhost:2375",
            "tcp://127.1.2.3:2375",
            "tcp://[::1]:2375",
        ] {
            assert!(
                !uses_remote_endpoint(None, Some(host), || panic!("inspected overridden context")),
                "{host}"
            );
        }
        for host in [
            "tcp://192.0.2.1:2375",
            "tcp://[2001:db8::1]:2375",
            "ssh://localhost:2222",
        ] {
            assert!(
                uses_remote_endpoint(None, Some(host), || panic!("inspected overridden context")),
                "{host}"
            );
        }
    }
}

impl Driver for DockerDriver {
    fn running(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<bool> {
        if !i.current().allocated {
            return Ok(false);
        }
        Ok(self.inspect(m, ctx, i)?.is_some_and(|c| c.state.running))
    }

    fn start(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()> {
        if self.running(m, ctx, i)? {
            return Ok(());
        }
        self.launch(m, ctx, i)
    }

    fn stop(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<()> {
        if !i.current().allocated {
            return Ok(());
        }
        match self.inspect(m, ctx, i)? {
            Some(c) if c.state.running => {
                self.cmd(
                    m,
                    ctx,
                    &["container", "stop", "--time", "30", &container_name(i)],
                )?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn logs(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<String> {
        if self.inspect(m, ctx, i)?.is_none() {
            return Ok(String::new());
        }
        let out = self.cmd(m, ctx, &["logs", "--tail", "200", &container_name(i)])?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    fn exec(&self, m: &Manager, ctx: &Context, i: &Instance, args: &[String]) -> Result<String> {
        if !self.inspect(m, ctx, i)?.is_some_and(|c| c.state.running) {
            bail!("数据库容器未运行");
        }
        let creds = m.credentials(i)?;
        let e = engine(&i.engine)?;
        let (base, env) = client_settings(i, &creds, i64::from(e.port));
        let mut flags = strings(&["exec", "-i"]);
        for key in env.keys() {
            flags.extend(["--env".to_owned(), key.clone()]);
        }
        flags.extend([container_name(i), e.client.clone()]);
        flags.extend(base);
        flags.extend(args.iter().cloned());
        let out = String::from_utf8_lossy(&self.command(m, ctx, &flags, &env)?).into_owned();
        if (i.engine == "redis" || i.engine == "valkey") && out.trim().starts_with("NOAUTH") {
            bail!("数据库身份验证失败");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{plain_manager, request};
    use serde_json::json;
    use std::fs;
    use std::sync::{Arc, Mutex};

    #[test]
    fn docker_rejects_foreign_containers_and_volumes() {
        for foreign in ["container", "volume"] {
            let (_dir, mut m) = plain_manager();
            m.use_(&Context::background(), request("dev", "postgres", "17"))
                .unwrap();
            let owner = m.load("dev").unwrap().owner;
            let digest = format!("sha256:{}", "a".repeat(64));
            let calls = Arc::new(Mutex::new(Vec::<String>::new()));
            let seen = calls.clone();
            m.runner = Some(Arc::new(move |_, _, args: &[String], _| {
                let command = args.join(" ");
                seen.lock().unwrap().push(command.clone());
                if args[0] == "pull" {
                    return Ok(Vec::new());
                }
                if command.starts_with("image inspect") {
                    return Ok(digest.clone().into_bytes());
                }
                if args[0] == "run" && args[1] == "--rm" {
                    return Ok(b"postgres (PostgreSQL) 17.9".to_vec());
                }
                if command.starts_with("volume inspect") {
                    let owner = if foreign == "volume" {
                        "not-ours"
                    } else {
                        owner.as_str()
                    };
                    return Ok(json!({ OWNER_LABEL: owner }).to_string().into_bytes());
                }
                if command.starts_with("container inspect") {
                    let labels = json!({ OWNER_LABEL: "not-ours", VERSION_LABEL: "17" });
                    let data = json!({"Image": digest, "State": {"Running": false}, "Config": {"Labels": labels}});
                    return Ok(data.to_string().into_bytes());
                }
                bail!("unexpected mutating command: {command}")
            }));
            assert!(
                m.start(&Context::background(), "dev").is_err(),
                "foreign resource accepted"
            );
            for call in calls.lock().unwrap().iter() {
                assert!(
                    !call.starts_with("container stop")
                        && !call.starts_with("container rm")
                        && !call.starts_with("create")
                        && !call.starts_with("cp ")
                        && !call.starts_with("start"),
                    "foreign resource changed: {call}"
                );
            }
        }
    }

    #[test]
    fn redis_password_stays_out_of_docker_arguments() {
        for engine in ["redis", "valkey"] {
            let (_dir, mut m) = plain_manager();
            m.use_(&Context::background(), request("dev", engine, "7.4"))
                .unwrap();
            let i = m.load("dev").unwrap();
            let owner = i.owner.clone();
            let digest = format!("sha256:{}", "c".repeat(64));
            let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
            let seen = calls.clone();
            let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
            m.runner = Some(Arc::new(move |_, _, args: &[String], _| {
                seen.lock().unwrap().push(args.to_vec());
                let command = args.join(" ");
                let running = started.load(std::sync::atomic::Ordering::SeqCst);
                match args[0].as_str() {
                    "pull" => Ok(Vec::new()),
                    "image" => Ok(digest.clone().into_bytes()),
                    "run" if args[1] == "--rm" => Ok(b"Server v=7.4.1".to_vec()),
                    "create" | "cp" => Ok(Vec::new()),
                    "start" => {
                        started.store(true, std::sync::atomic::Ordering::SeqCst);
                        Ok(Vec::new())
                    }
                    "volume" if args[1] == "inspect" => bail!("No such volume"),
                    "volume" => Ok(Vec::new()),
                    "container" if args[1] == "inspect" && running => {
                        let labels = json!({ OWNER_LABEL: owner, VERSION_LABEL: "7.4" });
                        let data = json!({"Image": digest, "State": {"Running": true}, "Config": {"Labels": labels}});
                        Ok(data.to_string().into_bytes())
                    }
                    "container" if args[1] == "inspect" => bail!("No such container"),
                    "exec" => Ok(b"PONG".to_vec()),
                    _ => bail!("unexpected command: {command}"),
                }
            }));
            m.start(&Context::background(), "dev").unwrap();
            let password = m.credentials(&i).unwrap().password;
            let calls = calls.lock().unwrap();
            for call in calls.iter() {
                assert!(
                    call.iter().all(|arg| !arg.contains(&password)),
                    "password on docker command line: {call:?}"
                );
            }
            let name = container_name(&i);
            let conf = m.version_path(&i, &["docker-server.conf"]);
            let order: Vec<&str> = calls
                .iter()
                .filter(|c| matches!(c[0].as_str(), "create" | "cp" | "start"))
                .map(|c| c[0].as_str())
                .collect();
            assert_eq!(
                order,
                ["create", "cp", "start"],
                "config not copied before start"
            );
            let create = calls.iter().find(|c| c[0] == "create").unwrap();
            assert!(
                !create.iter().any(|a| a.contains("type=bind")),
                "host bind mount breaks remote daemons and SELinux: {create:?}"
            );
            assert_eq!(
                &create[create.len() - 2..],
                [format!("{engine}-server"), SERVER_CONF.into()]
            );
            let cp = calls.iter().find(|c| c[0] == "cp").unwrap();
            assert_eq!(
                cp[1..],
                [conf.display().to_string(), format!("{name}:{SERVER_CONF}")]
            );
            let start = calls.iter().find(|c| c[0] == "start").unwrap();
            assert_eq!(start[1..], [name]);
            let text = fs::read_to_string(conf).unwrap();
            assert!(text.contains(&format!("requirepass {password}")));
        }
    }

    #[test]
    fn docker_image_version_verified_before_allocating_data() {
        let (_dir, mut m) = plain_manager();
        m.use_(&Context::background(), request("dev", "postgres", "17"))
            .unwrap();
        m.runner = Some(Arc::new(|_, _, args: &[String], _| {
            match args[0].as_str() {
                "pull" => Ok(Vec::new()),
                "image" => Ok(format!("sha256:{}", "b".repeat(64)).into_bytes()),
                "run" => Ok(b"postgres (PostgreSQL) 16.9".to_vec()),
                _ => panic!("allocated data before version check: {args:?}"),
            }
        }));
        let err = m.start(&Context::background(), "dev").unwrap_err();
        assert!(
            format!("{err:#}").contains("实际"),
            "mismatched image accepted: {err:#}"
        );
        assert!(
            !m.load("dev").unwrap().versions["17"].allocated,
            "data allocated for wrong image"
        );
    }

    #[test]
    fn missing_docker_data_is_never_replaced_with_empty_volume() {
        let (_dir, mut m) = plain_manager();
        m.use_(&Context::background(), request("dev", "postgres", "17"))
            .unwrap();
        let mut i = m.load("dev").unwrap();
        m.credentials(&i).unwrap();
        let v = i.current_mut();
        v.allocated = true;
        v.initialized = true;
        v.image_id = format!("sha256:{}", "a".repeat(64));
        v.actual_version = "17.9".into();
        m.save(&i).unwrap();
        m.runner = Some(Arc::new(|_, _, args: &[String], _| {
            if args.len() > 1 && args[1] == "inspect" {
                bail!("No such object");
            }
            panic!("modified resources after data loss: {args:?}")
        }));
        let err = m.start(&Context::background(), "dev").unwrap_err();
        assert!(
            format!("{err:#}").contains("数据卷丢失"),
            "missing data silently recreated: {err:#}"
        );
    }
}

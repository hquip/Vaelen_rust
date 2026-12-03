//! Port of `internal/database/manager.go` (piece 9).

use anyhow::{anyhow, bail, Error, Result};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use vsm_core::paths::Paths;
use vsm_core::registry::Registry;
use vsm_core::resolver::best_match;
use vsm_logging::{Fields, LogMessage};

use crate::context::Context;
use crate::docker::{volume_name, DockerDriver};
use crate::model::{
    engine, validate, Connection, Driver, Instance, Request, Status, Version, NAME_PATTERN,
};
use crate::native::NativeDriver;
use crate::store::{not_found, random_id};

pub(crate) type Env = BTreeMap<String, String>;
pub(crate) type Runner =
    Arc<dyn Fn(&Context, &Path, &[String], &Env) -> Result<Vec<u8>> + Send + Sync>;
pub(crate) type DriverFactory = Arc<dyn Fn(&Instance) -> Arc<dyn Driver> + Send + Sync>;
pub type ProgressFn = Arc<dyn Fn(&str) + Send + Sync>;
type Notify = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Manager {
    pub root: PathBuf,
    pub tools: Paths,
    pub progress: Option<ProgressFn>,
    // Injected by transport tests; production always executes argument arrays.
    pub(crate) runner: Option<Runner>,
    pub(crate) driver_factory: Option<DriverFactory>,
    secrets: Mutex<HashSet<String>>,
    /// Budget for each phase of a switch that must outlive request cancellation.
    pub(crate) settle_timeout: Duration,
}

impl Manager {
    pub fn new(paths: Paths) -> Self {
        Self {
            root: paths.root.join("databases"),
            tools: paths,
            progress: None,
            runner: None,
            driver_factory: None,
            secrets: Mutex::default(),
            settle_timeout: Duration::from_secs(60),
        }
    }

    pub(crate) fn driver(&self, i: &Instance) -> Arc<dyn Driver> {
        if let Some(factory) = &self.driver_factory {
            return factory(i);
        }
        if i.backend == "docker" {
            return Arc::new(DockerDriver);
        }
        Arc::new(NativeDriver)
    }

    pub(crate) fn progress(&self, text: &str) {
        if let Some(progress) = &self.progress {
            progress(text);
        }
    }

    pub(crate) fn run(
        &self,
        ctx: &Context,
        program: &Path,
        args: &[String],
        env: &Env,
    ) -> Result<Vec<u8>> {
        if let Some(runner) = &self.runner {
            return runner(ctx, program, args, env);
        }
        self.run_in(ctx, program, args, env, std::env::vars_os().collect())
    }

    pub(crate) fn run_in(
        &self,
        ctx: &Context,
        program: &Path,
        args: &[String],
        env: &Env,
        inherited: Vec<(OsString, OsString)>,
    ) -> Result<Vec<u8>> {
        let mut c = Command::new(program);
        c.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        vsm_mcpserver::configure_process(&mut c);
        c.env_clear()
            .envs(command_environment(inherited, env))
            .envs(env);
        let notify: Option<Notify> = if args.first().is_some_and(|a| a == "pull") {
            let progress = self.progress.clone();
            Some(Arc::new(move |chunk: &str| {
                let chunk = match chunk.char_indices().nth_back(4095) {
                    Some((at, _)) if chunk.len() > 4096 => &chunk[at..],
                    _ => chunk,
                };
                for line in chunk.split(['\n', '\r']) {
                    if !line.trim().is_empty() {
                        if let Some(progress) = &progress {
                            progress(line);
                        }
                    }
                }
            }))
        } else {
            None
        };
        let name = program.file_name().map_or_else(
            || program.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut child = c
            .spawn()
            .map_err(|e| self.command_error(&name, e.to_string(), None, ""))?;
        let out = collect(child.stdout.take(), notify.clone());
        let stderr = collect(child.stderr.take(), notify);
        let mut cancelled = None;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if let Some(err) = ctx.err() {
                cancelled = Some(err);
                let _ = vsm_mcpserver::cancel_process(&child);
                let _ = child.kill();
                break child.wait()?;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let wait_delay = Instant::now() + Duration::from_secs(2);
        let (out, out_truncated) = out.finish(wait_delay);
        let (stderr, _) = stderr.finish(wait_delay);
        if cancelled.is_some() || !status.success() {
            let code = status.code();
            let cause = match (cancelled, code) {
                (Some(err), _) => err.to_string(),
                (None, Some(code)) => format!("exit status {code}"),
                (None, None) => "signal: killed".to_owned(),
            };
            let diagnostic = format!("{out}{stderr}");
            return Err(self.command_error(&name, cause, code, diagnostic.trim()));
        }
        let first = args.first().map(String::as_str);
        if out_truncated && !matches!(first, Some("pull" | "logs")) {
            // Query results must never be returned silently incomplete.
            return Err(self.command_error(
                &name,
                format!(
                    "输出超过 {} MiB，结果不完整，已拒绝返回",
                    OUTPUT_LIMIT >> 20
                ),
                None,
                "",
            ));
        }
        if first == Some("logs") {
            return Ok(format!("{out}{stderr}").into_bytes());
        }
        Ok(out.into_bytes())
    }

    fn command_error(
        &self,
        program: &str,
        cause: String,
        exit_code: Option<i32>,
        diagnostic: &str,
    ) -> Error {
        let safe = LogMessage(format!("{program}: {cause}"));
        Error::new(safe).context(CommandError {
            program: program.to_owned(),
            cause,
            exit_code,
            diagnostic: self.redact(diagnostic),
        })
    }

    pub(crate) fn remember(&self, password: &str) {
        self.secrets.lock().unwrap().insert(password.to_owned());
    }

    pub(crate) fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        for password in self.secrets.lock().unwrap().iter() {
            if !password.is_empty() {
                text = text.replace(password.as_str(), "[REDACTED]");
            }
        }
        text
    }

    pub fn use_(&self, ctx: &Context, r: Request) -> Result<Status> {
        let mut fields = Fields::new();
        for (key, value) in [
            ("name", &r.name),
            ("engine", &r.engine),
            ("backend", &r.backend),
            ("version", &r.version),
        ] {
            fields.insert(key.into(), json!(value));
        }
        let finish = vsm_logging::start("database", "configure", fields);
        let result = self.configure(ctx, r);
        finish(result.as_ref().err());
        result
    }

    fn configure(&self, ctx: &Context, mut r: Request) -> Result<Status> {
        let e = engine(&r.engine)?;
        if r.name.is_empty() {
            r.name = r.engine.clone();
        }
        if r.backend.is_empty() {
            r.backend = "docker".into();
        }
        if r.port == 0 {
            r.port = i64::from(e.port);
        }
        if r.backend == "native" {
            let versions = Registry {
                paths: self.tools.clone(),
            }
            .installed(&r.engine)?;
            let resolved = best_match(&r.version, &versions);
            if resolved.is_empty() {
                bail!(
                    "尚未纳管原生 {} {}；先使用 vsm adopt {} --path <安装目录>",
                    r.engine,
                    r.version,
                    r.engine
                );
            }
            r.version = resolved.to_owned();
        }
        if r.version.is_empty() {
            bail!("请选择数据库版本");
        }
        let mut next = Instance {
            schema: 1,
            name: r.name.clone(),
            engine: r.engine.clone(),
            backend: r.backend.clone(),
            version: r.version.clone(),
            port: r.port,
            owner: random_id()?,
            versions: BTreeMap::from([(r.version.clone(), Version::new(&r.version))]),
        };
        validate(&next)?;
        let _lock = self.lock(&r.name)?;
        let old = match self.load(&r.name) {
            Ok(old) => old,
            Err(err) if not_found(&err) => {
                if next.backend == "native" {
                    NativeDriver.verify(self, ctx, &mut next)?;
                }
                self.save(&next)?;
                return Ok(self.status(ctx, &next));
            }
            Err(err) => return Err(err),
        };
        if old.engine != next.engine || old.backend != next.backend {
            bail!("已有实例的数据库类型和运行方式不变；请使用新的实例名称");
        }
        // Clone the selection so failed switching leaves the old record intact.
        let mut next = old.clone();
        next.version = r.version.clone();
        next.port = r.port;
        next.versions
            .entry(r.version.clone())
            .or_insert_with(|| Version::new(&r.version));
        if next.backend == "native" {
            NativeDriver.verify(self, ctx, &mut next)?;
        }
        validate(&next)?;
        if old.version == next.version && old.port == next.port {
            return Ok(self.status(ctx, &old));
        }
        let mut old = old;
        let running = self.driver(&old).running(self, ctx, &old)?;
        if running {
            self.progress(&format!("正在停止旧版本 {}", old.version));
            // Once shutdown begins, settle it under a bounded context that survives
            // cancellation of the request itself.
            let settle = Context::background().with_timeout(self.settle_timeout);
            let stopped = self.driver(&old).stop(self, &settle, &old);
            if let Some(err) = stopped.err().or_else(|| ctx.err()) {
                // Restoring gets its own budget, whatever the shutdown used up.
                let restore_ctx = Context::background().with_timeout(self.settle_timeout);
                if let Err(restore) = self.driver(&old).start(self, &restore_ctx, &mut old) {
                    return Err(anyhow!("切换失败: {err:#}；恢复旧服务失败: {restore:#}"));
                }
                let _ = self.save(&old);
                return Err(anyhow!("切换失败，已恢复旧版本 {}: {err:#}", old.version));
            }
            self.progress(&format!(
                "正在启动版本 {}（使用该版本独立数据）",
                next.version
            ));
            if let Err(err) = self.driver(&next).start(self, ctx, &mut next) {
                old.versions
                    .insert(next.version.clone(), next.current().clone());
                let cleanup = Context::background().with_timeout(self.settle_timeout);
                let _ = self.driver(&next).stop(self, &cleanup, &next);
                if let Err(restore) = self.driver(&old).start(
                    self,
                    &Context::background().with_timeout(self.settle_timeout),
                    &mut old,
                ) {
                    return Err(anyhow!("切换失败: {err:#}；恢复旧服务失败: {restore:#}"));
                }
                let _ = self.save(&old);
                return Err(anyhow!("切换失败，已恢复旧版本 {}: {err:#}", old.version));
            }
        }
        if let Err(err) = self.save(&next) {
            if running {
                let rollback = Context::background().with_timeout(self.settle_timeout);
                let _ = self.driver(&next).stop(self, &rollback, &next);
                let restore = Context::background().with_timeout(self.settle_timeout);
                let _ = self.driver(&old).start(self, &restore, &mut old);
                let _ = self.save(&old);
            }
            return Err(err);
        }
        Ok(self.status(ctx, &next))
    }

    pub fn switch(&self, ctx: &Context, name: &str, version: &str) -> Result<Status> {
        let i = self.load(name)?;
        self.use_(
            ctx,
            Request {
                name: name.into(),
                engine: i.engine,
                backend: i.backend,
                version: version.into(),
                port: i.port,
            },
        )
    }

    fn logged<T>(event: &str, name: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let finish = vsm_logging::start(
            "database",
            event,
            Fields::from([("name".into(), json!(name))]),
        );
        let result = f();
        finish(result.as_ref().err());
        result
    }

    pub fn start(&self, ctx: &Context, name: &str) -> Result<Status> {
        Self::logged("start", name, || {
            let _lock = self.lock(name)?;
            let mut i = self.load(name)?;
            self.driver(&i).start(self, ctx, &mut i)?;
            self.save(&i)?;
            Ok(self.status(ctx, &i))
        })
    }

    pub fn stop(&self, ctx: &Context, name: &str) -> Result<Status> {
        Self::logged("stop", name, || {
            let _lock = self.lock(name)?;
            let i = self.load(name)?;
            self.driver(&i).stop(self, ctx, &i)?;
            Ok(self.status(ctx, &i))
        })
    }

    pub(crate) fn status(&self, ctx: &Context, i: &Instance) -> Status {
        let mut s = Status {
            instance: i.clone(),
            data_location: self.version_path(i, &["data"]).display().to_string(),
            ..Status::default()
        };
        if i.backend == "docker" {
            s.data_location = format!("Docker volume: {}", volume_name(i));
        }
        match self.driver(i).running(self, ctx, i) {
            Ok(running) => s.running = running,
            Err(err) => s.error = format!("{err:#}"),
        }
        s
    }

    pub fn list(&self, ctx: &Context) -> Result<Vec<Status>> {
        if let Err(err) = self.check_directories("") {
            if not_found(&err) {
                return Ok(Vec::new());
            }
            return Err(err);
        }
        let entries = match fs::read_dir(self.root.join("instances")) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };
        let mut list = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_dir() || !NAME_PATTERN.is_match(&name) {
                continue;
            }
            match self.load(&name) {
                Ok(i) => list.push(self.status(ctx, &i)),
                Err(err) => list.push(Status {
                    instance: Instance {
                        name,
                        ..Instance::default()
                    },
                    error: format!("{err:#}"),
                    ..Status::default()
                }),
            }
        }
        list.sort_by(|a, b| a.instance.name.cmp(&b.instance.name));
        Ok(list)
    }

    pub fn logs(&self, ctx: &Context, name: &str) -> Result<String> {
        let i = self.load(name)?;
        self.driver(&i).logs(self, ctx, &i)
    }

    pub fn exec(&self, ctx: &Context, name: &str, args: &[String]) -> Result<String> {
        // A shared lock keeps a concurrent switch from replacing the version
        // between the running check and the client connecting.
        let _lock = self.shared_lock(name)?;
        let i = self.load(name)?;
        if !self.driver(&i).running(self, ctx, &i)? {
            bail!("数据库实例尚未启动");
        }
        self.driver(&i).exec(self, ctx, &i, args)
    }

    pub fn connection(&self, name: &str) -> Result<Connection> {
        let _lock = self.lock(name)?;
        let i = self.load(name)?;
        let c = self.credentials(&i)?;
        drop(_lock);
        let (mut user, mut db, mut scheme) = ("root", "app", i.engine.as_str());
        if i.engine == "postgres" {
            user = "vsm";
        }
        if i.engine == "redis" || i.engine == "valkey" {
            (user, db, scheme) = ("default", "0", "redis");
        }
        if i.engine == "mariadb" {
            scheme = "mysql";
        }
        // Users are fixed identifiers and passwords are hex, so nothing needs escaping.
        let mut uri = format!("{scheme}://{user}:{}@127.0.0.1:{}/{db}", c.password, i.port);
        if i.engine == "postgres" {
            uri.push_str("?sslmode=disable");
        }
        Ok(Connection {
            host: "127.0.0.1".into(),
            port: i.port,
            user: user.into(),
            password: c.password,
            database: db.into(),
            uri,
            warning: (i.backend == "docker" && DockerDriver.remote_endpoint(self)).then(|| {
                format!("远程 Docker：端口 {} 只绑定在 Docker 守护进程所在主机的 127.0.0.1；请先建立 SSH 隧道或端口转发，再使用此连接地址。", i.port)
            }),
        })
    }
}

pub(crate) fn command_environment(
    inherited: Vec<(OsString, OsString)>,
    overrides: &Env,
) -> Vec<(OsString, OsString)> {
    let postgres = overrides.contains_key("PGPASSWORD");
    inherited
        .into_iter()
        .filter(|(key, _)| {
            let upper = key.to_string_lossy().to_uppercase();
            !(postgres && matches!(upper.as_str(), "PGSERVICE" | "PGSERVICEFILE" | "PGOPTIONS"))
        })
        .collect()
}

pub(crate) fn wait_ready(ctx: &Context, mut ready: impl FnMut() -> Result<()>) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let last = match ready() {
            Ok(()) => return Ok(()),
            Err(err) => err,
        };
        if let Some(err) = ctx.err() {
            return Err(err);
        }
        if Instant::now() >= deadline {
            return Err(anyhow!("数据库就绪超时: {last:#}"));
        }
        ctx.sleep(Duration::from_millis(300));
        if let Some(err) = ctx.err() {
            return Err(err);
        }
    }
}

/// A failed child process; its diagnostic output is kept out of persistent logs.
#[derive(Debug)]
pub struct CommandError {
    pub program: String,
    pub cause: String,
    pub exit_code: Option<i32>,
    pub diagnostic: String,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}；{}", self.program, self.cause, self.diagnostic)
    }
}

pub(crate) fn exit_code(err: &Error) -> Option<i32> {
    err.downcast_ref::<CommandError>().and_then(|e| e.exit_code)
}

const OUTPUT_LIMIT: usize = 1 << 20;

/// Output captured up to `OUTPUT_LIMIT`; `truncated` records anything dropped.
#[derive(Default)]
struct Captured {
    raw: Vec<u8>,
    truncated: bool,
}

struct Collector(thread::JoinHandle<()>, Arc<Mutex<Captured>>);

impl Collector {
    fn finish(self, wait_delay: Instant) -> (String, bool) {
        while !self.0.is_finished() && Instant::now() < wait_delay {
            thread::sleep(Duration::from_millis(10));
        }
        let captured = self.1.lock().unwrap();
        (
            String::from_utf8_lossy(&captured.raw).into_owned(),
            captured.truncated,
        )
    }
}

fn collect(pipe: Option<impl Read + Send + 'static>, notify: Option<Notify>) -> Collector {
    let shared = Arc::new(Mutex::new(Captured::default()));
    let captured = shared.clone();
    let handle = thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut buf = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Some(notify) = &notify {
                notify(&String::from_utf8_lossy(&buf[..n]));
            }
            let mut captured = captured.lock().unwrap();
            let left = OUTPUT_LIMIT.saturating_sub(captured.raw.len());
            captured.raw.extend_from_slice(&buf[..n.min(left)]);
            captured.truncated |= n > left;
        }
    });
    Collector(handle, shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::NativeDriver;
    use crate::test_support::{configure_test, fake_manager, request};
    use crate::versions::check_reported_version;

    #[test]
    fn version_switch_retains_selections_and_pinned_history() {
        let (_dir, m, f) = fake_manager();
        configure_test(&m);
        assert!(
            f.events.lock().unwrap().is_empty(),
            "configuration started a service"
        );
        let ctx = Context::background();
        m.start(&ctx, "dev").unwrap();
        for version in ["18", "17"] {
            let state = m.switch(&ctx, "dev", version).unwrap();
            assert!(
                state.running && state.instance.version == version,
                "{state:?}"
            );
        }
        let i = m.load("dev").unwrap();
        assert!(
            i.versions.len() == 2 && i.versions["18"].initialized,
            "history lost: {i:?}"
        );
        assert_eq!(
            f.events.lock().unwrap().join(","),
            "start 17,stop 17,start 18,stop 18,start 17"
        );
    }

    #[test]
    fn switch_failure_and_cancellation_restore_old_server() {
        for cancelled in [false, true] {
            let (_dir, m, f) = fake_manager();
            configure_test(&m);
            let mut ctx = Context::background();
            m.start(&ctx, "dev").unwrap();
            *f.fail.lock().unwrap() = "18".into();
            if cancelled {
                let (child, token) = ctx.with_cancel();
                ctx = child;
                *f.cancel.lock().unwrap() = Some(token);
            }
            let err = m.switch(&ctx, "dev", "18").unwrap_err();
            assert!(
                format!("{err:#}").contains("已恢复旧版本"),
                "missing rollback: {err:#}"
            );
            let i = m.load("dev").unwrap();
            assert!(
                i.version == "17"
                    && *f.active.lock().unwrap() == "17"
                    && i.versions.contains_key("18"),
                "rollback corrupted state: {i:?}"
            );
        }
    }

    #[test]
    fn cancelled_switch_during_shutdown_restores_old_server() {
        let (_dir, m, f) = fake_manager();
        configure_test(&m);
        m.start(&Context::background(), "dev").unwrap();
        let (ctx, token) = Context::background().with_cancel();
        *f.cancel.lock().unwrap() = Some(token);
        *f.cancel_on_stop.lock().unwrap() = true;
        let err = m.switch(&ctx, "dev", "18").unwrap_err();
        assert!(
            format!("{err:#}").contains("已恢复旧版本"),
            "missing rollback: {err:#}"
        );
        let i = m.load("dev").unwrap();
        assert!(
            i.version == "17" && *f.active.lock().unwrap() == "17",
            "old server left stopped: {i:?}"
        );
        assert!(!f.events.lock().unwrap().iter().any(|e| e == "start 18"));
    }

    #[test]
    fn restore_after_slow_cancelled_shutdown_gets_its_own_time_limit() {
        let (_dir, mut m, f) = fake_manager();
        m.settle_timeout = Duration::from_millis(300);
        configure_test(&m);
        m.start(&Context::background(), "dev").unwrap();
        let (ctx, token) = Context::background().with_cancel();
        *f.cancel.lock().unwrap() = Some(token);
        *f.cancel_on_stop.lock().unwrap() = true;
        *f.slow_stop.lock().unwrap() = Duration::from_millis(400);
        let err = m.switch(&ctx, "dev", "18").unwrap_err();
        assert!(
            format!("{err:#}").contains("已恢复旧版本"),
            "restore starved: {err:#}"
        );
        assert_eq!(*f.active.lock().unwrap(), "17", "old server left stopped");
    }

    #[test]
    fn exec_and_switch_exclude_each_other() {
        let (_dir, m, _f) = fake_manager();
        configure_test(&m);
        let ctx = Context::background();
        m.start(&ctx, "dev").unwrap();
        let writer = m.lock("dev").unwrap();
        let err = m.exec(&ctx, "dev", &[]).unwrap_err();
        assert!(
            format!("{err:#}").contains("正在操作"),
            "exec ran during a switch: {err:#}"
        );
        drop(writer);
        let reader = m.shared_lock("dev").unwrap();
        assert_eq!(
            m.exec(&ctx, "dev", &[]).unwrap(),
            "1",
            "concurrent readers rejected"
        );
        assert!(
            m.switch(&ctx, "dev", "18").is_err(),
            "switch ran during a query"
        );
        drop(reader);
        m.switch(&ctx, "dev", "18").unwrap();
    }

    #[test]
    fn validation_and_ownership_never_overwrite_other_instances() {
        let (_dir, m, _f) = fake_manager();
        let ctx = Context::background();
        let mut bad_port = request("dev", "postgres", "17");
        bad_port.port = -1;
        for r in [
            request("../escape", "postgres", "17"),
            request("dev", "unknown", "17"),
            request("dev", "postgres", "latest"),
            bad_port,
        ] {
            assert!(
                m.use_(&ctx, r.clone()).is_err(),
                "invalid request accepted: {r:?}"
            );
        }
        configure_test(&m);
        assert!(
            m.use_(&ctx, request("dev", "mysql", "8.4")).is_err(),
            "changed existing engine"
        );
        let mut bad_backend = request("dev", "postgres", "17");
        bad_backend.backend = "bad".into();
        assert!(
            m.use_(&ctx, bad_backend).is_err(),
            "invalid backend accepted"
        );
        let _lock = m.lock("dev").unwrap();
        assert!(m.start(&ctx, "dev").is_err(), "concurrent writer accepted");
    }

    #[test]
    fn credentials_stay_private_and_never_silently_reset() {
        let (_dir, m, _f) = fake_manager();
        configure_test(&m);
        let c = m.connection("dev").unwrap();
        assert!(!c.password.is_empty());
        m.start(&Context::background(), "dev").unwrap();
        let list = m.list(&Context::background()).unwrap();
        let raw = serde_json::to_string(&list).unwrap();
        assert!(!raw.contains(&c.password), "status leaked credentials");
        fs::remove_file(m.path("dev", &["credentials.json"])).unwrap();
        assert!(
            m.connection("dev").is_err(),
            "missing credentials were regenerated against existing data"
        );
    }

    #[test]
    fn store_rejects_linked_root() {
        let (_dir, mut m, _f) = fake_manager();
        let target = tempfile::tempdir().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let link = parent.path().join("linked");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(target.path(), &link);
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(target.path(), &link);
        if let Err(err) = linked {
            eprintln!("symlink unavailable: {err}");
            return;
        }
        m.root = link;
        assert!(
            m.use_(&Context::background(), request("dev", "postgres", "17"))
                .is_err(),
            "linked database root accepted"
        );
        assert_eq!(
            fs::read_dir(target.path()).unwrap().count(),
            0,
            "linked target modified"
        );
    }

    #[test]
    fn reported_version_must_match_requested_version() {
        for (request, output, valid) in [
            ("17", "postgres (PostgreSQL) 17.9", true),
            ("17", "postgres (PostgreSQL) 18.1", false),
            ("7.4-alpine", "Redis server v=7.4.7", true),
            ("8.4", "mysqld Ver 8.0.32", false),
            ("custom-pg", "postgres 16.9", true),
        ] {
            let result = check_reported_version(request, output.as_bytes());
            assert_eq!(result.is_ok(), valid, "{request} {output}: {result:?}");
        }
    }

    #[test]
    fn missing_native_data_is_never_reinitialized() {
        let (_dir, m, _f) = fake_manager();
        configure_test(&m);
        let mut i = m.load("dev").unwrap();
        i.backend = "native".into();
        i.current_mut().allocated = true;
        i.current_mut().initialized = true;
        m.save(&i).unwrap();
        assert!(
            NativeDriver.prepare_data(&m, &mut i).is_err(),
            "missing native data was recreated"
        );
        assert!(
            !m.version_path(&i, &["data"]).exists(),
            "created replacement data directory"
        );
    }

    #[test]
    fn running_native_version_cannot_be_uninstalled() {
        let (_dir, m, f) = fake_manager();
        configure_test(&m);
        let mut i = m.load("dev").unwrap();
        i.backend = "native".into();
        m.save(&i).unwrap();
        let ctx = Context::background();
        m.start(&ctx, "dev").unwrap();
        let err = m.guard_uninstall(&ctx, "postgres", "17").unwrap_err();
        assert!(
            format!("{err:#}").contains("正在使用"),
            "running program uninstall accepted: {err:#}"
        );
        f.active.lock().unwrap().clear();
        let release = m.guard_uninstall(&ctx, "postgres", "17").unwrap();
        assert!(
            m.start(&ctx, "dev").is_err(),
            "instance started during uninstall"
        );
        let err = NativeDriver.start(&m, &ctx, &mut i).unwrap_err();
        assert!(
            format!("{err:#}").contains("正在操作"),
            "native startup did not respect the version lock: {err:#}"
        );
        release.release();
    }
}

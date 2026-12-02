//! Port of `internal/database/native.go` (piece 9).

use anyhow::{bail, Result};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use vsm_config::{toolversions::write_file_atomic, workspace::read_bounded};
use vsm_core::registry::Registry;
use vsm_core::safety::canonical_path;
use vsm_core::versions::compare_versions;

use crate::background::configure_background;
use crate::context::Context;
use crate::docker::{client_settings, container_name, ready_args};
use crate::manager::{exit_code, wait_ready, Env, Manager};
use crate::model::{engine, server_names, Credential, Driver, Instance};
use crate::process_identity::{record_process, tracked_process};
use crate::store::not_found;

pub(crate) struct NativeDriver;

type Cleanup<'a> = Box<dyn FnOnce() + 'a>;

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| (*s).to_owned()).collect()
}

fn base_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_dir_len(path: &Path) -> std::io::Result<usize> {
    Ok(fs::read_dir(path)?.count())
}

pub(crate) fn quote_pg(path: &Path) -> String {
    format!("'{}'", to_slash(path).replace('\'', "''"))
}

pub(crate) fn option_path(path: &Path) -> String {
    format!("\"{}\"", to_slash(path).replace('"', "\\\""))
}

fn to_slash(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}

impl NativeDriver {
    fn dirs(&self, m: &Manager, i: &Instance) -> Vec<PathBuf> {
        let root = m.tools.install_dir(&i.engine, &i.version);
        let mut dirs = vec![root.join("bin"), root.clone()];
        if let Ok(real) = fs::canonicalize(&root)
            .and_then(|_| canonical_path(&root).map_err(std::io::Error::other))
        {
            let name = base_name(&real);
            if name == "bin" || name == "sbin" {
                if let Some(parent) = real.parent() {
                    dirs.push(parent.join("bin"));
                }
            }
        }
        dirs
    }

    pub(crate) fn program(&self, m: &Manager, i: &Instance, names: &[&str]) -> Result<PathBuf> {
        for dir in self.dirs(m, i) {
            for name in names {
                let file = if cfg!(windows) {
                    format!("{name}.exe")
                } else {
                    (*name).to_owned()
                };
                let path = dir.join(file);
                if fs::metadata(&path).is_ok_and(|fi| fi.is_file()) {
                    return Ok(path);
                }
            }
        }
        bail!(
            "原生 {} {} 缺少 {}；请纳管完整数据库安装目录",
            i.engine,
            i.version,
            names.join(" / ")
        )
    }

    pub(crate) fn call(
        &self,
        m: &Manager,
        ctx: &Context,
        i: &Instance,
        names: &[&str],
        args: &[String],
        env: &Env,
    ) -> Result<Vec<u8>> {
        let program = self.program(m, i, names)?;
        m.run(ctx, &program, args, env)
    }

    fn base(&self, m: &Manager, i: &Instance) -> Option<PathBuf> {
        let mut root = m.tools.install_dir(&i.engine, &i.version);
        if fs::canonicalize(&root).is_ok() {
            if let Ok(real) = canonical_path(&root) {
                root = real;
            }
        }
        let name = base_name(&root);
        if name == "bin" || name == "sbin" {
            root = root.parent()?.to_path_buf();
        }
        fs::metadata(root.join("share"))
            .is_ok_and(|fi| fi.is_dir())
            .then_some(root)
    }

    pub(crate) fn prepare_data(&self, m: &Manager, i: &mut Instance) -> Result<()> {
        m.prepare_version(i)?;
        let stamp = m.version_path(i, &["data.owner"]);
        let expected = format!("{}:{}:{}", i.owner, i.engine, i.version);
        match read_bounded(&stamp, 1024) {
            Ok(data) => {
                if String::from_utf8_lossy(&data).trim() != expected {
                    bail!("数据库数据目录所有权不匹配");
                }
            }
            Err(err) if !not_found(&err) => return Err(err),
            Err(_) => {
                if i.current().allocated {
                    bail!("数据库数据所有权标记丢失，请恢复 {}", stamp.display());
                }
                match read_dir_len(&m.version_path(i, &["data"])) {
                    Ok(n) if n > 0 => bail!("数据目录已有内容且不受 VSM 管理，拒绝初始化"),
                    Ok(_) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err.into()),
                }
                write_file_atomic(&stamp, format!("{expected}\n").as_bytes(), 0o600)?;
            }
        }
        if i.current().allocated {
            let entries = match read_dir_len(&m.version_path(i, &["data"])) {
                Ok(n) => n,
                Err(err) => bail!("已有数据库数据目录丢失，拒绝重新初始化: {err}"),
            };
            if i.current().initialized && entries == 0 {
                bail!("已有数据库数据目录为空，拒绝创建空库替代");
            }
        }
        m.ensure(&[
            "instances",
            &i.name,
            "versions",
            &Manager::version_dir(i),
            "data",
        ])?;
        i.current_mut().allocated = true;
        m.save_version(i)
    }

    pub(crate) fn initialize(
        &self,
        m: &Manager,
        ctx: &Context,
        i: &Instance,
        c: &Credential,
    ) -> Result<()> {
        let data = m.version_path(i, &["data"]);
        let data_arg = data.display().to_string();
        match i.engine.as_str() {
            "postgres" => {
                if data.join("PG_VERSION").exists() {
                    return Ok(());
                }
                if read_dir_len(&data)? > 0 {
                    bail!(
                        "PostgreSQL 初始化未完成，保留目录供检查: {}",
                        data.display()
                    );
                }
                let pw = m.version_path(i, &["init.pw"]);
                write_file_atomic(&pw, format!("{}\n", c.password).as_bytes(), 0o600)?;
                let args = vec![
                    "-D".into(),
                    data_arg,
                    "--username=vsm".into(),
                    format!("--pwfile={}", pw.display()),
                    "--auth-host=scram-sha-256".into(),
                    "--auth-local=scram-sha-256".into(),
                    "--encoding=UTF8".into(),
                    "--locale=C".into(),
                ];
                self.call(m, ctx, i, &["initdb"], &args, &Env::new())?;
            }
            "mysql" | "mariadb" => {
                if fs::metadata(data.join("mysql")).is_ok_and(|fi| fi.is_dir()) {
                    return Ok(());
                }
                if read_dir_len(&data)? > 0 {
                    bail!("数据库初始化未完成，保留目录供检查: {}", data.display());
                }
                let mut args = vec!["--no-defaults".to_owned(), format!("--datadir={data_arg}")];
                if let Some(base) = self.base(m, i) {
                    args.push(format!("--basedir={}", base.display()));
                }
                if i.engine == "mysql" {
                    args.push("--initialize-insecure".into());
                    self.call(m, ctx, i, &["mysqld"], &args, &Env::new())?;
                    return Ok(());
                }
                let installers = ["mariadb-install-db", "mysql_install_db"];
                if cfg!(windows) {
                    // The Windows utility does not accept Unix --basedir/--no-defaults.
                    // Its bootstrap leaves root local; the managed init-file sets the password.
                    let args = vec![format!("--datadir={data_arg}")];
                    self.call(m, ctx, i, &installers, &args, &Env::new())?;
                    return Ok(());
                }
                args.extend(strings(&[
                    "--auth-root-authentication-method=normal",
                    "--skip-test-db",
                ]));
                self.call(m, ctx, i, &installers, &args, &Env::new())?;
            }
            _ => {}
        }
        Ok(())
    }

    fn launch(
        &self,
        m: &Manager,
        i: &Instance,
        program: &Path,
        args: &[String],
        log_path: &Path,
    ) -> Result<Cleanup<'static>> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let log = options.open(log_path)?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        configure_background(&mut cmd);
        let mut child = cmd.spawn()?;
        if let Err(err) = record_process(m, i, i64::from(child.id())) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
        let child = Arc::new(Mutex::new(child));
        let reaper = child.clone();
        thread::spawn(move || reap(&reaper));
        Ok(Box::new(move || {
            let _ = child.lock().unwrap().kill();
        }))
    }

    fn launch_server<'a>(
        &self,
        m: &'a Manager,
        ctx: &Context,
        i: &mut Instance,
        c: &Credential,
        cleanup: &mut Option<Cleanup<'a>>,
    ) -> Result<()> {
        let e = engine(&i.engine)?;
        let data = m.version_path(i, &["data"]);
        let log_path = m.version_path(i, &["server.log"]);
        match i.engine.as_str() {
            "postgres" => {
                // Append runtime settings to an included file; preserve initdb's base config.
                let managed = m.version_path(i, &["postgres-vsm.conf"]);
                let settings = format!(
                    "listen_addresses='127.0.0.1'\nport={}\nunix_socket_directories=''\n",
                    i.port
                );
                write_file_atomic(&managed, settings.as_bytes(), 0o600)?;
                let base = data.join("postgresql.conf");
                let mut raw = read_bounded(&base, 2 << 20)?;
                let line = format!("include = {}", quote_pg(&managed));
                if !String::from_utf8_lossy(&raw).contains(&line) {
                    raw.extend_from_slice(format!("\n{line}\n").as_bytes());
                    write_file_atomic(&base, &raw, 0o600)?;
                }
                let data_arg = data.display().to_string();
                let stop_args = strings(&["-D", &data_arg, "-m", "fast", "-w", "-t", "15", "stop"]);
                let program = self.program(m, i, &["pg_ctl"])?;
                *cleanup = Some(Box::new(move || {
                    let stop = Context::background().with_timeout(Duration::from_secs(20));
                    let _ = m.run(&stop, &program, &stop_args, &Env::new());
                }));
                let start_args = strings(&[
                    "-D",
                    &data_arg,
                    "-l",
                    &log_path.display().to_string(),
                    "-w",
                    "-t",
                    "45",
                    "start",
                ]);
                self.call(m, ctx, i, &["pg_ctl"], &start_args, &Env::new())?;
                let pid_data = read_bounded(data.join("postmaster.pid"), 4096)?;
                let pid_text = String::from_utf8_lossy(&pid_data);
                let Some(first) = pid_text.split_whitespace().next() else {
                    bail!("PostgreSQL 未写入进程 ID");
                };
                record_process(m, i, first.parse()?)?;
            }
            "mysql" | "mariadb" => {
                let init_sql = m.version_path(i, &["init.sql"]);
                let sql = format!(
                    "ALTER USER 'root'@'localhost' IDENTIFIED BY '{}';\nCREATE DATABASE IF NOT EXISTS app;\n",
                    c.password
                );
                write_file_atomic(&init_sql, sql.as_bytes(), 0o600)?;
                let mut settings = format!(
                    "[mysqld]\ndatadir={}\nport={}\nbind-address=127.0.0.1\npid-file={}\nlog-error={}\ninit-file={}\n",
                    option_path(&data),
                    i.port,
                    option_path(&m.version_path(i, &["server.pid"])),
                    option_path(&log_path),
                    option_path(&init_sql)
                );
                if let Some(base) = self.base(m, i) {
                    settings += &format!("basedir={}\n", option_path(&base));
                }
                if !cfg!(windows) {
                    let socket = std::env::temp_dir().join(format!("{}.sock", container_name(i)));
                    settings += &format!("socket={}\n", option_path(&socket));
                }
                if i.engine == "mysql" {
                    settings += "loose-mysqlx=0\n";
                }
                let file = m.version_path(i, &["server.cnf"]);
                write_file_atomic(&file, settings.as_bytes(), 0o600)?;
                let names = server_names(&i.engine);
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                let program = self.program(m, i, &names)?;
                *cleanup = Some(self.launch(
                    m,
                    i,
                    &program,
                    &[format!("--defaults-file={}", file.display())],
                    &log_path,
                )?);
            }
            "redis" | "valkey" => {
                let settings = format!(
                    "bind 127.0.0.1\nport {}\ndir {}\nappendonly yes\nrequirepass {}\n",
                    i.port,
                    option_path(&data),
                    c.password
                );
                let file = m.version_path(i, &["server.conf"]);
                write_file_atomic(&file, settings.as_bytes(), 0o600)?;
                let program = self.program(m, i, &[&e.server])?;
                *cleanup =
                    Some(self.launch(m, i, &program, &[file.display().to_string()], &log_path)?);
            }
            _ => {}
        }
        m.progress("等待数据库就绪");
        wait_ready(ctx, || {
            if !tracked_process(m, i)? {
                bail!("数据库服务进程已退出，请查看实例日志");
            }
            let probe = ctx.with_timeout(Duration::from_secs(4));
            let mut args = ready_args(&i.engine);
            if i.engine == "postgres" && !i.current().initialized {
                args.splice(0..0, strings(&["-d", "postgres"]));
            }
            self.exec(m, &probe, i, &args).map(drop)
        })?;
        if i.engine == "postgres" && !i.current().initialized {
            let check = self.exec(
                m,
                ctx,
                i,
                &strings(&[
                    "-d",
                    "postgres",
                    "-Atc",
                    "SELECT 1 FROM pg_database WHERE datname='app'",
                ]),
            )?;
            if check.trim() != "1" {
                self.exec(
                    m,
                    ctx,
                    i,
                    &strings(&["-d", "postgres", "-c", "CREATE DATABASE app"]),
                )?;
            }
        }
        i.current_mut().initialized = true;
        m.save_version(i)
    }

    fn wait_stopped(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<()> {
        wait_ready(ctx, || {
            if !tracked_process(m, i)? {
                return Ok(());
            }
            bail!("等待受管数据库进程退出")
        })
    }
}

fn reap(child: &Mutex<Child>) {
    loop {
        if !matches!(child.lock().unwrap().try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(200));
    }
}

impl Driver for NativeDriver {
    fn running(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<bool> {
        if !i.current().allocated || !tracked_process(m, i)? {
            return Ok(false);
        }
        let probe = ctx.with_timeout(Duration::from_secs(4));
        if i.engine == "postgres" {
            let data = m.version_path(i, &["data"]);
            match fs::metadata(data.join("PG_VERSION")) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(err.into()),
                Ok(_) => {}
            }
            let args = strings(&["-D", &data.display().to_string(), "status"]);
            return match self.call(m, &probe, i, &["pg_ctl"], &args, &Env::new()) {
                Ok(_) => Ok(true),
                Err(err) if exit_code(&err) == Some(3) => Ok(false),
                Err(err) => Err(err),
            };
        }
        match self.exec(m, &probe, i, &ready_args(&i.engine)) {
            Ok(_) => Ok(true),
            Err(err) => bail!("受管进程仍在运行，但连接验证失败，请查看日志: {err:#}"),
        }
    }

    fn start(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()> {
        let _unlock = m.program_lock(&i.engine, &i.version)?;
        self.verify(m, ctx, i)?;
        if self.running(m, ctx, i)? {
            return Ok(());
        }
        let names = server_names(&i.engine);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.program(m, i, &names)?;
        let port = u16::try_from(i.port).unwrap_or(0);
        if let Err(err) = TcpListener::bind(("127.0.0.1", port)) {
            bail!("本机端口 {} 已占用，请选择其他端口: {err}", i.port);
        }
        let c = m.credentials(i)?;
        self.prepare_data(m, i)?;
        m.progress(&format!(
            "正在准备原生 {} {} 的独立数据目录",
            i.engine, i.version
        ));
        self.initialize(m, ctx, i, &c)?;
        let mut cleanup = None;
        let result = self.launch_server(m, ctx, i, &c, &mut cleanup);
        if result.is_err() {
            match cleanup {
                Some(cleanup) => cleanup(),
                None => {
                    let stop = Context::background().with_timeout(Duration::from_secs(20));
                    let _ = self.stop(m, &stop, i);
                }
            }
        }
        result
    }

    fn stop(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<()> {
        if !i.current().allocated || !self.running(m, ctx, i)? {
            return Ok(());
        }
        match i.engine.as_str() {
            "postgres" => {
                let data = m.version_path(i, &["data"]).display().to_string();
                let args = strings(&["-D", &data, "-m", "fast", "-w", "-t", "30", "stop"]);
                self.call(m, ctx, i, &["pg_ctl"], &args, &Env::new())?;
            }
            "mysql" | "mariadb" => {
                let c = m.credentials(i)?;
                let port = i.port.to_string();
                let args = strings(&[
                    "--no-defaults",
                    "--protocol=tcp",
                    "-h",
                    "127.0.0.1",
                    "-P",
                    &port,
                    "-u",
                    "root",
                    "--connect-timeout=3",
                    "shutdown",
                ]);
                let env = Env::from([("MYSQL_PWD".into(), c.password)]);
                self.call(m, ctx, i, &["mysqladmin", "mariadb-admin"], &args, &env)?;
            }
            _ => {
                self.exec(m, ctx, i, &strings(&["SHUTDOWN", "SAVE"]))?;
            }
        }
        self.wait_stopped(m, ctx, i)
    }

    fn logs(&self, m: &Manager, _ctx: &Context, i: &Instance) -> Result<String> {
        let path = m.version_path(i, &["server.log"]);
        let mut f = match fs::File::open(&path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
            Err(err) => return Err(err.into()),
        };
        let size = f.metadata()?.len();
        f.seek(SeekFrom::Start(size.saturating_sub(128 << 10)))?;
        let mut data = Vec::new();
        f.take(128 << 10).read_to_end(&mut data)?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }

    fn exec(&self, m: &Manager, ctx: &Context, i: &Instance, args: &[String]) -> Result<String> {
        let c = m.credentials(i)?;
        let e = engine(&i.engine)?;
        let (mut base, env) = client_settings(i, &c, i.port);
        let mut names = vec![e.client.as_str()];
        if i.engine == "mariadb" {
            names.push("mysql");
        }
        base.extend(args.iter().cloned());
        let out = String::from_utf8_lossy(&self.call(m, ctx, i, &names, &base, &env)?).into_owned();
        if (i.engine == "redis" || i.engine == "valkey") && out.trim().starts_with("NOAUTH") {
            bail!("数据库身份验证失败");
        }
        Ok(out)
    }
}

impl Manager {
    /// Registered server installations; clients alone are insufficient.
    pub fn native_versions(&self, name: &str) -> Result<Vec<String>> {
        engine(name)?;
        let versions = Registry {
            paths: self.tools.clone(),
        }
        .installed(name)?;
        let names = server_names(name);
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut out: Vec<String> = versions
            .into_iter()
            .filter(|v| {
                let i = Instance {
                    engine: name.into(),
                    version: v.clone(),
                    ..Instance::default()
                };
                NativeDriver.program(self, &i, &names).is_ok()
            })
            .collect();
        out.sort_by(|a, b| compare_versions(a, b));
        Ok(out)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::test_support::{configure_test, fake_manager};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn maria_db_windows_bootstrap_uses_supported_options() {
        let (_dir, mut m, _f) = fake_manager();
        configure_test(&m);
        let mut i = m.load("dev").unwrap();
        i.backend = "native".into();
        i.engine = "mariadb".into();
        m.ensure(&[
            "instances",
            &i.name,
            "versions",
            &Manager::version_dir(&i),
            "data",
        ])
        .unwrap();
        let bin = m.tools.install_dir("mariadb", &i.version).join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("mariadb-install-db.exe"), "fixture").unwrap();
        let called = Arc::new(AtomicBool::new(false));
        let seen = called.clone();
        m.runner = Some(Arc::new(move |_, _, args: &[String], _| {
            seen.store(true, Ordering::SeqCst);
            assert!(
                args.len() == 1 && args[0].starts_with("--datadir="),
                "unsupported Windows bootstrap options or plaintext password: {args:?}"
            );
            Ok(Vec::new())
        }));
        let c = Credential {
            password: "private-password".into(),
        };
        NativeDriver
            .initialize(&m, &Context::background(), &i, &c)
            .unwrap();
        assert!(called.load(Ordering::SeqCst), "bootstrap not executed");
    }
}

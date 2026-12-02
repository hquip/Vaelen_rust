//! Port of `internal/database/integration_test.go` (piece 9). Both tests skip
//! unless CI provides real Docker images or native server binaries.

use std::net::TcpListener;
use std::time::Duration;
use vsm_core::installer::Installer;
use vsm_core::paths::Paths;

use crate::context::Context;
use crate::docker::{container_name, volume_name, DockerDriver, OWNER_LABEL};
use crate::manager::{Env, Manager};
use crate::model::{Driver, Request};
use crate::test_support::args;

fn free_test_port() -> i64 {
    i64::from(
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port(),
    )
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn progress_manager(paths: Paths) -> Manager {
    let mut m = Manager::new(paths);
    m.progress = Some(std::sync::Arc::new(|text: &str| eprintln!("{text}")));
    m
}

/// Removes only disposable resources created under this test's random owner.
fn cleanup_docker(m: &Manager) {
    let Ok(i) = m.load("integration") else {
        return;
    };
    let ctx = Context::background().with_timeout(Duration::from_secs(60));
    let d = DockerDriver;
    for version in i.versions.keys() {
        let mut copy = i.clone();
        copy.version = version.clone();
        match d.inspect(m, &ctx, &copy) {
            Err(err) => {
                eprintln!("{err:#}");
                continue;
            }
            Ok(Some(_)) => {
                if let Err(err) = d.stop(m, &ctx, &copy) {
                    eprintln!("{err:#}");
                    continue;
                }
                if let Err(err) = d.command(
                    m,
                    &ctx,
                    &args(&["container", "rm", &container_name(&copy)]),
                    &Env::new(),
                ) {
                    eprintln!("{err:#}");
                    continue;
                }
            }
            Ok(None) => {}
        }
        let Ok(data) = d.command(
            m,
            &ctx,
            &args(&[
                "volume",
                "inspect",
                "--format",
                "{{json .Labels}}",
                &volume_name(&copy),
            ]),
            &Env::new(),
        ) else {
            continue;
        };
        let labels: Option<std::collections::HashMap<String, String>> =
            serde_json::from_slice(&data).unwrap_or_default();
        if labels.unwrap_or_default().get(OWNER_LABEL) != Some(&i.owner) {
            continue;
        }
        if let Err(err) = d.command(
            m,
            &ctx,
            &args(&["volume", "rm", &volume_name(&copy)]),
            &Env::new(),
        ) {
            eprintln!("{err:#}");
        }
    }
}

#[test]
fn database_docker_integration() {
    if std::env::var("VSM_TEST_DATABASE_DOCKER").as_deref() != Ok("1") {
        eprintln!("set VSM_TEST_DATABASE_DOCKER=1 to test real official database images");
        return;
    }
    let name = env_or("VSM_TEST_DATABASE_ENGINE", "redis");
    let versions = match name.as_str() {
        "postgres" => ["17-alpine", "18-alpine"],
        "mysql" => ["8.0", "8.4"],
        "mariadb" => ["10.11", "11.4"],
        "redis" => ["7.2-alpine", "7.4-alpine"],
        "valkey" => ["7.2-alpine", "8-alpine"],
        _ => panic!("unsupported test engine"),
    };
    let dir = tempfile::tempdir().unwrap();
    let m = progress_manager(Paths {
        root: dir.path().to_path_buf(),
        ..Paths::default()
    });
    struct Cleanup<'a>(&'a Manager);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            cleanup_docker(self.0);
        }
    }
    let _cleanup = Cleanup(&m);
    database_lifecycle(&m, &name, "docker", &versions);
}

#[test]
fn database_native_integration() {
    let Some(path) = std::env::var("VSM_TEST_NATIVE_DATABASE_PATH")
        .ok()
        .filter(|p| !p.is_empty())
    else {
        eprintln!("set VSM_TEST_NATIVE_DATABASE_PATH and VSM_TEST_DATABASE_ENGINE to test an existing server installation");
        return;
    };
    let name = env_or("VSM_TEST_DATABASE_ENGINE", "mysql");
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        root: dir.path().to_path_buf(),
        ..Paths::default()
    };
    let p = vsm_plugin::registry::get(&name).expect("missing database plugin");
    let second = env_or("VSM_TEST_NATIVE_DATABASE_PATH_2", &path);
    for (alias, source) in ["native-a", "native-b"]
        .into_iter()
        .zip([path.clone(), second])
    {
        let s = vsm_core::detect_path::inspect_tool_path(&name, &source).unwrap();
        Installer {
            paths: paths.clone(),
            ..Installer::default()
        }
        .adopt(p.as_ref(), alias, &s.path)
        .unwrap();
        eprintln!("{alias} -> actual {} ({})", s.version, s.path);
    }
    let m = progress_manager(paths);
    database_lifecycle(&m, &name, "native", &["native-a", "native-b"]);
}

fn database_lifecycle(m: &Manager, name: &str, backend: &str, versions: &[&str; 2]) {
    let ctx = Context::background().with_timeout(Duration::from_secs(600));
    const INSTANCE: &str = "integration";
    let state = m
        .use_(
            &ctx,
            Request {
                name: INSTANCE.into(),
                engine: name.into(),
                backend: backend.into(),
                version: versions[0].into(),
                port: free_test_port(),
            },
        )
        .unwrap();
    assert!(!state.running, "configure unexpectedly starts a service");
    struct Stop<'a>(&'a Manager);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            let stop = Context::background().with_timeout(Duration::from_secs(60));
            if let Err(err) = self.0.stop(&stop, INSTANCE) {
                eprintln!("cleanup stop: {err:#}");
            }
        }
    }
    let _stop = Stop(m);
    let fail = |what: &str, err: anyhow::Error| -> ! {
        let logs = m.logs(&ctx, INSTANCE).unwrap_or_default();
        panic!("{what}: {err:#}\n{logs}")
    };
    let state = m.start(&ctx, INSTANCE).unwrap_or_else(|e| fail("start", e));
    assert!(state.running, "server not running");
    let connection = m.connection(INSTANCE).unwrap();
    assert!(
        connection.port == state.instance.port && !connection.password.is_empty(),
        "invalid connection"
    );
    let is_redis = name == "redis" || name == "valkey";
    let execute = |list: &[&str]| -> String {
        match m.exec(&ctx, INSTANCE, &args(list)) {
            Ok(text) => text.trim().to_owned(),
            Err(err) => panic!("client {list:?}: {err:#}"),
        }
    };
    let write = |value: &str| {
        if is_redis {
            execute(&["SET", "vsm_probe", value]);
            return;
        }
        let flag = if name == "postgres" { "-c" } else { "-e" };
        let sql = format!("CREATE TABLE IF NOT EXISTS vsm_probe (id INT PRIMARY KEY, value VARCHAR(40)); INSERT INTO vsm_probe VALUES (1, '{value}');");
        execute(&[flag, &sql]);
    };
    let read = || {
        if is_redis {
            return execute(&["GET", "vsm_probe"]);
        }
        let flag = if name == "postgres" { "-Atc" } else { "-Nse" };
        execute(&[flag, "SELECT value FROM vsm_probe WHERE id=1"])
    };
    write("first-version");
    let state = m
        .switch(&ctx, INSTANCE, versions[1])
        .unwrap_or_else(|e| fail("switch", e));
    assert!(
        state.running && state.instance.version == versions[1],
        "switch did not select/start requested version"
    );
    // The new version owns a fresh dataset; creating the same primary key succeeds.
    write("second-version");
    assert_eq!(read(), "second-version", "new data not readable");
    m.switch(&ctx, INSTANCE, versions[0]).unwrap();
    assert_eq!(
        read(),
        "first-version",
        "old version's data was not restored"
    );
    m.switch(&ctx, INSTANCE, versions[1]).unwrap();
    assert_eq!(
        read(),
        "second-version",
        "second version's data was not restored"
    );
    m.switch(&ctx, INSTANCE, versions[0]).unwrap();
    m.stop(&ctx, INSTANCE).unwrap();
    let state = m.start(&ctx, INSTANCE).unwrap();
    assert_eq!(read(), "first-version", "stop/start lost database data");
    eprintln!(
        "PASS: {backend} {name} {} -> {} -> {}, actual {}, isolated data preserved on port {}",
        versions[0],
        versions[1],
        versions[0],
        state.instance.current().actual_version,
        state.instance.port
    );
    if backend == "docker" {
        eprintln!("preserved named volumes: {}", state.data_location);
    }
}

//! Port of `internal/database/process_identity.go` (piece 9).

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use vsm_config::{
    toolversions::write_file_atomic,
    workspace::{decode_strict, read_bounded},
};

#[cfg(target_os = "macos")]
pub(crate) use crate::process_identity_darwin::process_identity;
#[cfg(target_os = "linux")]
pub(crate) use crate::process_identity_linux::process_identity;
#[cfg(windows)]
pub(crate) use crate::process_identity_windows::process_identity;

use crate::manager::Manager;
use crate::model::Instance;
use crate::store::not_found;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ProcessRecord {
    pub pid: i64,
    pub token: String,
}

pub(crate) fn record_process(m: &Manager, i: &Instance, pid: i64) -> Result<()> {
    let token = process_identity(pid)?;
    if token.is_empty() {
        bail!("数据库进程已退出，请查看实例日志");
    }
    let data = serde_json::to_vec(&ProcessRecord { pid, token })?;
    write_file_atomic(m.version_path(i, &["process.json"]), &data, 0o600)
}

pub(crate) fn tracked_process(m: &Manager, i: &Instance) -> Result<bool> {
    let data = match read_bounded(m.version_path(i, &["process.json"]), 4096) {
        Ok(data) => data,
        Err(err) if not_found(&err) => return Ok(false),
        Err(err) => return Err(err),
    };
    let record: ProcessRecord = decode_strict(&data)?;
    if record.pid <= 0 || record.token.trim().is_empty() {
        bail!("数据库进程身份记录损坏");
    }
    let current = process_identity(record.pid)?;
    Ok(!current.is_empty() && current == record.token)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::Context;
    use crate::docker::client_settings;
    use crate::manager::Env;
    use crate::model::Credential;
    use crate::model::Driver;
    use crate::native::NativeDriver;
    use crate::test_support::{configure_test, fake_manager};
    use std::sync::Arc;
    use std::time::Duration;

    const HELPER: &str = "process_identity::tests::database_process_helper";

    fn helper_args() -> Vec<String> {
        crate::test_support::args(&["--exact", HELPER, "--nocapture", "--test-threads=1"])
    }

    #[test]
    fn database_process_helper() {
        match std::env::var("VSM_DATABASE_TEST_HELPER").as_deref() {
            Ok("inspect") => {
                let present = std::env::var_os("PGSERVICE").is_some();
                let options = std::env::var("PGOPTIONS").unwrap_or_default();
                println!("service={present} options={options}");
            }
            Ok("stdout") => {
                println!("\nquery-row");
                eprintln!("nonfatal client warning");
            }
            Ok("large") => {
                let row = "x".repeat(1023);
                for _ in 0..1536 {
                    println!("{row}");
                }
            }
            Ok("error") => {
                eprintln!(
                    "rejected password {}",
                    std::env::var("PGPASSWORD").unwrap_or_default()
                );
                std::process::exit(2);
            }
            _ => return,
        }
        std::process::exit(0);
    }

    #[test]
    fn postgres_client_clears_service_environment() {
        let (_dir, m, _f) = fake_manager();
        let instance = Instance {
            engine: "postgres".into(),
            ..Instance::default()
        };
        let (_, mut env) = client_settings(
            &instance,
            &Credential {
                password: "test".into(),
            },
            5432,
        );
        env.insert("VSM_DATABASE_TEST_HELPER".into(), "inspect".into());
        let mut inherited: Vec<_> = std::env::vars_os().collect();
        inherited.push(("PGSERVICE".into(), "".into()));
        inherited.push(("PGOPTIONS".into(), "inherited-options".into()));
        let exe = std::env::current_exe().unwrap();
        let ctx = Context::background().with_timeout(Duration::from_secs(5));
        let out = m
            .run_in(&ctx, &exe, &helper_args(), &env, inherited)
            .unwrap();
        let out = String::from_utf8_lossy(&out);
        assert!(
            out.contains("service=false options=\n"),
            "inherited or empty PGSERVICE reached client: {out:?}"
        );
    }

    #[test]
    fn oversized_query_output_is_rejected_not_truncated() {
        let (_dir, m, _f) = fake_manager();
        let exe = std::env::current_exe().unwrap();
        let ctx = Context::background().with_timeout(Duration::from_secs(20));
        let env = Env::from([("VSM_DATABASE_TEST_HELPER".into(), "large".into())]);
        let err = m.run(&ctx, &exe, &helper_args(), &env).unwrap_err();
        assert!(
            format!("{err:#}").contains("结果不完整"),
            "truncated output returned: {err:#}"
        );
    }

    #[test]
    fn native_ownership_rejects_reused_pid_before_contacting_service() {
        let (_dir, mut m, _f) = fake_manager();
        configure_test(&m);
        let mut i = m.load("dev").unwrap();
        i.backend = "native".into();
        i.engine = "mysql".into();
        i.current_mut().allocated = true;
        m.prepare_version(&i).unwrap();
        let data = serde_json::to_vec(&ProcessRecord {
            pid: i64::from(std::process::id()),
            token: "different-process-creation".into(),
        })
        .unwrap();
        write_file_atomic(m.version_path(&i, &["process.json"]), &data, 0o600).unwrap();
        m.runner = Some(Arc::new(|_, _, _, _| {
            panic!("contacted a foreign service after PID mismatch")
        }));
        NativeDriver.stop(&m, &Context::background(), &i).unwrap();
    }

    #[test]
    fn process_creation_identity_is_stable() {
        let pid = i64::from(std::process::id());
        let first = process_identity(pid).unwrap();
        assert!(!first.is_empty());
        assert_eq!(
            first,
            process_identity(pid).unwrap(),
            "process identity changed"
        );
    }

    #[test]
    fn query_output_excludes_warnings_and_error_redacts_credentials() {
        let (_dir, m, _f) = fake_manager();
        configure_test(&m);
        let i = m.load("dev").unwrap();
        let c = m.credentials(&i).unwrap();
        let exe = std::env::current_exe().unwrap();
        let ctx = Context::background().with_timeout(Duration::from_secs(8));
        let env = Env::from([("VSM_DATABASE_TEST_HELPER".into(), "stdout".into())]);
        let out =
            String::from_utf8_lossy(&m.run(&ctx, &exe, &helper_args(), &env).unwrap()).into_owned();
        assert!(
            out.lines().any(|l| l == "query-row") && !out.contains("nonfatal client warning"),
            "stderr was mixed into query rows: {out:?}"
        );
        let env = Env::from([
            ("VSM_DATABASE_TEST_HELPER".into(), "error".into()),
            ("PGPASSWORD".into(), c.password.clone()),
        ]);
        let err = m.run(&ctx, &exe, &helper_args(), &env).unwrap_err();
        let text = format!("{err:#}");
        assert!(
            !text.contains(&c.password) && text.contains("[REDACTED]"),
            "credential error not redacted: {text}"
        );
        let wrapped = err.context("database operation failed");
        let logged = vsm_logging::error_message(Some(&wrapped));
        assert!(
            !logged.contains("rejected password") && !logged.contains("[REDACTED]"),
            "persistent diagnostic retained database child output: {logged}"
        );
    }
}

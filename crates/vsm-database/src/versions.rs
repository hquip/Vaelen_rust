//! Port of `internal/database/versions.go` (piece 9).

use anyhow::{bail, Result};
use regex::Regex;
use std::sync::LazyLock;

use crate::context::Context;
use crate::manager::{Env, Manager};
use crate::model::{engine, server_names, Instance, DOCKER_VERSION_PATTERN};
use crate::native::NativeDriver;

static REPORTED_VERSION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+\.\d+(?:\.\d+)?").unwrap());

pub(crate) fn check_reported_version(wanted: &str, output: &[u8]) -> Result<String> {
    let output = String::from_utf8_lossy(output);
    let Some(actual) = REPORTED_VERSION
        .find(&output)
        .map(|m| m.as_str().to_owned())
    else {
        bail!("服务端没有返回可识别的版本信息");
    };
    if DOCKER_VERSION_PATTERN.is_match(wanted) {
        let prefix = wanted.split('-').next().unwrap_or_default();
        if actual != prefix && !actual.starts_with(&format!("{prefix}.")) {
            bail!("请求版本 {wanted}，程序实际为 {actual}");
        }
    }
    Ok(actual)
}

impl NativeDriver {
    pub(crate) fn verify(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()> {
        let e = engine(&i.engine)?;
        let names = server_names(&i.engine);
        let mut required: Vec<Vec<&str>> = vec![vec![e.client.as_str()]];
        match i.engine.as_str() {
            "postgres" => required.extend([vec!["pg_ctl"], vec!["initdb"]]),
            "mysql" => required.push(vec!["mysqladmin"]),
            "mariadb" => {
                required = vec![
                    vec!["mariadb", "mysql"],
                    vec!["mariadb-admin", "mysqladmin"],
                    vec!["mariadb-install-db", "mysql_install_db"],
                ]
            }
            _ => {}
        }
        for alternatives in required {
            self.program(m, i, &alternatives)?;
        }
        let args: Vec<String> = if i.engine == "mysql" || i.engine == "mariadb" {
            vec!["--no-defaults".into(), "--version".into()]
        } else {
            vec!["--version".into()]
        };
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let output = self.call(m, ctx, i, &names, &args, &Env::new())?;
        let lower = String::from_utf8_lossy(&output).to_lowercase();
        if i.engine == "mariadb" && !lower.contains("mariadb") {
            bail!("所选程序不是 MariaDB 服务端");
        }
        if i.engine == "mysql" && lower.contains("mariadb") {
            bail!("所选程序是 MariaDB，请选择 mariadb 数据库类型");
        }
        let actual = check_reported_version(&i.version, &output)?;
        let v = i.current_mut();
        if v.allocated && !v.actual_version.is_empty() && v.actual_version != actual {
            bail!(
                "原生程序由 {} 变为 {actual}，拒绝复用旧数据；请使用新的版本标识",
                v.actual_version
            );
        }
        v.actual_version = actual;
        Ok(())
    }
}

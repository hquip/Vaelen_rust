//! Port of `internal/database/model.go` (piece 9).
//! Named database instances with separate data per version.

use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::LazyLock;

use crate::context::Context;
use crate::manager::Manager;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Engine {
    pub name: String,
    pub image: String,
    pub port: u16,
    pub default_version: String,
    pub client: String,
    pub server: String,
    #[serde(skip)]
    pub data_mount: String,
}

fn e(
    name: &str,
    image: &str,
    port: u16,
    version: &str,
    client: &str,
    server: &str,
    mount: &str,
) -> Engine {
    Engine {
        name: name.into(),
        image: image.into(),
        port,
        default_version: version.into(),
        client: client.into(),
        server: server.into(),
        data_mount: mount.into(),
    }
}

pub static ENGINES: LazyLock<Vec<Engine>> = LazyLock::new(|| {
    vec![
        e(
            "postgres",
            "docker.io/library/postgres",
            5432,
            "17",
            "psql",
            "postgres",
            "/var/lib/postgresql",
        ),
        e(
            "mysql",
            "docker.io/library/mysql",
            3306,
            "8.4",
            "mysql",
            "mysqld",
            "/var/lib/mysql",
        ),
        e(
            "mariadb",
            "docker.io/library/mariadb",
            3306,
            "11.4",
            "mariadb",
            "mariadbd",
            "/var/lib/mysql",
        ),
        e(
            "redis",
            "docker.io/library/redis",
            6379,
            "7.4",
            "redis-cli",
            "redis-server",
            "/data",
        ),
        e(
            "valkey",
            "docker.io/valkey/valkey",
            6379,
            "8",
            "valkey-cli",
            "valkey-server",
            "/data",
        ),
    ]
});

/// The supported database engines (Go `database.Engines`).
pub fn engines() -> &'static [Engine] {
    &ENGINES
}

pub(crate) fn engine(name: &str) -> Result<Engine> {
    match ENGINES.iter().find(|e| e.name == name) {
        Some(e) => Ok(e.clone()),
        None => bail!("不支持的数据库 {name:?}（postgres/mysql/mariadb/redis/valkey）"),
    }
}

pub(crate) fn server_names(name: &str) -> Vec<String> {
    let server = engine(name).map(|e| e.server).unwrap_or_default();
    if name == "mariadb" {
        return vec![server, "mysqld".into()];
    }
    vec![server]
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub port: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image_id: String,
    pub initialized: bool,
    pub allocated: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actual_version: String,
}

impl Version {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    #[serde(rename = "schema_version")]
    pub schema: i64,
    pub name: String,
    pub engine: String,
    pub backend: String,
    pub version: String,
    pub port: i64,
    pub owner: String,
    pub versions: BTreeMap<String, Version>,
}

impl Instance {
    /// The record of the selected version; `validate` guarantees it exists.
    pub(crate) fn current(&self) -> &Version {
        static EMPTY: LazyLock<Version> = LazyLock::new(Version::default);
        self.versions.get(&self.version).unwrap_or(&EMPTY)
    }
    pub(crate) fn current_mut(&mut self) -> &mut Version {
        let id = self.version.clone();
        self.versions
            .entry(id.clone())
            .or_insert_with(|| Version::new(&id))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    #[serde(flatten)]
    pub instance: Instance,
    pub running: bool,
    pub data_location: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub host: String,
    pub port: i64,
    pub user: String,
    pub password: String,
    pub database: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Credential {
    pub password: String,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap()
}

pub(crate) static NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| re(r"^[a-z][a-z0-9_-]{0,47}$"));
pub(crate) static VERSION_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,95}$"));
pub(crate) static DOCKER_VERSION_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[0-9]+(?:\.[0-9]+){0,3}(?:-[A-Za-z0-9][A-Za-z0-9.-]*)?$"));
pub(crate) static DIGEST_PATTERN: LazyLock<Regex> = LazyLock::new(|| re(r"^sha256:[0-9a-f]{64}$"));
pub(crate) static OWNER_PATTERN: LazyLock<Regex> = LazyLock::new(|| re(r"^[0-9a-f]{32}$"));

pub(crate) fn valid_version(version: &str) -> bool {
    VERSION_PATTERN.is_match(version) && !version.contains("..")
}

pub(crate) fn validate(i: &Instance) -> Result<()> {
    if i.schema != 1 || !NAME_PATTERN.is_match(&i.name) || !OWNER_PATTERN.is_match(&i.owner) {
        bail!("数据库实例配置无效");
    }
    engine(&i.engine)?;
    if i.backend != "docker" && i.backend != "native" {
        bail!("运行方式必须为 docker 或 native");
    }
    if i.port < 1 || i.port > 65535 {
        bail!("端口必须在 1–65535 之间");
    }
    if !valid_version(&i.version) {
        bail!("无效数据库版本");
    }
    if i.backend == "docker" && !DOCKER_VERSION_PATTERN.is_match(&i.version) {
        bail!("Docker 版本需为明确数字标签，如 17、8.4 或 7.4-alpine");
    }
    if i.versions.len() > 128 {
        bail!("单实例最多保留 128 个版本");
    }
    for (key, v) in &i.versions {
        if *key != v.id
            || !valid_version(key)
            || (!v.image_id.is_empty() && !DIGEST_PATTERN.is_match(&v.image_id))
        {
            bail!("数据库版本记录无效");
        }
        if i.backend == "docker" && v.allocated && !DIGEST_PATTERN.is_match(&v.image_id) {
            bail!("已有数据库卷缺少锁定镜像，拒绝重新拉取后复用数据");
        }
    }
    if !i.versions.contains_key(&i.version) {
        bail!("缺少当前数据库版本记录");
    }
    Ok(())
}

/// A backend that runs one instance version (Go `driver`).
pub(crate) trait Driver: Send + Sync {
    fn running(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<bool>;
    fn start(&self, m: &Manager, ctx: &Context, i: &mut Instance) -> Result<()>;
    fn stop(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<()>;
    fn logs(&self, m: &Manager, ctx: &Context, i: &Instance) -> Result<String>;
    fn exec(&self, m: &Manager, ctx: &Context, i: &Instance, args: &[String]) -> Result<String>;
}

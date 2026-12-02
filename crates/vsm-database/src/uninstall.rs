//! Port of `internal/database/uninstall.go` (piece 9).

use anyhow::{anyhow, bail, Result};
use std::fs;
use std::time::Duration;
use vsm_core::paths::Paths;

use crate::context::Context;
use crate::lock::DatabaseLock;
use crate::manager::Manager;
use crate::model::{engine, valid_version, NAME_PATTERN};
use crate::store::{not_found, open_lock_file};

/// Holds program and instance locks while a native server version is uninstalled.
/// Dropping it (or calling `release`) releases them in reverse order.
#[derive(Debug, Default)]
pub struct UninstallGuard(Vec<DatabaseLock>);

impl UninstallGuard {
    pub fn release(self) {}
}

impl Drop for UninstallGuard {
    fn drop(&mut self) {
        while self.0.pop().is_some() {}
    }
}

impl Manager {
    pub(crate) fn program_lock(&self, tool: &str, version: &str) -> Result<DatabaseLock> {
        engine(tool)?;
        if !valid_version(version) {
            bail!("无效数据库版本");
        }
        self.ensure(&["program-locks"])?;
        open_lock_file(
            &self.root.join("program-locks"),
            &format!("{tool}-{version}.lock"),
            "数据库程序锁不能是链接",
        )
    }

    pub(crate) fn guard_uninstall(
        &self,
        ctx: &Context,
        tool: &str,
        version: &str,
    ) -> Result<UninstallGuard> {
        let mut guard = UninstallGuard(vec![self.program_lock(tool, version)?]);
        let entries = match fs::read_dir(self.root.join("instances")) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(guard),
            Err(err) => return Err(err.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_dir() || !NAME_PATTERN.is_match(&name) {
                continue;
            }
            let mut held = None;
            let i = match self.load(&name) {
                Ok(i) => i,
                Err(err) if not_found(&err) => {
                    // A failed first configuration leaves only the lock; hold it so
                    // no record appears mid-uninstall, then skip if still empty.
                    let lock = self.lock(&name)?;
                    match self.load(&name) {
                        Ok(i) => {
                            held = Some(lock);
                            i
                        }
                        Err(err) if not_found(&err) => {
                            guard.0.push(lock);
                            continue;
                        }
                        Err(err) => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            };
            if i.engine != tool || i.backend != "native" || !i.versions.contains_key(version) {
                continue;
            }
            guard.0.push(match held {
                Some(lock) => lock,
                None => self.lock(&i.name)?,
            });
            let mut i = self.load(&i.name)?;
            if !i.versions.contains_key(version) {
                continue;
            }
            i.version = version.to_owned();
            match self.driver(&i).running(self, ctx, &i) {
                Err(err) => bail!("无法确认实例 {} 已停止，保留数据库程序: {err:#}", i.name),
                Ok(true) => bail!(
                    "实例 {} 正在使用 {tool} {version}，请先执行 vsm db stop {}",
                    i.name,
                    i.name
                ),
                Ok(false) => {}
            }
        }
        Ok(guard)
    }
}

/// Coordinates public CLI/GUI uninstall with native server startup.
pub fn guard_uninstall(paths: &Paths, tool: &str, version: &str) -> Result<UninstallGuard> {
    if engine(tool).is_err() || paths.project_mode == "local" || paths.project_mode == "docker" {
        return Ok(UninstallGuard::default());
    }
    let global = Paths::default_paths()?;
    if let (Ok(left), Ok(right)) = (
        fs::canonicalize(paths.installs()),
        fs::canonicalize(global.installs()),
    ) {
        if left != right {
            return Ok(UninstallGuard::default());
        }
    }
    let ctx = Context::background().with_timeout(Duration::from_secs(15));
    Manager::new(global)
        .guard_uninstall(&ctx, tool, version)
        .map_err(|e| anyhow!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{configure_test, fake_manager};

    #[test]
    fn uninstall_skips_instance_directories_without_records() {
        let (_dir, m, _f) = fake_manager();
        configure_test(&m);
        drop(m.lock("broken").unwrap());
        assert!(!m.path("broken", &["instance.json"]).exists());
        let guard = m
            .guard_uninstall(&Context::background(), "postgres", "17")
            .unwrap();
        assert!(
            m.lock("broken").is_err(),
            "lock-only directory not held during uninstall"
        );
        guard.release();
        assert!(m.lock("broken").is_ok());
    }
}

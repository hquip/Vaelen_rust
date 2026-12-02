//! Port of `internal/database/store.go` (piece 9).

use anyhow::{bail, Result};
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use vsm_config::{
    toolversions::write_file_atomic,
    workspace::{decode_strict, read_bounded},
};

use crate::lock::{lock_database, lock_database_shared, DatabaseLock};
use crate::manager::Manager;
use crate::model::{validate, Credential, Instance, NAME_PATTERN, OWNER_PATTERN};

pub(crate) fn random_id() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(hex::encode(b))
}

pub(crate) fn not_found(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
    })
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn reject_link(path: &Path) -> Result<()> {
    let fi = fs::symlink_metadata(path)?;
    if !fi.is_dir() || fi.is_symlink() {
        bail!("数据库目录不能是链接: {}", path.display());
    }
    if fs::read_link(path).is_ok() {
        bail!("数据库目录不能是 junction: {}", path.display());
    }
    Ok(())
}

pub(crate) fn open_lock_file(dir: &Path, name: &str, link_error: &str) -> Result<DatabaseLock> {
    lock_database(open_lock(dir, name, link_error)?)
}

fn open_lock(dir: &Path, name: &str, link_error: &str) -> Result<fs::File> {
    let path = dir.join(name);
    if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) || fs::read_link(&path).is_ok() {
        bail!("{link_error}");
    }
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

impl Manager {
    /// Opens every managed directory without accepting symlink/junction redirection.
    pub(crate) fn ensure(&self, parts: &[&str]) -> Result<()> {
        if !self.root.is_absolute() {
            bail!("数据库存储路径必须为绝对路径");
        }
        fs::create_dir_all(&self.root)?;
        let mut paths = vec![self.root.clone()];
        let mut p = self.root.clone();
        for part in parts {
            if part.is_empty() || *part == "." || *part == ".." || part.contains(['/', '\\', '\0'])
            {
                bail!("无效数据库目录");
            }
            p = p.join(part);
            paths.push(p.clone());
        }
        for p in paths {
            if let Err(err) = create_private_dir(&p) {
                if err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(err.into());
                }
            }
            reject_link(&p)?;
        }
        Ok(())
    }

    pub(crate) fn path(&self, name: &str, parts: &[&str]) -> PathBuf {
        let mut p = self.root.join("instances").join(name);
        for part in parts {
            p.push(part);
        }
        p
    }

    pub(crate) fn version_dir(i: &Instance) -> String {
        format!("{}-{}", i.backend, i.version)
    }

    pub(crate) fn version_path(&self, i: &Instance, parts: &[&str]) -> PathBuf {
        let mut p = self.path(&i.name, &["versions", &Self::version_dir(i)]);
        for part in parts {
            p.push(part);
        }
        p
    }

    pub(crate) fn prepare_version(&self, i: &Instance) -> Result<()> {
        self.ensure(&["instances", &i.name, "versions", &Self::version_dir(i)])
    }

    pub(crate) fn load(&self, name: &str) -> Result<Instance> {
        if !NAME_PATTERN.is_match(name) {
            bail!("实例名称使用小写字母开头，后接字母、数字、- 或 _");
        }
        self.check_directories(name)?;
        let data = read_bounded(self.path(name, &["instance.json"]), 1 << 20)?;
        let i: Instance = decode_strict(&data)?;
        if i.name != name {
            bail!("数据库实例名称与存储位置不符");
        }
        validate(&i)?;
        Ok(i)
    }

    pub(crate) fn check_directories(&self, name: &str) -> Result<()> {
        let mut paths = vec![self.root.clone(), self.root.join("instances")];
        if !name.is_empty() {
            paths.push(self.path(name, &[]));
        }
        for path in paths {
            reject_link(&path)?;
        }
        Ok(())
    }

    pub(crate) fn save(&self, i: &Instance) -> Result<()> {
        validate(i)?;
        self.ensure(&["instances", &i.name])?;
        let mut data = serde_json::to_vec_pretty(i)?;
        data.push(b'\n');
        write_file_atomic(self.path(&i.name, &["instance.json"]), &data, 0o600)
    }

    pub(crate) fn credentials(&self, i: &Instance) -> Result<Credential> {
        let path = self.path(&i.name, &["credentials.json"]);
        match read_bounded(&path, 4096) {
            Ok(data) => {
                let c: Credential = decode_strict(&data)?;
                if !OWNER_PATTERN.is_match(&c.password) {
                    bail!("数据库凭据损坏");
                }
                self.remember(&c.password);
                return Ok(c);
            }
            Err(err) if !not_found(&err) => return Err(err),
            Err(_) => {}
        }
        // Missing credentials after initialization must never silently reset a password.
        if i.versions.values().any(|v| v.initialized || v.allocated) {
            bail!("数据库凭据丢失，请恢复 {}", path.display());
        }
        let c = Credential {
            password: random_id()?,
        };
        self.remember(&c.password);
        write_file_atomic(&path, &serde_json::to_vec(&c)?, 0o600)?;
        Ok(c)
    }

    pub(crate) fn save_version(&self, i: &Instance) -> Result<()> {
        let mut stored = self.load(&i.name)?;
        if stored.owner != i.owner {
            bail!("数据库实例所有权已变化");
        }
        stored
            .versions
            .insert(i.version.clone(), i.current().clone());
        self.save(&stored)
    }

    pub(crate) fn lock(&self, name: &str) -> Result<DatabaseLock> {
        if !NAME_PATTERN.is_match(name) {
            bail!("无效数据库实例名称");
        }
        self.ensure(&["instances", name])?;
        open_lock_file(&self.path(name, &[]), ".lock", "数据库锁文件不能是链接")
    }

    pub(crate) fn shared_lock(&self, name: &str) -> Result<DatabaseLock> {
        if !NAME_PATTERN.is_match(name) {
            bail!("无效数据库实例名称");
        }
        self.check_directories(name)?;
        let file = open_lock(&self.path(name, &[]), ".lock", "数据库锁文件不能是链接")?;
        lock_database_shared(file)
    }
}

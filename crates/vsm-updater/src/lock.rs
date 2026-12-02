//! Port of `internal/updater/lock.go` (piece 10).

#[cfg(not(windows))]
use crate::lock_unix::lock_update_file;
#[cfg(windows)]
use crate::lock_windows::lock_update_file;
use anyhow::{Context, Result};
use std::{
    fs::{File, OpenOptions},
    path::Path,
};

pub(crate) struct UpdateLock(File);

impl Drop for UpdateLock {
    fn drop(&mut self) {
        // Closing the file alone can leave a Unix flock held by a forked child.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

pub(crate) fn acquire_update_lock(directory: &Path) -> Result<UpdateLock> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(directory.join(".vsm-update.lock"))
        .context("更新目录不可写")?;
    lock_update_file(&file).context("已有更新或配套 CLI 准备任务")?;
    Ok(UpdateLock(file))
}

#[cfg(all(test, unix))]
#[test]
fn update_lock_releases_even_if_file_descriptor_is_duplicated() {
    let directory = tempfile::tempdir().unwrap();
    let lock = acquire_update_lock(directory.path()).unwrap();
    let duplicate = lock.0.try_clone().unwrap();
    assert!(acquire_update_lock(directory.path()).is_err());
    drop(lock);
    drop(acquire_update_lock(directory.path()).unwrap());
    drop(duplicate);
}

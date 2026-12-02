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

pub(crate) fn acquire_update_lock(directory: &Path) -> Result<File> {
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
    Ok(file)
}

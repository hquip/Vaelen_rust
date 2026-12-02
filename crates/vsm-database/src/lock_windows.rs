//! Port of `internal/database/lock_windows.go` (piece 9).

use anyhow::{anyhow, Result};
use fs2::FileExt;
use std::fs::File;

/// An exclusive, non-blocking lock on an instance or program lock file.
#[derive(Debug)]
pub struct DatabaseLock(File);

impl Drop for DatabaseLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn lock_database(file: File) -> Result<DatabaseLock> {
    lock_with(file, FileExt::try_lock_exclusive)
}

/// A shared lock: readers coexist, but exclude an exclusive holder.
pub(crate) fn lock_database_shared(file: File) -> Result<DatabaseLock> {
    lock_with(file, FileExt::try_lock_shared)
}

fn lock_with(file: File, lock: fn(&File) -> std::io::Result<()>) -> Result<DatabaseLock> {
    match lock(&file) {
        Ok(()) => Ok(DatabaseLock(file)),
        Err(err) => Err(anyhow!("数据库实例正在操作，请稍后重试: {err}")),
    }
}

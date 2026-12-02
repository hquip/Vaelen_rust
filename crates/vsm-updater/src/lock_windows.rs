//! Port of `internal/updater/lock_windows.go` (piece 10).

use std::{fs::File, io};

pub(crate) fn lock_update_file(file: &File) -> io::Result<()> {
    fs2::FileExt::try_lock_exclusive(file)
}

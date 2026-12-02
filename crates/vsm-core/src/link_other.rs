//! Port of `internal/core/link_other.go` (piece 7).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub fn platform_link_dir(target: impl AsRef<Path>, link: impl AsRef<Path>) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

pub fn platform_canonical_existing_path(name: impl AsRef<Path>) -> io::Result<PathBuf> {
    fs::canonicalize(name)
}

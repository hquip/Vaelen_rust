//! Port of `internal/logging/lock_unix.go` (piece 1).

pub(crate) fn try_lock(file: &std::fs::File) -> std::io::Result<()> {
    fs2::FileExt::try_lock_exclusive(file)
}

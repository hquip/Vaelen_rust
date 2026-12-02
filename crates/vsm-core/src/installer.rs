//! Port of `internal/core/installer.go` (piece 5). `Installer` is a cross-crate contract.

use crate::paths::Paths;
use vsm_plugin::Artifact;

/// Progress callback for downloads and installs.
pub type ProgressFn<'a> = &'a (dyn Fn(&str) + Send + Sync);

#[derive(Debug, Clone, Default)]
pub struct Installer {
    pub paths: Paths,
    pub require_checksum: bool,
    pub pinned: Option<Artifact>,
}

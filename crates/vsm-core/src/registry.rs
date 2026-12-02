//! Port of `internal/core/registry.go` (piece 4). `Registry` is a cross-crate contract.

use crate::paths::Paths;

/// Index of installed versions under `Paths::installs()`.
#[derive(Debug, Clone, Default)]
pub struct Registry {
    pub paths: Paths,
}

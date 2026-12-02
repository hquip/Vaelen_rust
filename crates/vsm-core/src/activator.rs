//! Port of `internal/core/activator.go` (piece 7). `Activator` is a cross-crate contract.

use crate::{paths::Paths, registry::Registry, resolver::Resolver};

#[derive(Debug, Clone, Default)]
pub struct Activator {
    pub paths: Paths,
    pub resolver: Resolver,
    pub registry: Registry,
    /// Absolute path of the vsm CLI used by shims; empty falls back to `vsm` on PATH.
    pub vsm_exe: String,
    /// Connects one GUI/CLI action to its core diagnostic steps.
    pub trace_id: String,
}

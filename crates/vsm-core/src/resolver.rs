//! Port of `internal/core/resolver.go` (piece 4). `Resolver`/`Resolution` are cross-crate contracts.

use crate::{paths::Paths, registry::Registry};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Selects tool versions from context (env, project files, global config).
#[derive(Debug, Clone, Default)]
pub struct Resolver {
    pub paths: Paths,
    pub registry: Registry,
    pub pinned: BTreeMap<String, String>,
    /// Limits project discovery without changing process-wide environment.
    pub boundary: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Resolution {
    pub tool: String,
    /// Requested spec such as `20`, `1.22.0` or `latest`.
    pub spec: String,
    /// Matched installed version; empty when not installed or not configured.
    pub version: String,
    /// Where the spec came from.
    pub source: String,
    /// Invalid configuration/registry; never silently fall back.
    pub error: String,
}

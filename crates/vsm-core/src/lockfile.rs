//! Port of `internal/core/lockfile.go` (piece 5). Lock types are cross-crate contracts.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vsm_plugin::Artifact;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedTool {
    pub definition: String,
    pub requested: String,
    pub version: String,
    /// `"os/arch"` -> pinned artifact.
    pub platforms: BTreeMap<String, Artifact>,
}

/// Contents of `vsm.lock`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolchainLock {
    #[serde(rename = "schema_version")]
    pub schema: i32,
    pub tools: BTreeMap<String, LockedTool>,
}

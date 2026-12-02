//! Port of `internal/core/project.go` (piece 8). `Project` is a cross-crate contract.

use serde::{Deserialize, Serialize};

/// Project isolation settings (`local`, `versions` or `docker` mode).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    #[serde(rename = "schema_version")]
    pub schema: i32,
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub image: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub root: String,
}

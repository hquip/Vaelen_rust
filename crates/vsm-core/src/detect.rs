//! Port of `internal/core/detect.go` (piece 6). `SystemVersion` is a cross-crate contract.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemVersion {
    pub tool: String,
    pub command: String,
    pub path: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub environment: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub managed_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version_origin: String,
}

//! Port of `internal/logging/logging.go` (piece 1). `Fields`/`Entry` are cross-crate contracts;
//! piece 1 adds `record`, `start`, `Store`, rotation and redaction.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type Fields = BTreeMap<String, serde_json::Value>;

/// One JSON line in the log files.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub time: String,
    pub level: String,
    pub component: String,
    pub event: String,
    pub pid: u32,
    pub version: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: Fields,
}

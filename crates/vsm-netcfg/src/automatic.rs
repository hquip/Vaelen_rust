//! Port of `internal/netcfg/automatic.go` (piece 1). `Route` is a cross-crate contract.

use serde::{Deserialize, Serialize};

/// Network route chosen for a URL: an optional proxy and where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy: String,
    pub source: String,
}

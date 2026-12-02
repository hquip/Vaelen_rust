//! Port of `internal/core/environment.go` (piece 4). `EnvironmentPlan` is a cross-crate contract.

use crate::resolver::Resolution;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default)]
pub struct EnvironmentPlan {
    pub paths: Vec<String>,
    pub variables: BTreeMap<String, String>,
    pub versions: Vec<Resolution>,
    /// Already activated external Python environment, not a VSM install.
    pub python_venv: String,
}

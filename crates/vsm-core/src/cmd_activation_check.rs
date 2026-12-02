//! Port of `internal/core/cmd_activation_check.go` (piece 7).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdActivationCheck {
    pub passed: bool,
    pub tools: Vec<CmdToolActivation>,
    #[serde(default, rename = "pathext", skip_serializing_if = "String::is_empty")]
    pub path_ext: String,
    #[serde(
        default,
        rename = "pathext_repaired",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub path_ext_repaired: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cmd_modes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CmdToolActivation {
    pub tool: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub requested_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub install_root: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installed_versions: Vec<String>,
    pub source: String,
    pub before: String,
    pub command: String,
    pub executable: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actual_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verification: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub expected_version: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub action: String,
}

//! Port of `internal/config/toolversions.go` (piece 2). `ToolVersions` is a cross-crate
//! contract; piece 2 implements load/get/set/remove/save while keeping comments,
//! blank lines, order and a UTF-8 BOM intact.

use std::collections::HashMap;

/// Parsed `.tool-versions` file that round-trips its original text.
#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // fields are used once piece 2 lands
pub struct ToolVersions {
    /// Original lines (including blanks and comments) without newlines.
    pub(crate) lines: Vec<String>,
    /// Tool name -> index in `lines`.
    pub(crate) index: HashMap<String, usize>,
    /// Tool name -> version spec.
    pub(crate) specs: HashMap<String, String>,
    /// Tool names in first-seen order.
    pub(crate) order: Vec<String>,
    pub(crate) had_bom: bool,
    /// Lines that could not be parsed (reported through `warnings`).
    pub(crate) missing: Vec<String>,
}

//! Port of `internal/database/background_windows.go` (piece 9).

use std::os::windows::process::CommandExt;
use std::process::Command;

/// CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP.
pub(crate) fn configure_background(cmd: &mut Command) {
    cmd.creation_flags(0x0800_0200);
}

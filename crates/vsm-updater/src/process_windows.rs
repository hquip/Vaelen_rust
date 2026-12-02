//! Port of `internal/updater/process_windows.go` (piece 10).

use std::{os::windows::process::CommandExt, process::Command};

pub(crate) fn hide_console(cmd: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

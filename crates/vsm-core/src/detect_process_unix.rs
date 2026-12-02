//! Port of `internal/core/detect_process_unix.go` (piece 6).

use anyhow::Result;
use std::process::Command;

/// Builds the command that runs `bin` with its version probe arguments.
pub(crate) fn version_probe_command(
    bin: &str,
    args: &[String],
    _batch_flag: &str,
) -> Result<Command> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    Ok(cmd)
}

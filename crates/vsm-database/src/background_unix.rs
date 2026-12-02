//! Port of `internal/database/background_unix.go` (piece 9).

use std::os::unix::process::CommandExt;
use std::process::Command;

/// Detaches a native server into its own session so it outlives the caller's terminal.
pub(crate) fn configure_background(cmd: &mut Command) {
    // SAFETY: setsid is async-signal-safe and touches no parent state.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid().map_err(std::io::Error::from)?;
            Ok(())
        });
    }
}

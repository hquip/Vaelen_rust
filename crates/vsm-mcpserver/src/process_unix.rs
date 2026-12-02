//! Port of `internal/mcpserver/process_unix.go` (piece 2).

use rustix::process::{kill_process_group, Pid, Signal};
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

pub fn configure_process(command: &mut Command) {
    command.process_group(0);
}

pub fn cancel_process(child: &Child) -> io::Result<()> {
    let pid = i32::try_from(child.id())
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid child PID"))?;
    kill_process_group(pid, Signal::KILL)?;
    Ok(())
}

//! Port of `internal/mcpserver/process_windows.go` (piece 2).

use std::io;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

pub fn configure_process(command: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    command.creation_flags(CREATE_NO_WINDOW);
}

pub fn cancel_process(child: &Child) -> io::Result<()> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "SystemRoot is not set"))?;
    let mut command = Command::new(PathBuf::from(root).join("System32").join("taskkill.exe"));
    configure_process(&mut command);
    let status = command
        .args(["/PID", &child.id().to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("taskkill failed: {status}")));
    }
    Ok(())
}

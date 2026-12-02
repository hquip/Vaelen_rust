//! Port of `internal/core/sysproc_windows.go` (piece 7).

use std::{
    io::{self, Read},
    os::windows::process::CommandExt,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, Result};

pub fn hide_console(command: &mut Command) {
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
}

pub(crate) fn powershell(bin: &Path, script: &str) -> Result<Vec<u8>> {
    let mut command = Command::new(bin);
    command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    let (status, stdout, stderr) = command_output(&mut command, Duration::from_secs(10))?;
    if !status.success() {
        bail!(
            "{status} ({})",
            String::from_utf8_lossy(if stderr.is_empty() { &stdout } else { &stderr }).trim()
        );
    }
    Ok(stdout)
}

pub(crate) fn command_output(
    command: &mut Command,
    timeout: Duration,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    hide_console(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    let stdout = thread::spawn(|| read_all(stdout));
    let stderr = thread::spawn(|| read_all(stderr));
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(io::ErrorKind::TimedOut, "process timed out"));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let grace = Instant::now();
    while !stdout.is_finished() || !stderr.is_finished() {
        if grace.elapsed() >= Duration::from_secs(1) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "process output did not close",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
    let join = |reader: thread::JoinHandle<io::Result<Vec<u8>>>| {
        reader
            .join()
            .map_err(|_| io::Error::other("process output reader panicked"))?
    };
    Ok((status, join(stdout)?, join(stderr)?))
}

fn read_all(mut stream: impl Read) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    stream.read_to_end(&mut out)?;
    Ok(out)
}

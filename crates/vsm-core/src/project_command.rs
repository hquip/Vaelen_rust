//! Port of `internal/core/project_command.go` (piece 8).

use anyhow::{bail, Result};
use std::{
    io::{self, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use vsm_mcpserver::{cancel_process, configure_process, server::CancellationToken};

pub use crate::activator::ExitCodeError;

pub fn project_command(program: impl AsRef<Path>, args: &[String]) -> Result<Command> {
    let program = program.as_ref();
    if cfg!(windows)
        && program
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    {
        let name = program
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase();
        if matches!(name.as_str(), "npm" | "npx") {
            let dir = program.parent().unwrap_or_else(|| Path::new("."));
            let node = dir.join("node.exe");
            let js = dir
                .join("node_modules")
                .join("npm")
                .join("bin")
                .join(format!("{name}-cli.js"));
            if node.is_file() && js.is_file() {
                let mut cmd = Command::new(node);
                cmd.arg(js).args(args);
                return Ok(cmd);
            }
        }
        bail!(
            "batch command {:?} requires an explicit shell; run cmd.exe or PowerShell explicitly",
            program
        );
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    Ok(cmd)
}

pub(crate) fn success(status: ExitStatus) -> Result<()> {
    if !status.success() {
        return Err(ExitCodeError {
            code: status.code().unwrap_or(1),
        }
        .into());
    }
    Ok(())
}

fn interruption(token: Option<&CancellationToken>, deadline: Option<Instant>) -> Result<()> {
    if token.is_some_and(CancellationToken::is_cancelled) {
        bail!("context canceled");
    }
    if deadline.is_some_and(|at| Instant::now() >= at) {
        bail!("context deadline exceeded");
    }
    Ok(())
}

fn stop(child: &mut Child) {
    if cancel_process(child).is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

pub(crate) fn run_status(
    cmd: &mut Command,
    token: Option<&CancellationToken>,
    timeout: Option<Duration>,
) -> Result<ExitStatus> {
    if token.is_none() && timeout.is_none() {
        return Ok(cmd.status()?);
    }
    interruption(token, None)?;
    configure_process(cmd);
    let mut child = cmd.spawn()?;
    let deadline = timeout.map(|duration| Instant::now() + duration);
    loop {
        if let Err(err) = interruption(token, deadline) {
            stop(&mut child);
            return Err(err);
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn capture(
    cmd: &mut Command,
    token: Option<&CancellationToken>,
    timeout: Option<Duration>,
    merge_stderr: bool,
    mut output: impl FnMut(&[u8]),
) -> Result<ExitStatus> {
    interruption(token, None)?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(if merge_stderr {
            Stdio::piped()
        } else {
            Stdio::null()
        });
    configure_process(cmd);
    let mut child = cmd.spawn()?;
    let (send, receive) = mpsc::sync_channel(16);
    let readers: Vec<Box<dyn Read + Send>> = child
        .stdout
        .take()
        .map(|p| Box::new(p) as _)
        .into_iter()
        .chain(child.stderr.take().map(|p| Box::new(p) as _))
        .collect();
    for mut reader in readers {
        let send = send.clone();
        thread::spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if send.send(Ok(buffer[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => {
                        let _ = send.send(Err(err));
                        break;
                    }
                }
            }
        });
    }
    drop(send);
    let deadline = timeout.map(|duration| Instant::now() + duration);
    let mut exited = None;
    let mut drained = false;
    loop {
        if let Err(err) = interruption(token, deadline) {
            if exited.is_none() {
                stop(&mut child);
            }
            return Err(err);
        }
        if exited.is_none() {
            exited = child.try_wait()?.map(|status| (status, Instant::now()));
        }
        if let Some((status, at)) = exited {
            if drained {
                return Ok(status);
            }
            if at.elapsed() >= Duration::from_secs(2) {
                bail!("command output did not close after exit");
            }
        }
        let poll = Duration::from_millis(20);
        if drained {
            thread::sleep(poll);
        } else {
            match receive.recv_timeout(poll) {
                Ok(Ok(chunk)) => output(&chunk),
                Ok(Err(err)) => {
                    if exited.is_none() {
                        stop(&mut child);
                    }
                    return Err(err.into());
                }
                Err(RecvTimeoutError::Disconnected) => drained = true,
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

pub(crate) fn append_bounded(buffer: &mut Vec<u8>, chunk: &[u8], limit: usize) -> bool {
    let take = chunk.len().min(limit.saturating_sub(buffer.len()));
    buffer.extend_from_slice(&chunk[..take]);
    take < chunk.len()
}

pub(crate) fn look_path(name: &str) -> Result<std::path::PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let directories = std::env::split_paths(&path)
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    crate::install_root::find_executable(&directories, name)
        .ok_or_else(|| anyhow::anyhow!("{name}: executable file not found in PATH"))
}
